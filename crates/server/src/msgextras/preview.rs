//! services/link_preview_service.go: GetPreview with its flight dedupe (128
//! pending URLs, one fetch per normalized URL, 10-second flight deadline,
//! cancelled when its last waiter leaves), the four-fetch semaphore, the
//! link_previews cache (24 h, one minute for a failure) and the YouTube
//! oEmbed path, plus repository/link_preview_repository.go.
//!
//! `stop` is the service's Stop: it cancels the lifecycle under the lock
//! that admits flights, so every later `get` answers `Canceled`, cancels the
//! running flights and joins them. A flight stays in `pending` until its
//! worker is done, as in Go, so a caller that joins a cancelled flight gets
//! its cancellation.
use crate::logx::err_text;

use super::fetch::{self, Client, FetchErr, Limit};
use super::gourl::{self, Url};
use super::html;
use crate::epoch_micros;
use crate::gohttp;
use crate::gojson::{self, Kind};
use crate::gotime::rfc3339_nano;
use futures_util::FutureExt;
use sqlx::{PgPool, Row};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{Semaphore, watch};

const CACHE_TTL_MICROS: i64 = 24 * 3600 * 1_000_000;
const FAILURE_TTL_MICROS: i64 = 60 * 1_000_000;
const MAX_BODY: u64 = 512 * 1024;
const MAX_PENDING: usize = 128;
const DEFAULT_OEMBED_BASE: &[u8] = b"https://www.youtube.com/oembed";

/// models.LinkPreview; byte strings because Go's may hold invalid UTF-8.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Preview {
    pub url: Vec<u8>,
    pub title: Option<Vec<u8>>,
    pub description: Option<Vec<u8>>,
    pub image_url: Option<Vec<u8>>,
    pub site_name: Option<Vec<u8>>,
    pub favicon_url: Option<Vec<u8>>,
    pub fetched_at: String,
    pub error: bool,
}

/// encoding/json's string form of a byte string: invalid UTF-8 bytes are
/// written as `\ufffd`, the rest as json.Marshal escapes it.
pub fn json_bytes(b: &[u8]) -> String {
    let mut out = String::from("\"");
    let mut rest = b;
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(s) => {
                let q = crate::goresp::json_string(s);
                out.push_str(&q[1..q.len() - 1]);
                break;
            }
            Err(e) => {
                let good = e.valid_up_to();
                let q =
                    crate::goresp::json_string(std::str::from_utf8(&rest[..good]).unwrap_or(""));
                out.push_str(&q[1..q.len() - 1]);
                let bad = e.error_len().unwrap_or(rest.len() - good);
                for _ in 0..bad {
                    out.push_str("\\ufffd");
                }
                rest = &rest[good + bad..];
            }
        }
    }
    out.push('"');
    out
}

fn opt_json(v: &Option<Vec<u8>>) -> String {
    v.as_ref()
        .map_or_else(|| "null".to_string(), |b| json_bytes(b))
}

impl Preview {
    pub fn to_json(&self) -> String {
        crate::goresp::Obj::new()
            .raw("url", &json_bytes(&self.url))
            .raw("title", &opt_json(&self.title))
            .raw("description", &opt_json(&self.description))
            .raw("image_url", &opt_json(&self.image_url))
            .raw("site_name", &opt_json(&self.site_name))
            .raw("favicon_url", &opt_json(&self.favicon_url))
            .str("fetched_at", &self.fetched_at)
            .finish()
    }
}

/// A previewFailure (status, code, kind, cause) or a cancellation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewErr {
    Failure {
        status: u16,
        code: &'static str,
        kind: &'static str,
        /// The cause's text: previewFailure.Error() is `code: cause`.
        cause: String,
    },
    /// context.Canceled: the flight was cancelled.
    Canceled,
}

fn failure(status: u16, code: &'static str, kind: &'static str, cause: &str) -> PreviewErr {
    PreviewErr::Failure {
        status,
        code,
        kind,
        cause: cause.to_string(),
    }
}

fn timed_out() -> PreviewErr {
    failure(
        504,
        "PREVIEW_TIMEOUT",
        "timeout",
        "preview upstream timed out",
    )
}

/// classifyPreviewFetch.
fn classify(e: &FetchErr) -> PreviewErr {
    match e {
        FetchErr::Canceled => PreviewErr::Canceled,
        FetchErr::Blocked(m) => failure(403, "PREVIEW_BLOCKED", "validation", m),
        FetchErr::Timeout => timed_out(),
        FetchErr::Upstream(m) => failure(502, "PREVIEW_UPSTREAM", "upstream", m),
    }
}

type Outcome = Result<Preview, PreviewErr>;

/// A flight's context: `cancel` is f.cancel (and the lifecycle's stop), seen
/// by the blocking fetch through its sockets and by the worker through
/// `done`.
#[derive(Clone)]
struct FlightCtx {
    cancel: gohttp::Cancel,
    wake: Arc<tokio::sync::Notify>,
}

impl FlightCtx {
    fn new() -> FlightCtx {
        FlightCtx {
            cancel: gohttp::Cancel::new(),
            wake: Arc::new(tokio::sync::Notify::new()),
        }
    }

    fn cancel(&self) {
        self.cancel.cancel();
        self.wake.notify_waiters();
    }

    /// ctx.Done for a cancellation.
    async fn done(&self) {
        loop {
            let notified = self.wake.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.cancel.is_canceled() {
                return;
            }
            notified.await;
        }
    }
}

