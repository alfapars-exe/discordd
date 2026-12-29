//! Who may capture the system's sound, and what they are told about it. Port
//! of the owner and lease rules of electron/audio-capture.ts; the capture
//! itself is loopback.rs.
use serde::Serialize;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::watch;
use uuid::Uuid;

pub const STARTUP_LIMIT: Duration = Duration::from_secs(5);
/// More than this waiting for the page is dropped, in whole frames.
pub const MAX_BUFFER: usize = 100 * 1024;

const IN_USE: &str = "System audio capture is already in use.";
const NOT_CURRENT: &str = "System audio capture lease is no longer current.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Header {
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: u16,
    pub format_tag: u32,
}

impl Header {
    pub fn valid(&self) -> bool {
        (8000..=192_000).contains(&self.sample_rate)
            && (1..=8).contains(&self.channels)
            && matches!((self.format_tag, self.bits_per_sample), (3, 32) | (1, 16))
    }

    pub fn frame_len(&self) -> usize {
        usize::from(self.channels) * usize::from(self.bits_per_sample / 8)
    }
}

/// PCM between two deliveries.
#[derive(Default)]
pub struct Pcm {
    pub waiting: Vec<u8>,
    pub dropped: usize,
}

impl Pcm {
    /// `packet` is whole frames, so an overflow drops whole frames only and
    /// cannot shift the channels of what follows.
    pub fn push(&mut self, packet: &[u8]) {
        if self.waiting.len() + packet.len() > MAX_BUFFER {
            self.dropped += self.waiting.len() + packet.len();
            self.waiting.clear();
        } else {
            self.waiting.extend_from_slice(packet);
        }
    }

    pub fn push_silence(&mut self, len: usize) {
        if self.waiting.len() + len > MAX_BUFFER {
            self.dropped += self.waiting.len() + len;
            self.waiting.clear();
        } else {
            self.waiting.resize(self.waiting.len() + len, 0);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Guild,
    P2p,
    Group,
}

/// The kind of a lease request, checked as system-audio-ipc.ts does.
pub fn check_request(request: &Value) -> Result<Kind, String> {
    let kind = match request["kind"].as_str() {
        Some("guild") => Some(Kind::Guild),
        Some("p2p") => Some(Kind::P2p),
        Some("group") => Some(Kind::Group),
        _ => None,
    };
    let source = request["source"].as_str().unwrap_or_default();
    kind.filter(|_| (1..=160).contains(&source.encode_utf16().count()))
        .ok_or_else(|| "Invalid capture source.".into())
}

pub fn check_lease(id: &Value) -> Result<&str, String> {
    id.as_str()
        .filter(|id| (1..=80).contains(&id.encode_utf16().count()))
        .ok_or_else(|| "Invalid capture lease.".into())
}

pub fn check_token(token: &Value) -> Result<&str, String> {
    let is_v4 = |text: &&str| {
        text.len() == 36
            && Uuid::try_parse(text).is_ok_and(|id| {
                id.get_version_num() == 4 && id.get_variant() == uuid::Variant::RFC4122
            })
    };
    token
        .as_str()
        .filter(is_v4)
        .ok_or_else(|| "diagnostic capture token is invalid".into())
}

/// The native side, replaced in the tests.
pub trait Native: Default + Send + Sync + 'static {
    type Context: Clone + Send + 'static;
    /// Starts one capture; it reports with `generation` until it is stopped.
    fn launch(
        &self,
        audio: &Arc<Audio<Self>>,
        context: &Self::Context,
        generation: u64,
        publish: bool,
    ) -> Result<(), &'static str>;
    /// Ends the running capture. Must not wait.
    fn stop(&self);
    fn busy(&self) -> bool;
    fn send(&self, context: &Self::Context, event: Value);
}

type Outcome = Option<Result<(), String>>;
pub type Started = watch::Receiver<Outcome>;

enum Owner {
    /// A lease id, or none for the older start and stop pair.
    Share(Option<(String, Option<Started>)>),
    Diagnostic(String),
}

struct State<C> {
    generation: u64,
    owner: Option<Owner>,
    pending: Option<watch::Sender<Outcome>>,
    running: bool,
    last_error: Option<&'static str>,
    context: Option<C>,
}

pub struct Audio<N: Native> {
    state: Mutex<State<N::Context>>,
    native: N,
}

impl<N: Native> Default for Audio<N> {
    fn default() -> Self {
        Self {
            state: Mutex::new(State {
                generation: 0,
                owner: None,
                pending: None,
                running: false,
                last_error: None,
                context: None,
            }),
            native: N::default(),
        }
    }
}

pub const CANCELLED: &str = "System audio capture start was cancelled.";

/// Waits for the header, for at most the start-up limit.
pub async fn wait<N: Native>(
    audio: &Audio<N>,
    (generation, mut started): (u64, Started),
) -> Result<(), String> {
    let cancelled = || Err(CANCELLED.to_owned());
    let ready = async {
        match started.wait_for(Option::is_some).await {
            Ok(outcome) => outcome.clone().unwrap_or_else(cancelled),
            Err(_) => cancelled(),
        }
    };
    if let Ok(outcome) = tokio::time::timeout(STARTUP_LIMIT, ready).await {
        return outcome;
    }
    audio.start_failed(generation, "startup_timeout");
    match started.borrow().clone() {
        Some(outcome) => outcome,
        None => cancelled(),
    }
}

impl<N: Native> Audio<N> {
    fn state(&self) -> MutexGuard<'_, State<N::Context>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn busy(&self) -> bool {
        self.native.busy()
    }

