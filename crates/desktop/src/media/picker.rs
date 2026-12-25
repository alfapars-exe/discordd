//! One question to the person at a time: which screen or window? Port of
//! electron/screen-picker.ts.
//!
//! `ask` is the only way to a source: it answers with one that was in the
//! list of an open picker and was chosen there, once. No command takes a
//! source id and starts a capture.
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::Instant;

use super::safe_mode::{SafeMode, now_ms};
use super::sources::Source;

const ANSWER_LIMIT: Duration = Duration::from_secs(120);
const PREVIEW_LIMIT: Duration = Duration::from_millis(2_500);
const LIST_LIMIT: Duration = Duration::from_secs(10);
const MAX_ID: usize = 512;

/// Alive while previews are taken, also after nobody waits for them any more.
pub struct Previewing(Arc<Shared>);

impl Drop for Previewing {
    fn drop(&mut self) {
        self.0.safe_mode.end();
        self.0.previewing.store(false, SeqCst);
    }
}

pub type Listing = oneshot::Receiver<Result<Vec<Source>, String>>;

/// The world outside, replaced in the tests.
pub trait Host: Send + Sync {
    /// Starts looking, on a thread of its own. `previewing` is there when
    /// previews are wanted, and must live until the last one is done.
    fn list(&self, previewing: Option<Previewing>) -> Listing;
    fn tell(&self, kind: &str, message: Value);
}

struct Shared {
    safe_mode: SafeMode,
    previewing: AtomicBool,
}

struct Open {
    id: u64,
    /// Empty until the picker is shown.
    sources: Vec<Source>,
    shown: bool,
    refreshing: bool,
    since: Instant,
    answer: oneshot::Sender<Option<Source>>,
}

pub struct Picker {
    shared: Arc<Shared>,
    open: Mutex<(u64, Option<Open>)>,
}

fn diagnose(host: &impl Host, phase: &str, mut more: Value) {
    more["phase"] = phase.into();
    more["timestamp"] = now_ms().into();
    host.tell("picker-diagnostic", more);
}

fn millis(since: Instant) -> u64 {
    since.elapsed().as_millis() as u64
}

fn list_for_page(sources: &[Source]) -> Value {
    let shown = |s: &Source| json!({ "id": s.id, "name": s.name, "thumbnail": s.thumbnail, "appIcon": null });
    json!({ "sources": sources.iter().map(shown).collect::<Vec<_>>() })
}

impl Picker {
    pub fn new(safe_mode: SafeMode) -> Self {
        Self {
            shared: Arc::new(Shared {
                safe_mode,
                previewing: AtomicBool::new(false),
            }),
            open: Mutex::default(),
        }
    }

    pub fn safe_mode(&self) -> &SafeMode {
        &self.shared.safe_mode
    }

    fn open(&self) -> MutexGuard<'_, (u64, Option<Open>)> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `with` if this picker is still the open one.
    fn current<T>(&self, id: u64, with: impl FnOnce(&mut Open) -> T) -> Option<T> {
        let mut open = self.open();
        open.1.as_mut().filter(|open| open.id == id).map(with)
    }

    fn previews(&self) -> Option<Previewing> {
        if self.shared.safe_mode.disabled() || self.shared.previewing.swap(true, SeqCst) {
            return None;
        }
        self.shared.safe_mode.begin();
        Some(Previewing(Arc::clone(&self.shared)))
    }

    async fn query(
        &self,
        host: &impl Host,
        previews: Option<Previewing>,
        limit: Duration,
    ) -> Result<Vec<Source>, (String, bool)> {
        let (since, thumbnails) = (Instant::now(), previews.is_some());
        diagnose(
            host,
            "sources_query_start",
            json!({ "thumbnails": thumbnails }),
        );
        let listed = match tokio::time::timeout(limit, host.list(previews)).await {
            Ok(Ok(Ok(sources))) => Ok(sources),
            Ok(Ok(Err(error))) => Err((error, false)),
            Ok(Err(_)) => Err(("the source query ended without an answer".into(), false)),
            Err(_) => {
                let ms = limit.as_millis();
                Err((format!("the source query timed out after {ms}ms"), true))
            }
        };
        let about = json!({ "durationMs": millis(since), "thumbnails": thumbnails });
        let (phase, about) = match &listed {
            Ok(sources) => (
                "sources_query_done",
                with(about, "sourceCount", sources.len()),
            ),
            Err((error, timed_out)) => (
                "sources_query_error",
                with(with(about, "error", error.as_str()), "timedOut", *timed_out),
            ),
        };
        diagnose(host, phase, about);
        listed
    }