struct Flight {
    rx: watch::Receiver<Option<Outcome>>,
    waiters: usize,
    ctx: FlightCtx,
}

#[derive(Default)]
struct Pending {
    flights: HashMap<Vec<u8>, Arc<Mutex<Flight>>>,
    /// The lifecycle context was cancelled.
    stopped: bool,
}

pub struct LinkPreviews {
    pool: PgPool,
    client: Client,
    oembed_base: Vec<u8>,
    pending: Mutex<Pending>,
    sem: Arc<Semaphore>,
    /// Tests run without the database: no cache, and the request id of
    /// each cache write is recorded instead.
    #[cfg(test)]
    no_db: Option<CacheWrites>,
}

/// The request id of each cache write a test service made.
#[cfg(test)]
type CacheWrites = Arc<Mutex<Vec<Option<String>>>>;

/// isYouTubeHost.
fn is_youtube_host(host: &[u8]) -> bool {
    let mut h: &[u8] = host;
    for p in [&b"www."[..], b"m.", b"music."] {
        if let Some(rest) = h.strip_prefix(p) {
            h = rest;
        }
    }
    h == b"youtube.com" || h == b"youtu.be"
}

/// strings.ToLower over bytes: invalid bytes become U+FFFD, letters take
/// their simple lower-case mapping.
fn to_lower(s: &[u8]) -> Vec<u8> {
    if s.is_ascii() {
        return s.to_ascii_lowercase();
    }
    let text = String::from_utf8_lossy(s);
    text.chars()
        .map(|c| c.to_lowercase().next().unwrap_or(c))
        .collect::<String>()
        .into_bytes()
}

/// GetPreview's validation and cache key: the parsed URL without its
/// fragment, host lower-cased, and its String form.
fn normalize(raw: &[u8]) -> Option<(Url, Vec<u8>)> {
    let mut parsed = gourl::parse(raw)?;
    if raw.len() > 4096
        || parsed.host.is_empty()
        || parsed.user.is_some()
        || (parsed.scheme != b"http" && parsed.scheme != b"https")
    {
        return None;
    }
    parsed.fragment.clear();
    parsed.host = to_lower(&parsed.host);
    let key = parsed.string();
    Some((parsed, key))
}

/// Waiter bookkeeping: the last waiter to leave cancels the flight, whose
/// worker then removes it.
struct Waiter<'a> {
    svc: &'a LinkPreviews,
    flight: Arc<Mutex<Flight>>,
}

impl Drop for Waiter<'_> {
    fn drop(&mut self) {
        let _pending = self.svc.pending.lock().unwrap_or_else(|e| e.into_inner());
        let mut f = self.flight.lock().unwrap_or_else(|e| e.into_inner());
        f.waiters -= 1;
        if f.waiters == 0 {
            f.ctx.cancel();
        }
    }
}

/// fmt.Sprint(recovered) for a Rust panic payload.
fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "panic".to_string()
    }
}

/// The worker's frame around loadPreview: a panic is what Go's recover
/// records and answers. Nothing else ends it early: loadPreview watches the
/// flight's cancellation and deadline itself, and returns only once its
/// fetch has ended, so the flight keeps its place among the pending ones
/// and its semaphore slot until then, as Go's worker does.
async fn guarded(work: impl Future<Output = Outcome>) -> Outcome {
    match std::panic::AssertUnwindSafe(work).catch_unwind().await {
        Ok(out) => out,
        Err(payload) => {
            let text = panic_text(payload.as_ref());
            crate::logx::Rec::error("service.link_preview", "preview worker panic")
                .str("event_code", "PREVIEW_PANIC")
                .str("panic", &text)
                .log();
            Err(failure(
                500,
                "PREVIEW_INTERNAL",
                "internal",
                "preview worker panic",
            ))
        }
    }
}

impl LinkPreviews {
    pub fn new(pool: PgPool) -> Self {
        LinkPreviews {
            pool,
            client: Client::new(),
            oembed_base: DEFAULT_OEMBED_BASE.to_vec(),
            pending: Mutex::new(Pending::default()),
            sem: Arc::new(Semaphore::new(4)),
            #[cfg(test)]
            no_db: None,
        }
    }

    /// Stop: no flight is admitted any more, the running ones are cancelled
    /// and joined. main calls it first on shutdown, while HTTP still serves.
    pub async fn stop(&self) {
        let running: Vec<watch::Receiver<Option<Outcome>>> = {
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            pending.stopped = true;
            pending
                .flights
                .values()
                .map(|flight| {
                    let f = flight.lock().unwrap_or_else(|e| e.into_inner());
                    f.ctx.cancel();
                    f.rx.clone()
                })
                .collect()
        };
        for mut rx in running {
            let _ = rx.wait_for(Option::is_some).await;
        }
    }