    pub fn status(&self) -> Value {
        let state = self.state();
        let (name, reason) = if state.pending.is_some() {
            ("starting", None)
        } else if state.running {
            ("running", None)
        } else if state.last_error.is_some() {
            ("error", state.last_error)
        } else {
            ("stopped", None)
        };
        let mut status = json!({ "state": name });
        if let Some(reason) = reason {
            status["reason"] = reason.into();
        }
        match state.owner {
            Some(Owner::Share(_)) => status["owner"] = "screen_share".into(),
            Some(Owner::Diagnostic(_)) => status["owner"] = "diagnostic".into(),
            None => {}
        }
        status
    }

    /// Only a screen share hears about its capture.
    fn send(&self, state: &State<N::Context>, kind: &str, more: Value) {
        let (Some(Owner::Share(lease)), Some(context)) = (&state.owner, &state.context) else {
            return;
        };
        let mut event = json!({ "event": kind, "value": more });
        if let Some((id, _)) = lease {
            event["lease"] = id.as_str().into();
        }
        self.native.send(context, event);
    }

    fn launch(
        self: &Arc<Self>,
        state: &mut State<N::Context>,
        context: &N::Context,
    ) -> (u64, Started) {
        self.halt(state, "System audio capture start was superseded.");
        state.generation += 1;
        state.last_error = None;
        state.context = Some(context.clone());
        let (tx, rx) = watch::channel(None);
        state.pending = Some(tx);
        let publish = matches!(state.owner, Some(Owner::Share(_)));
        let generation = state.generation;
        if let Err(reason) = self.native.launch(self, context, generation, publish) {
            self.fail(state, reason);
        }
        (generation, rx)
    }

    /// Ends the native capture and makes everything it still says stale.
    fn halt(&self, state: &mut State<N::Context>, why: &str) {
        if let Some(pending) = state.pending.take() {
            pending.send_replace(Some(Err(why.into())));
        }
        state.running = false;
        state.generation += 1;
        self.native.stop();
    }

    fn release(&self, state: &mut State<N::Context>) {
        self.halt(state, "System audio capture start was cancelled.");
        state.owner = None;
        state.last_error = None;
    }

    fn fail(&self, state: &mut State<N::Context>, reason: &'static str) {
        self.send(state, "error", format!("START ERROR: {reason}").into());
        self.send(state, "stopped", Value::Null);
        let why = format!("System audio capture could not start ({reason}).");
        self.halt(state, &why);
        state.last_error = Some(reason);
        state.owner = None;
    }