    /// Previews can hang in a graphics driver while the names still come.
    pub async fn sources(&self, host: &impl Host) -> Result<Vec<Source>, String> {
        let previews = self.previews();
        let limit = if previews.is_some() {
            PREVIEW_LIMIT
        } else {
            LIST_LIMIT
        };
        let with_previews = previews.is_some();
        match self.query(host, previews, limit).await {
            Err((_, true)) if with_previews => {
                diagnose(
                    host,
                    "sources_query_fallback",
                    json!({ "thumbnails": false }),
                );
                self.query(host, None, LIST_LIMIT).await.map_err(|e| e.0)
            }
            other => other.map_err(|e| e.0),
        }
    }

    /// None: refused, cancelled, or there is nothing to choose.
    pub async fn ask(&self, host: &impl Host) -> Option<Source> {
        let since = Instant::now();
        let (answer, answered) = oneshot::channel();
        let id = {
            let mut open = self.open();
            if open.1.is_some() {
                return None;
            }
            open.0 += 1;
            let id = open.0;
            open.1 = Some(Open {
                id,
                sources: Vec::new(),
                shown: false,
                refreshing: false,
                since,
                answer,
            });
            id
        };
        diagnose(host, "request_handler_start", json!({}));
        let finish = || {
            let mut open = self.open();
            open.1.take_if(|open| open.id == id);
        };
        let asked = async {
            match self.sources(host).await {
                Err(error) => {
                    diagnose(
                        host,
                        "handler_error",
                        with(
                            json!({ "error": error }),
                            "msSinceHandlerStart",
                            millis(since),
                        ),
                    );
                    return None;
                }
                Ok(sources) if sources.is_empty() => {
                    diagnose(
                        host,
                        "no_sources",
                        json!({ "msSinceHandlerStart": millis(since) }),
                    );
                    return None;
                }
                Ok(sources) => {
                    let (count, list) = (sources.len(), list_for_page(&sources));
                    // Late results never open a picker for a page that is gone.
                    self.current(id, |open| {
                        open.sources = sources;
                        open.shown = true;
                        host.tell("picker-show", list);
                    })?;
                    diagnose(
                        host,
                        "picker_shown",
                        with(
                            json!({ "sourceCount": count }),
                            "msSinceHandlerStart",
                            millis(since),
                        ),
                    );
                }
            }
            answered.await.ok().flatten()
        };
        let chosen = tokio::time::timeout_at(since + ANSWER_LIMIT, asked).await;
        if chosen.is_err() && self.current(id, |_| ()).is_some() {
            host.tell("picker-dismissed", json!({}));
        }
        finish();
        chosen.ok().flatten()
    }

    /// The page's answer. Anything but null or a string is ignored; an id
    /// that is not in the list is a refusal.
    pub fn answer(&self, host: &impl Host, id: &Value) {
        let wanted = match id {
            Value::Null => None,
            Value::String(text) if text.encode_utf16().count() <= MAX_ID => Some(text),
            _ => return,
        };
        let Some(open) = self.open().1.take_if(|open| open.shown) else {
            return;
        };
        let chosen = wanted.and_then(|id| open.sources.into_iter().find(|s| s.id == *id));
        let kind = match &chosen {
            None => "none",
            Some(source) if source.id.starts_with("screen:") => "screen",
            Some(_) => "window",
        };
        let answered = wanted.is_some_and(|id| !id.is_empty());
        let phase = if answered {
            "result_received"
        } else {
            "result_cancelled"
        };
        let about = json!({
            "msSinceHandlerStart": millis(open.since), "picked": chosen.is_some(), "sourceKind": kind,
        });
        diagnose(host, phase, about);
        let _ = open.answer.send(chosen);
    }

    /// Looks again. A failed look sends the old list, so that the page's
    /// spinner ends; one at a time.
    pub async fn refresh(&self, host: &impl Host) {
        let id = {
            let mut open = self.open();
            match &mut open.1 {
                Some(open) if open.shown && !open.refreshing => {
                    open.refreshing = true;
                    open.id
                }
                _ => return,
            }
        };
        let found = self.sources(host).await;
        self.current(id, |open| {
            open.refreshing = false;
            if let Ok(sources) = found {
                open.sources = sources;
            }
            host.tell("picker-refresh", list_for_page(&open.sources));
        });
    }

    /// The page that was asked is gone.
    pub fn cancel(&self) {
        self.open().1.take();
    }
}