    /// GetPreview.
    pub async fn get(self: &Arc<Self>, raw: &[u8]) -> Outcome {
        let Some((parsed, key)) = normalize(raw) else {
            return Err(failure(
                400,
                "PREVIEW_INVALID_URL",
                "validation",
                "invalid preview URL",
            ));
        };
        let (flight, mut rx) = {
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            if pending.stopped {
                return Err(PreviewErr::Canceled);
            }
            let flight = match pending.flights.get(&key) {
                Some(f) => f.clone(),
                None => {
                    if pending.flights.len() >= MAX_PENDING {
                        return Err(failure(
                            503,
                            "PREVIEW_BUSY",
                            "capacity",
                            "preview capacity exhausted",
                        ));
                    }
                    let (tx, rx) = watch::channel(None);
                    let ctx = FlightCtx::new();
                    let flight = Arc::new(Mutex::new(Flight {
                        rx,
                        waiters: 0,
                        ctx: ctx.clone(),
                    }));
                    pending.flights.insert(key.clone(), flight.clone());
                    // The flight's context carries the first requester's
                    // request id (pkg.WithRequestID), and nothing else of
                    // its request.
                    let rid = crate::logx::current()
                        .map(|r| r.request_id.clone())
                        .unwrap_or_default();
                    let worker = self.clone().run(key, parsed, flight.clone(), ctx, tx);
                    tokio::spawn(crate::logx::scope(
                        crate::logx::Request::new(rid, "", ""),
                        worker,
                    ));
                    flight
                }
            };
            let rx = {
                let mut f = flight.lock().unwrap_or_else(|e| e.into_inner());
                f.waiters += 1;
                f.rx.clone()
            };
            (flight, rx)
        };
        let _waiter = Waiter { svc: self, flight };
        match rx.wait_for(Option::is_some).await {
            Ok(v) => v.clone().unwrap_or(Err(PreviewErr::Canceled)),
            Err(_) => Err(PreviewErr::Canceled),
        }
    }

    /// runPreview: the flight's worker, under a ten-second deadline; a
    /// panic is the 500 Go's recover answers. The flight leaves `pending`
    /// once loadPreview has returned, its fetch included.
    async fn run(
        self: Arc<Self>,
        key: Vec<u8>,
        parsed: Url,
        flight: Arc<Mutex<Flight>>,
        ctx: FlightCtx,
        tx: watch::Sender<Option<Outcome>>,
    ) {
        let deadline = Instant::now() + Duration::from_secs(10);
        let out = guarded(self.load(&key, &parsed, deadline, &ctx)).await;
        // f.cancel(): whatever the fetch still holds is torn down.
        ctx.cancel();
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if pending
            .flights
            .get(&key)
            .is_some_and(|cur| Arc::ptr_eq(cur, &flight))
        {
            pending.flights.remove(&key);
        }
        let _ = tx.send(Some(out));
    }