    pub fn start(self: &Arc<Self>, context: &N::Context) -> Result<(u64, Started), String> {
        let mut state = self.state();
        if matches!(state.owner, Some(Owner::Share(Some(_)))) {
            return Err(IN_USE.into());
        }
        // A share has priority over a diagnostic run.
        state.owner = Some(Owner::Share(None));
        Ok(self.launch(&mut state, context))
    }

    pub fn stop(&self) {
        let mut state = self.state();
        if matches!(state.owner, Some(Owner::Share(None))) {
            self.release(&mut state);
        }
    }

    pub fn reserve(&self, kind: Kind) -> Result<String, String> {
        let mut state = self.state();
        if kind == Kind::Guild && matches!(state.owner, Some(Owner::Diagnostic(_))) {
            self.release(&mut state);
        }
        if state.owner.is_some() {
            return Err(IN_USE.into());
        }
        let id = Uuid::new_v4().to_string();
        state.owner = Some(Owner::Share(Some((id.clone(), None))));
        Ok(id)
    }

    /// Starting a lease twice waits for the same start.
    pub fn start_lease(
        self: &Arc<Self>,
        context: &N::Context,
        id: &str,
    ) -> Result<(u64, Started), String> {
        let mut state = self.state();
        match &state.owner {
            Some(Owner::Share(Some((current, started)))) if current == id => {
                if let Some(started) = started {
                    return Ok((state.generation, started.clone()));
                }
            }
            _ => return Err(NOT_CURRENT.into()),
        }
        let (generation, started) = self.launch(&mut state, context);
        if let Some(Owner::Share(Some((_, slot)))) = &mut state.owner {
            *slot = Some(started.clone());
        }
        Ok((generation, started))
    }

    pub fn release_lease(&self, id: &str) -> bool {
        let mut state = self.state();
        let current = matches!(&state.owner, Some(Owner::Share(Some((own, _)))) if own == id);
        if current {
            self.send(&state, "stopped", Value::Null);
            self.release(&mut state);
        }
        current
    }

    pub fn start_diagnostic(
        self: &Arc<Self>,
        context: &N::Context,
    ) -> Result<(String, (u64, Started)), String> {
        let mut state = self.state();
        if state.owner.is_some() {
            return Err(IN_USE.into());
        }
        let token = Uuid::new_v4().to_string();
        state.owner = Some(Owner::Diagnostic(token.clone()));
        Ok((token, self.launch(&mut state, context)))
    }

    pub fn stop_diagnostic(&self, token: &str) -> bool {
        let mut state = self.state();
        let current = matches!(&state.owner, Some(Owner::Diagnostic(own)) if own == token);
        if current {
            self.release(&mut state);
        }
        current
    }

    /// The document that held the lease is gone. A diagnostic run goes on, as
    /// in Electron; its token is lost, but a guild share may take over.
    pub fn retire(&self) {
        let mut state = self.state();
        if matches!(state.owner, Some(Owner::Share(_))) {
            self.release(&mut state);
        }
    }

    pub fn stop_all(&self) {
        let mut state = self.state();
        self.halt(
            &mut state,
            "System audio capture start was cancelled during shutdown.",
        );
        state.owner = None;
        state.last_error = None;
    }

    // ─── From the capture thread ───

    /// False when the capture must end.
    pub fn started(&self, generation: u64, header: Header) -> bool {
        let mut state = self.state();
        if state.generation != generation {
            return false;
        }
        if !header.valid() {
            self.fail(&mut state, "invalid_audio_format");
            return false;
        }
        self.send(&state, "header", json!(header));
        state.running = true;
        if let Some(pending) = state.pending.take() {
            pending.send_replace(Some(Ok(())));
        }
        true
    }

    /// `write` puts the PCM where the page can read it and says where.
    pub fn deliver(&self, generation: u64, write: impl FnOnce() -> Option<Value>) {
        let state = self.state();
        if state.generation == generation
            && let Some(place) = write()
        {
            self.send(&state, "data", place);
        }
    }

    pub fn start_failed(&self, generation: u64, reason: &'static str) {
        let mut state = self.state();
        if state.generation == generation && state.pending.is_some() {
            self.fail(&mut state, reason);
        }
    }