fn with(mut value: Value, key: &str, more: impl Into<Value>) -> Value {
    value[key] = more.into();
    value
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::test_dir;
    use crate::media::sources::Target;
    use std::collections::VecDeque;

    type Pending = (
        Option<Previewing>,
        oneshot::Sender<Result<Vec<Source>, String>>,
    );

    /// Answers with what is queued; keeps a query open when nothing is.
    #[derive(Default)]
    struct Fake {
        ready: Mutex<VecDeque<Result<Vec<Source>, String>>>,
        hanging: Mutex<Vec<Pending>>,
        previews: Mutex<Vec<bool>>,
        told: Mutex<Vec<(String, Value)>>,
    }

    impl Host for Fake {
        fn list(&self, previewing: Option<Previewing>) -> Listing {
            let (tx, rx) = oneshot::channel();
            self.previews
                .lock()
                .expect("lock")
                .push(previewing.is_some());
            match self.ready.lock().expect("lock").pop_front() {
                Some(answer) => drop(tx.send(answer)),
                None => self.hanging.lock().expect("lock").push((previewing, tx)),
            }
            rx
        }

        fn tell(&self, kind: &str, message: Value) {
            self.told.lock().expect("lock").push((kind.into(), message));
        }
    }

    impl Fake {
        fn with(answers: impl IntoIterator<Item = Result<Vec<Source>, String>>) -> Arc<Self> {
            let fake = Self::default();
            fake.ready.lock().expect("lock").extend(answers);
            Arc::new(fake)
        }

        fn count(&self, kind: &str) -> usize {
            let told = self.told.lock().expect("lock");
            told.iter().filter(|(name, _)| name == kind).count()
        }

        fn phases(&self) -> Vec<String> {
            let told = self.told.lock().expect("lock");
            let phase =
                |(_, message): &(String, Value)| message["phase"].as_str().map(str::to_owned);
            told.iter().filter_map(phase).collect()
        }
    }

    fn source(id: &str) -> Source {
        Source {
            id: id.into(),
            name: format!("secret name of {id}"),
            thumbnail: String::new(),
            target: Target::Window { handle: 1, pid: 1 },
        }
    }

    fn two() -> Result<Vec<Source>, String> {
        Ok(vec![source("screen:0:0"), source("window:7:0")])
    }

    fn picker() -> Arc<Picker> {
        Arc::new(Picker::new(SafeMode::new(test_dir("picker"))))
    }

    type Answer = tokio::task::JoinHandle<Option<Source>>;

    /// Lets every other task run until it waits.
    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }

    async fn ask(picker: &Arc<Picker>, host: &Arc<Fake>) -> Answer {
        let (picker, host) = (Arc::clone(picker), Arc::clone(host));
        let answer = tokio::spawn(async move { picker.ask(&*host).await });
        settle().await;
        answer
    }

    async fn id_of(answer: Answer) -> Option<String> {
        answer.await.expect("task").map(|source| source.id)
    }

    #[tokio::test(start_paused = true)]
    async fn a_choice_counts_once_and_only_from_the_list() {
        let (picker, host) = (picker(), Fake::with([two(), two()]));
        picker.answer(&*host, &json!("window:7:0"));
        let answer = ask(&picker, &host).await;
        assert_eq!(host.count("picker-show"), 1);
        // Not an answer at all: the picker stays open.
        for nonsense in [json!(7), json!({}), json!("x".repeat(513)), json!(true)] {
            picker.answer(&*host, &nonsense);
        }
        assert!(!answer.is_finished());
        picker.answer(&*host, &json!("window:7:0"));
        picker.answer(&*host, &json!("screen:0:0"));
        assert_eq!(id_of(answer).await.as_deref(), Some("window:7:0"));

        let answer = ask(&picker, &host).await;
        picker.answer(&*host, &json!("window:8:0"));
        assert_eq!(id_of(answer).await, None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_second_request_is_refused_at_once() {
        let (picker, host) = (picker(), Fake::with([two()]));
        let first = ask(&picker, &host).await;
        assert_eq!(id_of(ask(&picker, &host).await).await, None);
        assert_eq!(host.count("picker-show"), 1);
        picker.answer(&*host, &json!("screen:0:0"));
        assert_eq!(id_of(first).await.as_deref(), Some("screen:0:0"));
    }

    #[tokio::test(start_paused = true)]
    async fn no_answer_dismisses_the_picker() {
        let (picker, host) = (picker(), Fake::with([two(), two()]));
        let since = Instant::now();
        let answer = ask(&picker, &host).await;
        assert_eq!(id_of(answer).await, None);
        assert_eq!(since.elapsed().as_secs(), 120);
        assert_eq!(host.count("picker-dismissed"), 1);
        // And the next request finds the way free.
        let answer = ask(&picker, &host).await;
        picker.answer(&*host, &Value::Null);
        assert_eq!(id_of(answer).await, None);
        assert_eq!(host.count("picker-dismissed"), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_document_ends_the_question() {
        let (picker, host) = (picker(), Fake::with([two()]));
        let answer = ask(&picker, &host).await;
        picker.cancel();
        assert_eq!(id_of(answer).await, None);

        // Gone while the sources were still being listed.
        let answer = ask(&picker, &host).await;
        picker.cancel();
        let (_, tx) = host.hanging.lock().expect("lock").pop().expect("query");
        assert!(tx.send(two()).is_ok());
        assert_eq!(id_of(answer).await, None);
        assert_eq!(host.count("picker-show"), 1);
        assert_eq!(host.count("picker-dismissed"), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn hanging_previews_fall_back_to_names() {
        let picker = picker();
        let host = Arc::new(Fake::default());
        let answer = ask(&picker, &host).await;
        host.ready.lock().expect("lock").extend([two(), two()]);
        tokio::time::sleep(PREVIEW_LIMIT).await;
        settle().await;
        assert_eq!(*host.previews.lock().expect("lock"), [true, false]);
        assert_eq!(host.count("picker-show"), 1);
        assert!(host.phases().contains(&"sources_query_fallback".into()));

        // Still hanging: it is not started a second time, and a crash in it
        // still counts.
        picker.refresh(&*host).await;
        assert_eq!(*host.previews.lock().expect("lock"), [true, false, false]);
        assert!(picker.shared.safe_mode.breadcrumb_exists());
        host.hanging.lock().expect("lock").clear();
        assert!(!picker.shared.safe_mode.breadcrumb_exists());
        picker.answer(&*host, &Value::Null);
        assert_eq!(id_of(answer).await, None);
        assert!(picker.previews().is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn safe_mode_takes_no_previews() {
        let (picker, host) = (picker(), Fake::with([two()]));
        picker.safe_mode().disable("test");
        let answer = ask(&picker, &host).await;
        assert_eq!(*host.previews.lock().expect("lock"), [false]);
        picker.answer(&*host, &Value::Null);
        assert_eq!(id_of(answer).await, None);
    }

    #[tokio::test(start_paused = true)]
    async fn refresh_runs_once_and_replaces_the_list() {
        let (picker, host) = (picker(), Fake::with([two()]));
        picker.refresh(&*host).await;
        let answer = ask(&picker, &host).await;
        let again = || {
            let (picker, host) = (Arc::clone(&picker), Arc::clone(&host));
            tokio::spawn(async move { picker.refresh(&*host).await })
        };
        let refresh = again();
        settle().await;
        again().await.expect("refresh");
        assert_eq!(host.hanging.lock().expect("lock").len(), 1);
        let (_, tx) = host.hanging.lock().expect("lock").pop().expect("query");
        assert!(tx.send(Ok(vec![source("window:9:0")])).is_ok());
        refresh.await.expect("refresh");
        assert_eq!(host.count("picker-refresh"), 1);

        // A failed look keeps the list, and says so to the page.
        host.ready.lock().expect("lock").push_back(Err("no".into()));
        picker.refresh(&*host).await;
        assert_eq!(host.count("picker-refresh"), 2);
        picker.answer(&*host, &json!("window:9:0"));
        assert_eq!(id_of(answer).await.as_deref(), Some("window:9:0"));
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_to_choose_and_errors_are_refusals() {
        let (picker, host) = (picker(), Fake::with([Ok(vec![]), Err("E_FAIL".into())]));
        assert_eq!(id_of(ask(&picker, &host).await).await, None);
        assert_eq!(id_of(ask(&picker, &host).await).await, None);
        assert_eq!(host.count("picker-show"), 0);
        let phases = host.phases();
        assert!(phases.contains(&"no_sources".into()));
        assert!(phases.contains(&"handler_error".into()));
    }

    #[tokio::test(start_paused = true)]
    async fn names_reach_the_picker_only() {
        let (picker, host) = (picker(), Fake::with([two(), two()]));
        let answer = ask(&picker, &host).await;
        picker.refresh(&*host).await;
        picker.answer(&*host, &json!("window:7:0"));
        answer.await.expect("task");
        for (kind, message) in host.told.lock().expect("lock").iter() {
            let named = message.to_string().contains("secret");
            assert_eq!(named, kind != "picker-diagnostic", "{kind}");
        }
        assert_eq!(
            host.phases(),
            [
                "request_handler_start",
                "sources_query_start",
                "sources_query_done",
                "picker_shown",
                "sources_query_start",
                "sources_query_done",
                "result_received",
            ]
        );
    }
}