    /// GetByURL: Ok(None) when absent.
    async fn cached(&self, url: &[u8]) -> Result<Option<(Preview, i64)>, String> {
        #[cfg(test)]
        if self.no_db.is_some() {
            return Ok(None);
        }
        // PostgreSQL refuses a parameter that is not UTF-8, as it does Go's.
        let url = std::str::from_utf8(url).map_err(|e| err_text(&e))?;
        let row = sqlx::query(concat!(
            "SELECT url, title, description, image_url, site_name, favicon_url, ",
            epoch_micros!("fetched_at"),
            ", error FROM link_previews WHERE url = $1"
        ))
        .bind(url)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| err_text(&e))?;
        let Some(row) = row else {
            return Ok(None);
        };
        let get = |i: usize| -> Result<Option<Vec<u8>>, String> {
            Ok(row
                .try_get::<Option<String>, _>(i)
                .map_err(|e| err_text(&e))?
                .map(String::into_bytes))
        };
        let fetched: i64 = row.try_get(6).map_err(|e| err_text(&e))?;
        let flag: i64 = row.try_get(7).map_err(|e| err_text(&e))?;
        let url: String = row.try_get(0).map_err(|e| err_text(&e))?;
        Ok(Some((
            Preview {
                url: url.into_bytes(),
                title: get(1)?,
                description: get(2)?,
                image_url: get(3)?,
                site_name: get(4)?,
                favicon_url: get(5)?,
                fetched_at: rfc3339_nano(fetched),
                error: flag == 1,
            },
            fetched,
        )))
    }

    /// storePreview: the upsert under the flight's context and a second of
    /// its own. A failure is logged with the flight's request id, unless the
    /// flight's context has ended by then (cancelled or past its deadline:
    /// the write fails and Go stays silent).
    async fn store(&self, p: &Preview, host: &[u8], deadline: Instant, ctx: &FlightCtx) {
        if Instant::now() >= deadline || ctx.cancel.is_canceled() {
            return;
        }
        #[cfg(test)]
        if let Some(seen) = &self.no_db {
            let rid = crate::logx::current().map(|r| r.request_id.clone());
            seen.lock().unwrap_or_else(|e| e.into_inner()).push(rid);
            return;
        }
        let text = |b: &Option<Vec<u8>>| -> Result<Option<String>, ()> {
            b.as_ref()
                .map(|v| String::from_utf8(v.clone()).map_err(|_| ()))
                .transpose()
        };
        let (Ok(url), Ok(title), Ok(desc), Ok(image), Ok(site), Ok(fav)) = (
            String::from_utf8(p.url.clone()),
            text(&p.title),
            text(&p.description),
            text(&p.image_url),
            text(&p.site_name),
            text(&p.favicon_url),
        ) else {
            eprintln!(
                "WARN service.link_preview preview cache write failed event_code=PREVIEW_CACHE_WRITE error_kind=database host={} err=invalid byte sequence for encoding \"UTF8\"",
                String::from_utf8_lossy(host)
            );
            crate::logx::Rec::warn("service.link_preview", "preview cache write failed")
                .str("event_code", "PREVIEW_CACHE_WRITE")
                .str("error_kind", "database")
                .str("host", &String::from_utf8_lossy(host))
                .err("err", "invalid byte sequence for encoding \"UTF8\"")
                .ctx()
                .forward();
            return;
        };
        let write = sqlx::query(
            "INSERT INTO link_previews (url, title, description, image_url, site_name, favicon_url, fetched_at, error)
             VALUES ($1, $2, $3, $4, $5, $6, CURRENT_TIMESTAMP, $7)
             ON CONFLICT(url) DO UPDATE SET
                title = excluded.title,
                description = excluded.description,
                image_url = excluded.image_url,
                site_name = excluded.site_name,
                favicon_url = excluded.favicon_url,
                fetched_at = excluded.fetched_at,
                error = excluded.error",
        )
        .bind(url)
        .bind(title)
        .bind(desc)
        .bind(image)
        .bind(site)
        .bind(fav)
        .bind(i64::from(p.error))
        .execute(&self.pool);
        let limit = (Instant::now() + Duration::from_secs(1)).min(deadline);
        let res = tokio::select! {
            biased;
            () = ctx.done() => return,
            r = tokio::time::timeout_at(limit.into(), write) => r,
        };
        let err = match res {
            Ok(Ok(_)) => return,
            Ok(Err(e)) => err_text(&e),
            Err(_) => "context deadline exceeded".to_string(),
        };
        if Instant::now() >= deadline || ctx.cancel.is_canceled() {
            return;
        }
        eprintln!(
            "WARN service.link_preview preview cache write failed event_code=PREVIEW_CACHE_WRITE error_kind=database host={} err={err}",
            String::from_utf8_lossy(host)
        );
        crate::logx::Rec::warn("service.link_preview", "preview cache write failed")
            .str("event_code", "PREVIEW_CACHE_WRITE")
            .str("error_kind", "database")
            .str("host", &String::from_utf8_lossy(host))
            .err("err", &err)
            .ctx()
            .forward();
    }

    /// loadPreview.
    async fn load(&self, key: &[u8], parsed: &Url, deadline: Instant, ctx: &FlightCtx) -> Outcome {
        // The cache read under the flight's context: its cancellation is
        // the read's (a context.Canceled under the failure, 503 at the
        // handler, as Canceled is).
        let lookup = tokio::select! {
            biased;
            () = ctx.done() => return Err(PreviewErr::Canceled),
            r = tokio::time::timeout(Duration::from_secs(1), self.cached(key)) => r,
        };
        let cached = match lookup {
            Ok(Ok(c)) => c,
            Ok(Err(e)) => {
                eprintln!("ERROR service.link_preview cache read: {e}");
                return Err(failure(500, "PREVIEW_CACHE_READ", "database", &e));
            }
            Err(_) => {
                return Err(failure(
                    500,
                    "PREVIEW_CACHE_READ",
                    "database",
                    "context deadline exceeded",
                ));
            }
        };
        if let Some((p, fetched)) = cached {
            let ttl = if p.error {
                FAILURE_TTL_MICROS
            } else {
                CACHE_TTL_MICROS
            };
            let age = (crate::gotime::now_nanos() / 1000) as i64 - fetched;
            if age >= 0 && age < ttl {
                if p.error {
                    return Err(failure(
                        502,
                        "PREVIEW_CACHED_FAILURE",
                        "cached",
                        "cached preview failure",
                    ));
                }
                return Ok(p);
            }
        }
        // The semaphore, or the flight's end: classifyPreviewFetch of its
        // context's error (Canceled, or 504 at the deadline).
        let _permit = tokio::select! {
            biased;
            () = ctx.done() => return Err(PreviewErr::Canceled),
            () = tokio::time::sleep_until(deadline.into()) => return Err(timed_out()),
            p = self.sem.clone().acquire_owned() => match p {
                Ok(p) => p,
                Err(_) => return Err(PreviewErr::Canceled),
            },
        };
        if ctx.cancel.is_canceled() {
            return Err(PreviewErr::Canceled);
        }
        let client = self.client.clone();
        let host = parsed.hostname();
        let youtube = is_youtube_host(&parsed.host);
        let oembed = self.oembed_base.clone();
        let k = key.to_vec();
        let p = parsed.clone();
        let fetch_ctx = gohttp::Ctx {
            deadline: Some(deadline),
            cancel: ctx.cancel.clone(),
        };
        // Go's worker calls Do at once. A fetch still queued for the
        // blocking pool when the flight is cancelled or its time is up
        // never runs; one that runs ends through its own context, and its
        // slot is held until it has.
        let start = Instant::now();
        let limit = (start + client.timeout()).min(deadline);
        // Taken once: by the pool's thread as it starts, or by the flight
        // that gives up first. Aborting is not enough: the handle of an
        // aborted task resolves only when a thread takes it off the queue.
        let taken = Arc::new(AtomicBool::new(false));
        let mine = taken.clone();
        let mut job = tokio::task::spawn_blocking(move || {
            if mine.swap(true, Ordering::AcqRel) {
                return Err(FetchErr::Timeout); // nobody waits for this
            }
            if youtube {
                fetch_youtube_oembed(&client, &oembed, &k, &fetch_ctx, start)
            } else {
                fetch_and_parse(&client, &k, &p, &fetch_ctx, start)
            }
        });
        let early = tokio::select! {
            r = &mut job => Some(r),
            () = ctx.done() => None,
            () = tokio::time::sleep_until(limit.into()) => None,
        };
        let fetched = match early {
            Some(r) => r,
            // Never started; a cancelled flight is told apart below.
            None if !taken.swap(true, Ordering::AcqRel) => Ok(Err(FetchErr::Timeout)),
            None => job.await,
        };
        let fetched = match fetched {
            Ok(r) => r,
            // The worker's panic is the flight's.
            Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
            Err(e) => Err(FetchErr::Upstream(err_text(&e))),
        };
        // A flight cancelled meanwhile is cancelled, whatever the fetch
        // brought back; nothing is cached.
        if ctx.cancel.is_canceled() {
            return Err(PreviewErr::Canceled);
        }
        match fetched {
            Ok(preview) => {
                self.store(&preview, &host, deadline, ctx).await;
                Ok(preview)
            }
            Err(FetchErr::Canceled) => Err(PreviewErr::Canceled),
            Err(e) => {
                let classified = classify(&e);
                if !matches!(e, FetchErr::Blocked(_)) {
                    let failed = Preview {
                        url: key.to_vec(),
                        error: true,
                        ..Default::default()
                    };
                    self.store(&failed, &host, deadline, ctx).await;
                }
                Err(classified)
            }
        }
    }
}