    /// The capture ended without being asked to.
    pub fn ended(&self, generation: u64, code: i32) {
        let mut state = self.state();
        if state.generation != generation {
            return;
        }
        if state.pending.is_some() {
            self.fail(&mut state, "exited_before_ready");
            return;
        }
        self.send(&state, "error", format!("EXIT code={code}").into());
        self.send(&state, "stopped", Value::Null);
        self.halt(&mut state, "");
        state.last_error = Some("runtime_error");
        state.owner = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    const HEADER: Header = Header {
        sample_rate: 48_000,
        channels: 2,
        bits_per_sample: 32,
        format_tag: 3,
    };

    #[derive(Default)]
    struct Fake {
        launched: AtomicUsize,
        stopped: AtomicUsize,
        sent: Mutex<Vec<Value>>,
        refuse: Mutex<Option<&'static str>>,
    }

    impl Native for Fake {
        type Context = ();
        fn launch(
            &self,
            _: &Arc<Audio<Self>>,
            _: &(),
            _: u64,
            _: bool,
        ) -> Result<(), &'static str> {
            self.launched.fetch_add(1, SeqCst);
            self.refuse.lock().expect("lock").map_or(Ok(()), Err)
        }
        fn stop(&self) {
            self.stopped.fetch_add(1, SeqCst);
        }
        fn busy(&self) -> bool {
            false
        }
        fn send(&self, _: &(), event: Value) {
            self.sent.lock().expect("lock").push(event);
        }
    }

    type Fixture = Arc<Audio<Fake>>;

    fn events(audio: &Fixture) -> Vec<String> {
        let sent = audio.native.sent.lock().expect("lock");
        let name = |event: &Value| event["event"].as_str().expect("event").to_owned();
        sent.iter().map(name).collect()
    }

    fn state(audio: &Fixture) -> String {
        audio.status()["state"].as_str().expect("state").into()
    }

    #[tokio::test]
    async fn a_start_resolves_with_a_valid_header_only() {
        let audio = Fixture::default();
        let run = audio.start(&()).expect("start");
        assert!(run.1.borrow().is_none());
        let generation = run.0;
        assert_eq!(
            audio.status(),
            json!({ "state": "starting", "owner": "screen_share" })
        );
        assert!(audio.started(generation, HEADER));
        assert_eq!(wait(&audio, run).await, Ok(()));
        assert_eq!(state(&audio), "running");
        let sent = audio.native.sent.lock().expect("lock")[0].clone();
        assert_eq!(
            sent,
            json!({ "event": "header", "value":
            { "sampleRate": 48000, "channels": 2, "bitsPerSample": 32, "formatTag": 3 } })
        );

        audio.stop();
        assert_eq!(audio.status(), json!({ "state": "stopped" }));
        let run = audio.start(&()).expect("start");
        assert!(!audio.started(
            run.0,
            Header {
                sample_rate: 0,
                ..HEADER
            }
        ));
        let error = wait(&audio, run).await.expect_err("format");
        assert_eq!(
            error,
            "System audio capture could not start (invalid_audio_format)."
        );
        assert_eq!(events(&audio), ["header", "error", "stopped"]);
    }

    #[test]
    fn header_formats() {
        for (rate, channels, bits, tag, valid) in [
            (48_000, 2, 32, 3, true),
            (8_000, 1, 16, 1, true),
            (192_000, 8, 32, 3, true),
            (192_001, 2, 32, 3, false),
            (48_000, 9, 32, 3, false),
            (48_000, 0, 32, 3, false),
            (48_000, 2, 16, 3, false),
            (48_000, 2, 32, 1, false),
        ] {
            let header = Header {
                sample_rate: rate,
                channels,
                bits_per_sample: bits,
                format_tag: tag,
            };
            assert_eq!(header.valid(), valid, "{header:?}");
        }
    }

    #[test]
    fn an_overflow_drops_whole_frames_only() {
        let mut pcm = Pcm::default();
        let packet = vec![1; 8 * 480];
        for _ in 0..26 {
            pcm.push(&packet);
        }
        assert_eq!(pcm.waiting.len(), 26 * packet.len());
        pcm.push(&packet);
        assert_eq!((pcm.waiting.len(), pcm.dropped), (0, 27 * packet.len()));
        pcm.push_silence(8);
        pcm.push(&[2; 8]);
        assert_eq!(pcm.waiting, [[0; 8], [2; 8]].concat());
    }