/// fetchYouTubeOEmbed.
fn fetch_youtube_oembed(
    client: &Client,
    base: &[u8],
    original: &[u8],
    ctx: &gohttp::Ctx,
    start: Instant,
) -> fetch::FetchResult<Preview> {
    let mut endpoint = base.to_vec();
    endpoint.extend(b"?url=");
    endpoint.extend(gourl::query_escape(original));
    endpoint.extend(b"&format=json");
    let url = fetch::request_url(&endpoint)?;
    let resp = client.get(&url, &[("Accept", b"application/json")], ctx, start)?;
    if resp.status != 200 {
        return Err(FetchErr::Upstream(format!("oembed HTTP {}", resp.status)));
    }
    let mut body = Vec::new();
    let mut limited = Limit {
        inner: resp.body,
        left: MAX_BODY,
    };
    // A read error ends the input early; the decoder reports it only when
    // the value is not complete by then.
    let read = std::io::Read::read_to_end(&mut limited, &mut body);
    let (f, decoded) = gojson::decode(
        &body,
        &[
            ("title", Kind::Str),
            ("author_name", Kind::Str),
            ("thumbnail_url", Kind::Str),
        ],
    );
    if let Err(e) = decoded {
        return Err(match read {
            Err(io) => match fetch::read_err(&io) {
                FetchErr::Upstream(m) => FetchErr::Upstream(format!("oembed decode: {m}")),
                other => other,
            },
            Ok(_) => FetchErr::Upstream(format!("oembed decode: {e:?}")),
        });
    }
    let (title, author, thumb) = (f[0].string(), f[1].string(), f[2].string());
    if title.is_empty() {
        return Err(FetchErr::Upstream("oembed: empty title".into()));
    }
    Ok(Preview {
        url: original.to_vec(),
        title: Some(title.into_bytes()),
        description: (!author.is_empty()).then(|| author.into_bytes()),
        image_url: (!thumb.is_empty()).then(|| thumb.into_bytes()),
        site_name: Some(b"YouTube".to_vec()),
        favicon_url: Some(b"https://www.youtube.com/favicon.ico".to_vec()),
        ..Default::default()
    })
}

/// fetchAndParse.
fn fetch_and_parse(
    client: &Client,
    normalized: &[u8],
    parsed: &Url,
    ctx: &gohttp::Ctx,
    start: Instant,
) -> fetch::FetchResult<Preview> {
    let url = fetch::request_url(normalized)?;
    let resp = client.get(
        &url,
        &[
            (
                "User-Agent",
                b"Mozilla/5.0 (compatible; MqviBot/1.0; +https://mqvi.net)",
            ),
            ("Accept", b"text/html,application/xhtml+xml"),
            ("Accept-Language", b"en-US,en;q=0.9"),
        ],
        ctx,
        start,
    )?;
    if resp.status != 200 {
        return Err(FetchErr::Upstream(format!("HTTP {}", resp.status)));
    }
    let ct = resp.get("Content-Type");
    let has = |needle: &[u8]| ct.windows(needle.len()).any(|w| w == needle);
    if !has(b"text/html") && !has(b"application/xhtml") {
        return Err(FetchErr::Upstream(format!(
            "not HTML: {}",
            gojson::go_lossy(&ct)
        )));
    }
    let mut og = html::parse_og(Limit {
        inner: resp.body,
        left: MAX_BODY,
    });
    preview_from_og(&mut og, normalized, parsed)
}