    #[tokio::test]
    async fn an_exit_before_and_after_the_header() {
        let audio = Fixture::default();
        let run = audio.start(&()).expect("start");
        audio.ended(run.0, 1);
        let error = wait(&audio, run).await.expect_err("exit");
        assert!(error.contains("exited_before_ready"), "{error}");
        assert_eq!(
            audio.status(),
            json!({ "state": "error", "reason": "exited_before_ready" })
        );

        let run = audio.start(&()).expect("start");
        assert!(audio.started(run.0, HEADER));
        audio.ended(run.0, 1);
        // Whatever the old thread still says is not heard.
        assert!(!audio.started(run.0, HEADER));
        audio.deliver(run.0, || panic!("not asked"));
        audio.ended(run.0, 1);
        assert_eq!(
            events(&audio),
            ["error", "stopped", "header", "error", "stopped"]
        );
        assert_eq!(
            audio.native.sent.lock().expect("lock")[3]["value"],
            "EXIT code=1"
        );
        assert_eq!(
            audio.status(),
            json!({ "state": "error", "reason": "runtime_error" })
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_start_times_out() {
        let audio = Fixture::default();
        let (_, run) = audio.start_diagnostic(&()).expect("start");
        let generation = run.0;
        let error = wait(&audio, run).await.expect_err("timeout");
        assert!(error.contains("startup_timeout"), "{error}");
        assert!(!audio.started(generation, HEADER));
        assert_eq!(
            audio.status(),
            json!({ "state": "error", "reason": "startup_timeout" })
        );
        assert!(events(&audio).is_empty());
    }

    #[tokio::test]
    async fn a_refused_thread_is_a_failed_start() {
        let audio = Fixture::default();
        *audio.native.refuse.lock().expect("lock") = Some("spawn_failed");
        let run = audio.start(&()).expect("start");
        let error = wait(&audio, run).await.expect_err("refused");
        assert!(error.contains("spawn_failed"), "{error}");
        assert_eq!(
            audio.status(),
            json!({ "state": "error", "reason": "spawn_failed" })
        );
    }

    #[tokio::test]
    async fn stopping_a_start_cancels_it() {
        let audio = Fixture::default();
        let run = audio.start(&()).expect("start");
        audio.stop();
        assert!(!audio.started(run.0, HEADER));
        let error = wait(&audio, run).await.expect_err("cancelled");
        assert_eq!(error, "System audio capture start was cancelled.");
        assert!(events(&audio).is_empty());
    }

    #[test]
    fn diagnostics_publish_nothing_and_have_one_owner() {
        let audio = Fixture::default();
        let (token, run) = audio.start_diagnostic(&()).expect("start");
        assert_eq!(
            audio.status(),
            json!({ "state": "starting", "owner": "diagnostic" })
        );
        assert!(audio.started(run.0, HEADER));
        audio.deliver(run.0, || Some(json!({})));
        assert!(!audio.stop_diagnostic("not-the-owner"));
        assert_eq!(state(&audio), "running");
        assert!(audio.stop_diagnostic(&token));
        assert_eq!(state(&audio), "stopped");
        assert!(events(&audio).is_empty());

        let run = audio.start(&()).expect("start");
        audio.started(run.0, HEADER);
        assert_eq!(audio.start_diagnostic(&()).err().as_deref(), Some(IN_USE));
        assert_eq!(audio.status()["owner"], "screen_share");
    }

    #[test]
    fn a_share_takes_over_from_a_diagnostic() {
        let audio = Fixture::default();
        let (token, _) = audio.start_diagnostic(&()).expect("start");
        audio.start(&()).expect("start");
        assert!(!audio.stop_diagnostic(&token));
        assert_eq!(
            audio.status(),
            json!({ "state": "starting", "owner": "screen_share" })
        );
        audio.stop();

        let (token, _) = audio.start_diagnostic(&()).expect("start");
        assert_eq!(audio.reserve(Kind::Group).err().as_deref(), Some(IN_USE));
        assert_eq!(audio.reserve(Kind::P2p).err().as_deref(), Some(IN_USE));
        assert!(audio.reserve(Kind::Guild).is_ok());
        assert!(!audio.stop_diagnostic(&token));
    }

    #[tokio::test]
    async fn a_lease_belongs_to_its_id() {
        let audio = Fixture::default();
        let id = audio.reserve(Kind::Guild).expect("reserve");
        assert_eq!(audio.native.launched.load(SeqCst), 0);
        assert_eq!(audio.reserve(Kind::Group).err().as_deref(), Some(IN_USE));
        assert_eq!(
            audio.start_lease(&(), "other").err().as_deref(),
            Some(NOT_CURRENT)
        );
        let first = audio.start_lease(&(), &id).expect("start");
        let second = audio.start_lease(&(), &id).expect("start");
        assert_eq!(audio.native.launched.load(SeqCst), 1);
        let generation = first.0;
        assert!(audio.started(generation, HEADER));
        assert_eq!(wait(&audio, first).await, Ok(()));
        assert_eq!(wait(&audio, second).await, Ok(()));

        // The older pair can neither stop nor replace it.
        audio.stop();
        assert_eq!(state(&audio), "running");
        assert_eq!(audio.start(&()).err().as_deref(), Some(IN_USE));
        assert!(!audio.release_lease("other"));
        audio.deliver(generation, || Some(json!({ "slot": 1 })));
        audio.deliver(generation, || None);
        assert!(audio.release_lease(&id));
        assert_eq!(events(&audio), ["header", "data", "stopped"]);
        let sent = audio.native.sent.lock().expect("lock").clone();
        assert!(sent.iter().all(|event| event["lease"] == id.as_str()));

        let next = audio.reserve(Kind::Group).expect("reserve");
        assert_ne!(next, id);
        assert!(!audio.release_lease(&id));
        assert_eq!(audio.status()["owner"], "screen_share");
    }

    #[tokio::test]
    async fn a_new_document_ends_the_lease_of_the_old_one() {
        let audio = Fixture::default();
        let id = audio.reserve(Kind::P2p).expect("reserve");
        let run = audio.start_lease(&(), &id).expect("start");
        let old = run.0;
        audio.retire();
        assert!(
            wait(&audio, run)
                .await
                .expect_err("retired")
                .contains("cancelled")
        );
        let next = audio.reserve(Kind::Group).expect("reserve");
        let run = audio.start_lease(&(), &next).expect("start");
        assert!(!audio.started(old, HEADER));
        assert_eq!(state(&audio), "starting");
        assert!(audio.started(run.0, HEADER));
        audio.stop_all();
        assert_eq!(audio.status(), json!({ "state": "stopped" }));
    }

    #[test]
    fn input_checks() {
        for (request, valid) in [
            (json!({ "kind": "guild", "source": "a" }), true),
            (json!({ "kind": "p2p", "source": "a".repeat(160) }), true),
            (json!({ "kind": "group", "source": "a".repeat(161) }), false),
            (json!({ "kind": "group", "source": "" }), false),
            (json!({ "kind": "other", "source": "a" }), false),
            (json!({ "kind": "guild", "source": 1 }), false),
            (json!(null), false),
        ] {
            assert_eq!(check_request(&request).is_ok(), valid, "{request}");
        }
        assert!(check_lease(&json!("a")).is_ok());
        for bad in [json!(""), json!("a".repeat(81)), json!(1), json!(null)] {
            assert_eq!(check_lease(&bad), Err("Invalid capture lease.".into()));
        }
        let token = Uuid::new_v4().to_string();
        assert!(check_token(&json!(token)).is_ok());
        assert!(check_token(&json!(token.to_uppercase())).is_ok());
        for bad in [
            json!(token.replace('-', "")),
            json!("00000000-0000-1000-8000-000000000000"),
            json!("00000000-0000-4000-0000-000000000000"),
            json!(null),
        ] {
            assert!(check_token(&bad).is_err(), "{bad}");
        }
    }
}