/// The part of fetchAndParse after the parse: relative URLs resolved
/// against the requested URL, the default favicon, the title requirement.
pub fn preview_from_og(
    og: &mut html::OgData,
    normalized: &[u8],
    parsed: &Url,
) -> fetch::FetchResult<Preview> {
    if !og.image_url.is_empty()
        && !og.image_url.starts_with(b"http")
        && let Some(r) = parsed.parse_ref(&og.image_url)
    {
        og.image_url = r.string();
    }
    if !og.favicon_url.is_empty()
        && !og.favicon_url.starts_with(b"http")
        && let Some(r) = parsed.parse_ref(&og.favicon_url)
    {
        og.favicon_url = r.string();
    }
    if og.favicon_url.is_empty() {
        let mut f = parsed.scheme.clone();
        f.extend(b"://");
        f.extend(&parsed.host);
        f.extend(b"/favicon.ico");
        og.favicon_url = f;
    }
    let some = |v: &Vec<u8>| (!v.is_empty()).then(|| v.clone());
    let preview = Preview {
        url: normalized.to_vec(),
        title: some(&og.title),
        description: some(&og.description),
        image_url: some(&og.image_url),
        site_name: some(&og.site_name),
        favicon_url: some(&og.favicon_url),
        ..Default::default()
    };
    if preview.title.is_none() {
        return Err(FetchErr::Upstream("no OG title found".into()));
    }
    Ok(preview)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// A one-shot local server for each scripted reply, in order.
    fn serve(replies: Vec<Vec<u8>>) -> u16 {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for reply in replies {
                let (mut s, _) = l.accept().unwrap();
                let mut buf = [0u8; 4096];
                let mut req: Vec<u8> = Vec::new();
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = s.read(&mut buf).unwrap();
                    if n == 0 {
                        break;
                    }
                    req.extend(&buf[..n]);
                }
                let _ = s.write_all(&reply);
            }
        });
        port
    }

    fn run(url: &str) -> fetch::FetchResult<Preview> {
        let parsed = gourl::parse(url.as_bytes()).unwrap();
        let key = parsed.string();
        fetch_and_parse(
            &Client::for_test(),
            &key,
            &parsed,
            &within(8000),
            Instant::now(),
        )
    }

    fn within(ms: u64) -> gohttp::Ctx {
        gohttp::Ctx::with_deadline(Instant::now() + Duration::from_millis(ms))
    }

    /// runPreview's recover: a panic in the worker is 500 PREVIEW_INTERNAL
    /// with the cause Go gives it; any other outcome is loadPreview's own.
    #[tokio::test]
    async fn worker_frame() {
        async fn boom() -> Outcome {
            panic!("boom")
        }
        assert_eq!(
            guarded(boom()).await,
            Err(failure(
                500,
                "PREVIEW_INTERNAL",
                "internal",
                "preview worker panic"
            ))
        );
        assert_eq!(guarded(async { Err(timed_out()) }).await, Err(timed_out()));
    }

    /// A service without the database whose client dials through `dial`.
    fn without_db(dial: Arc<gohttp::DialFn>) -> (Arc<LinkPreviews>, CacheWrites) {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://u:p@127.0.0.1:1/none")
            .unwrap();
        let mut svc = LinkPreviews::new(pool);
        svc.client = Client::with_dial(dial, Duration::from_secs(8));
        let writes: CacheWrites = Arc::default();
        svc.no_db = Some(writes.clone());
        (Arc::new(svc), writes)
    }

    /// A flight whose last waiter left keeps its place among the pending
    /// flights and its semaphore slot until its fetch has really ended, as
    /// Go's worker holds both until loadPreview returns.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelled_flight_holds_its_slot_until_the_fetch_ends() {
        // A dial that does not notice the cancellation for 600 ms.
        let dial: Arc<gohttp::DialFn> = Arc::new(|_: &[u8], _: &[u8], _: &gohttp::Ctx| {
            std::thread::sleep(Duration::from_millis(600));
            Err(gohttp::Cause::new("dial tcp: refused"))
        });
        let (svc, writes) = without_db(dial);
        let waiter = {
            let svc = svc.clone();
            tokio::spawn(async move { svc.get(b"http://example.test/slow").await })
        };
        tokio::time::sleep(Duration::from_millis(150)).await;
        waiter.abort();
        let _ = waiter.await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        let pending = || svc.pending.lock().unwrap().flights.len();
        assert_eq!(pending(), 1, "the flight left before its fetch ended");
        assert_eq!(
            svc.sem.available_permits(),
            3,
            "the slot was given back early"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while (pending() != 0 || svc.sem.available_permits() != 4) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!((pending(), svc.sem.available_permits()), (0, 4));
        // Cancelled: nothing was cached.
        assert!(writes.lock().unwrap().is_empty());
    }

    /// The client's timeout counts from the flight's own call: a fetch the
    /// blocking pool has no thread for times out as Go's would, is cached
    /// as a failure and never dials.
    #[test]
    fn a_full_blocking_pool_does_not_stretch_the_timeout() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let dials = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let seen = dials.clone();
            let dial: Arc<gohttp::DialFn> = Arc::new(move |_: &[u8], _: &[u8], _: &gohttp::Ctx| {
                seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Err(gohttp::Cause::new("dial tcp: refused"))
            });
            let (mut svc, writes) = without_db(dial.clone());
            Arc::get_mut(&mut svc).unwrap().client =
                Client::with_dial(dial, Duration::from_millis(300));
            // The one blocking thread is taken for two seconds.
            let busy = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_secs(2)));
            let start = Instant::now();
            let out = svc.get(b"http://example.test/queued").await;
            let took = start.elapsed();
            assert_eq!(out, Err(timed_out()), "after {took:?}");
            assert!(
                took >= Duration::from_millis(300) && took < Duration::from_millis(1500),
                "{took:?}"
            );
            assert_eq!(writes.lock().unwrap().len(), 1, "the failure is cached");
            assert_eq!(svc.sem.available_permits(), 4);
            // The pool runs in order: the abandoned fetch has had its turn.
            busy.await.unwrap();
            tokio::task::spawn_blocking(|| ()).await.unwrap();
            assert_eq!(dials.load(std::sync::atomic::Ordering::SeqCst), 0);
            // With the pool free the same service dials.
            let out = svc.get(b"http://example.test/free").await;
            assert!(
                matches!(out, Err(PreviewErr::Failure { status: 502, .. })),
                "{out:?}"
            );
            assert_eq!(dials.load(std::sync::atomic::Ordering::SeqCst), 1);
        });
    }

    /// The worker's records carry the first requester's request id
    /// (pkg.WithRequestID on the flight's context).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn worker_logs_with_the_first_requests_id() {
        let dial: Arc<gohttp::DialFn> = Arc::new(|_: &[u8], _: &[u8], _: &gohttp::Ctx| {
            Err(gohttp::Cause::new("dial tcp: refused"))
        });
        let (svc, writes) = without_db(dial);
        let req = crate::logx::Request::new("rid-77".into(), "GET", "/api/link-preview");
        let out = crate::logx::scope(req, svc.get(b"http://example.test/x")).await;
        assert!(
            matches!(out, Err(PreviewErr::Failure { status: 502, .. })),
            "{out:?}"
        );
        // The failed fetch is cached under the flight's context.
        assert_eq!(*writes.lock().unwrap(), vec![Some("rid-77".to_string())]);
    }

    /// Stop: the running flight is cancelled and joined, its waiter and
    /// every later caller get context.Canceled (503 PREVIEW_STOPPING).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stop_cancels_flights_and_refuses_new_ones() {
        // A database that accepts and never answers: the flight's cache
        // read hangs until its one-second bound.
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let mut held = Vec::new();
            while let Ok((s, _)) = l.accept() {
                held.push(s);
            }
        });
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy(&format!("postgres://u:p@127.0.0.1:{port}/none"))
            .unwrap();
        let svc = Arc::new(LinkPreviews::new(pool));
        let waiting = {
            let svc = svc.clone();
            tokio::spawn(async move { svc.get(b"http://example.test/page").await })
        };
        tokio::time::sleep(Duration::from_millis(150)).await;
        let started = Instant::now();
        svc.stop().await;
        assert!(
            started.elapsed() < Duration::from_millis(700),
            "stop joined late"
        );
        assert_eq!(waiting.await.unwrap(), Err(PreviewErr::Canceled));
        assert_eq!(
            svc.get(b"http://example.test/other").await,
            Err(PreviewErr::Canceled)
        );
        // An invalid URL is still refused first, as GetPreview does.
        assert!(matches!(
            svc.get(b"ftp://example.test/").await,
            Err(PreviewErr::Failure { status: 400, .. })
        ));
    }

    const PAGE: &[u8] = b"<html><head><title> Plain &amp; title </title><meta property=\"og:description\" content=\"D &lt;x&gt;\"><meta name=twitter:image content=/img/a.png><link rel=\"Shortcut Icon\" href=\"fav.ico\"></head><body><meta property=og:title content=late></body></html>";

    #[test]
    fn fetches_content_length_chunked_and_redirects() {
        let mut ok =
            b"HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: "
                .to_vec();
        ok.extend(PAGE.len().to_string().as_bytes());
        ok.extend(b"\r\n\r\n");
        ok.extend(PAGE);
        let port = serve(vec![ok.clone()]);
        let p = run(&format!("http://127.0.0.1:{port}/a/b")).unwrap();
        assert_eq!(p.title.as_deref(), Some(&b"Plain & title"[..]));
        assert_eq!(p.description.as_deref(), Some(&b"D <x>"[..]));
        assert_eq!(
            p.image_url.as_deref(),
            Some(format!("http://127.0.0.1:{port}/img/a.png").as_bytes())
        );
        assert_eq!(
            p.favicon_url.as_deref(),
            Some(format!("http://127.0.0.1:{port}/a/fav.ico").as_bytes())
        );

        let mut chunked =
            b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nTransfer-Encoding: chunked\r\n\r\n"
                .to_vec();
        for part in PAGE.chunks(7) {
            chunked.extend(format!("{:x}\r\n", part.len()).as_bytes());
            chunked.extend(part);
            chunked.extend(b"\r\n");
        }
        chunked.extend(b"0\r\n\r\n");
        let port = serve(vec![chunked]);
        let p = run(&format!("http://127.0.0.1:{port}/")).unwrap();
        assert_eq!(p.title.as_deref(), Some(&b"Plain & title"[..]));

        // CheckRedirect refuses once three requests were sent: two
        // redirects are followed, a third is refused.
        let hop = |port: u16| {
            format!("HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/next\r\nContent-Length: 0\r\n\r\n").into_bytes()
        };
        let final_port = serve(vec![ok.clone()]);
        let r2 = serve(vec![hop(final_port)]);
        let r1 = serve(vec![hop(r2)]);
        assert!(run(&format!("http://127.0.0.1:{r1}/")).is_ok());
        let final_port = serve(vec![ok]);
        let r3 = serve(vec![hop(final_port)]);
        let r2 = serve(vec![hop(r3)]);
        let r1 = serve(vec![hop(r2)]);
        assert!(matches!(
            run(&format!("http://127.0.0.1:{r1}/")),
            Err(FetchErr::Upstream(_))
        ));
    }

    #[test]
    fn refusals_and_upstream_errors() {
        let port = serve(vec![
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec(),
        ]);
        assert!(matches!(
            run(&format!("http://127.0.0.1:{port}/")),
            Err(FetchErr::Upstream(_))
        ));
        let port = serve(vec![
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}"
                .to_vec(),
        ]);
        assert!(matches!(
            run(&format!("http://127.0.0.1:{port}/")),
            Err(FetchErr::Upstream(_))
        ));
        let port = serve(vec![
            b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n<head><title></title></head>"
                .to_vec(),
        ]);
        assert!(matches!(
            run(&format!("http://127.0.0.1:{port}/")),
            Err(FetchErr::Upstream(_))
        ));
        // The production policy: a non-web port, then a loopback target.
        let strict = Client::new();
        let blocked = |url: &str| match strict.get(
            &gourl::parse(url.as_bytes()).unwrap(),
            &[],
            &within(8000),
            Instant::now(),
        ) {
            Err(FetchErr::Blocked(m)) => m,
            Err(other) => panic!("{url}: {other:?}"),
            Ok(_) => panic!("{url}: fetched"),
        };
        assert_eq!(
            blocked("http://127.0.0.1:8080/"),
            "preview target blocked: port 8080 not allowed"
        );
        for url in [
            "http://localhost/",
            "https://[::ffff:10.0.0.1]/",
            "http://169.254.169.254/latest/meta-data/",
            "http://0.0.0.0/",
            "https://[fe80::1]/",
        ] {
            assert_eq!(blocked(url), "preview target blocked: private target");
        }
    }

    fn oembed(reply: &str) -> fetch::FetchResult<Preview> {
        let port = serve(vec![reply.as_bytes().to_vec()]);
        let base = format!("http://127.0.0.1:{port}/oembed");
        fetch_youtube_oembed(
            &Client::for_test(),
            base.as_bytes(),
            b"https://youtu.be/x?a=1&b=2",
            &within(8000),
            Instant::now(),
        )
    }

    #[test]
    fn youtube_oembed() {
        let body = r#"{"title":"T <1>","author_name":"A","thumbnail_url":"https://i/x.jpg","title":"last <wins>"}"#;
        let p = oembed(&format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ))
        .unwrap();
        assert_eq!(p.url, b"https://youtu.be/x?a=1&b=2");
        // encoding/json keeps the last of a repeated key.
        assert_eq!(p.title.as_deref(), Some(&b"last <wins>"[..]));
        assert_eq!(p.description.as_deref(), Some(&b"A"[..]));
        assert_eq!(p.image_url.as_deref(), Some(&b"https://i/x.jpg"[..]));
        assert_eq!(p.site_name.as_deref(), Some(&b"YouTube"[..]));
        let empty = r#"{"title":"","author_name":"A"}"#;
        assert!(matches!(
            oembed(&format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{empty}",
                empty.len()
            )),
            Err(FetchErr::Upstream(_))
        ));
        assert!(matches!(
            oembed("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n"),
            Err(FetchErr::Upstream(_))
        ));
        assert!(matches!(
            oembed("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nnope!"),
            Err(FetchErr::Upstream(_))
        ));
    }

    #[test]
    fn times_out() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (_s, _) = l.accept().unwrap();
            std::thread::sleep(Duration::from_secs(3));
        });
        let parsed = gourl::parse(format!("http://127.0.0.1:{port}/").as_bytes()).unwrap();
        let r = fetch_and_parse(
            &Client::for_test(),
            &parsed.string(),
            &parsed,
            &within(500),
            Instant::now(),
        );
        assert_eq!(r, Err(FetchErr::Timeout));
    }

    fn unhex(s: &str) -> Vec<u8> {
        let s = s.strip_suffix('.').unwrap();
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    /// tests/preview_go_vectors.txt, from tools/preview-vectors.go.
    #[test]
    fn matches_go_vectors() {
        let mut n = 0;
        for line in include_str!("../../tests/preview_go_vectors.txt").lines() {
            let f: Vec<&str> = line.split(' ').collect();
            match f[0] {
                "og" => {
                    let input = unhex(f[1]);
                    let og = html::parse_og(&input[..]);
                    let got = [
                        &og.title,
                        &og.description,
                        &og.image_url,
                        &og.site_name,
                        &og.favicon_url,
                    ];
                    for (i, g) in got.iter().enumerate() {
                        assert_eq!(
                            **g,
                            unhex(f[2 + i]),
                            "og field {i} of {}",
                            String::from_utf8_lossy(&input)
                        );
                    }
                }
                "key" => {
                    let raw = unhex(f[1]);
                    let got = normalize(&raw).map(|(_, k)| k);
                    let want = (f[2] != "!").then(|| unhex(f[2]));
                    assert_eq!(got, want, "key of {}", String::from_utf8_lossy(&raw));
                }
                "ref" => {
                    let base = gourl::parse(&unhex(f[1])).unwrap();
                    let r = unhex(f[2]);
                    let got = base.parse_ref(&r).map(|u| u.string());
                    let want = (f[3] != "!").then(|| unhex(f[3]));
                    assert_eq!(got, want, "ref {}", String::from_utf8_lossy(&r));
                }
                "ip" => {
                    let ip: std::net::IpAddr = f[1].parse().unwrap();
                    assert_eq!(fetch::is_private_ip(ip), f[2] == "1", "ip {}", f[1]);
                }
                _ => panic!("bad line"),
            }
            n += 1;
        }
        assert_eq!(n, 101);
    }

    #[test]
    fn json_bytes_matches_go() {
        assert_eq!(
            json_bytes(b"a<b>&\"\\\n\xff\xc3"),
            "\"a\\u003cb\\u003e\\u0026\\\"\\\\\\n\\ufffd\\ufffd\""
        );
        assert_eq!(json_bytes("\u{2028}é".as_bytes()), "\"\\u2028é\"");
    }
}
