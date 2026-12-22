//! services/link_preview_service.go: GetPreview with its flight dedupe (128
//! pending URLs, one fetch per normalized URL, 10-second flight deadline,
//! cancelled when its last waiter leaves), the four-fetch semaphore, the
//! link_previews cache (24 h, one minute for a failure) and the YouTube
//! oEmbed path, plus repository/link_preview_repository.go.

use super::fetch::{self, Client, FetchErr, Limit};
use super::gourl::{self, Url};
use super::html;
use crate::epoch_micros;
use crate::gojson::{self, Kind};
use crate::gotime::rfc3339_nano;
use sqlx::{PgPool, Row};
use std::collections::HashMap;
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

/// A previewFailure (status, code, kind) or a cancellation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewErr {
    Failure {
        status: u16,
        code: &'static str,
        kind: &'static str,
    },
    /// context.Canceled: the flight was cancelled.
    Canceled,
}

fn failure(status: u16, code: &'static str, kind: &'static str) -> PreviewErr {
    PreviewErr::Failure { status, code, kind }
}

/// classifyPreviewFetch.
fn classify(e: &FetchErr) -> PreviewErr {
    match e {
        FetchErr::Blocked(_) => failure(403, "PREVIEW_BLOCKED", "validation"),
        FetchErr::Timeout => failure(504, "PREVIEW_TIMEOUT", "timeout"),
        FetchErr::Upstream(_) => failure(502, "PREVIEW_UPSTREAM", "upstream"),
    }
}

type Outcome = Result<Preview, PreviewErr>;

struct Flight {
    rx: watch::Receiver<Option<Outcome>>,
    waiters: usize,
    task: Option<tokio::task::AbortHandle>,
}

pub struct LinkPreviews {
    pool: PgPool,
    client: Client,
    oembed_base: Vec<u8>,
    pending: Mutex<HashMap<Vec<u8>, Arc<Mutex<Flight>>>>,
    sem: Arc<Semaphore>,
}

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

/// Waiter bookkeeping: the last waiter to leave cancels the flight.
struct Waiter<'a> {
    svc: &'a LinkPreviews,
    key: Vec<u8>,
    flight: Arc<Mutex<Flight>>,
}

impl Drop for Waiter<'_> {
    fn drop(&mut self) {
        let mut pending = self.svc.pending.lock().unwrap_or_else(|e| e.into_inner());
        let mut f = self.flight.lock().unwrap_or_else(|e| e.into_inner());
        f.waiters -= 1;
        if f.waiters == 0
            && let Some(task) = f.task.take()
        {
            task.abort();
            // The aborted worker cannot remove itself.
            if pending
                .get(&self.key)
                .is_some_and(|cur| Arc::ptr_eq(cur, &self.flight))
            {
                pending.remove(&self.key);
            }
        }
    }
}

impl LinkPreviews {
    /// Stop: admission closes under the lock that registers flights, and
    /// every flight in the air is cancelled; its waiters get
    /// context.Canceled (503 PREVIEW_STOPPING). The closed fetch semaphore
    /// is the cancelled lifecycle (`s.lifecycle.Err() != nil`).
    pub fn stop(&self) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        self.sem.close();
        for (_, flight) in pending.drain() {
            if let Some(task) = flight.lock().unwrap_or_else(|e| e.into_inner()).task.take() {
                task.abort();
            }
        }
    }

    pub fn new(pool: PgPool) -> Self {
        LinkPreviews {
            pool,
            client: Client {
                allow_private: false,
            },
            oembed_base: DEFAULT_OEMBED_BASE.to_vec(),
            pending: Mutex::new(HashMap::new()),
            sem: Arc::new(Semaphore::new(4)),
        }
    }

    /// GetPreview.
    pub async fn get(self: &Arc<Self>, raw: &[u8]) -> Outcome {
        let Some((parsed, key)) = normalize(raw) else {
            return Err(failure(400, "PREVIEW_INVALID_URL", "validation"));
        };
        let (flight, mut rx) = {
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            if self.sem.is_closed() {
                return Err(PreviewErr::Canceled);
            }
            let flight = match pending.get(&key) {
                Some(f) => f.clone(),
                None => {
                    if pending.len() >= MAX_PENDING {
                        return Err(failure(503, "PREVIEW_BUSY", "capacity"));
                    }
                    let (tx, rx) = watch::channel(None);
                    let flight = Arc::new(Mutex::new(Flight {
                        rx,
                        waiters: 0,
                        task: None,
                    }));
                    pending.insert(key.clone(), flight.clone());
                    let svc = self.clone();
                    let k = key.clone();
                    let f = flight.clone();
                    let p = parsed.clone();
                    let task = tokio::spawn(async move {
                        let deadline = Instant::now() + Duration::from_secs(10);
                        let out =
                            tokio::time::timeout_at(deadline.into(), svc.load(&k, &p, deadline))
                                .await
                                .unwrap_or(Err(failure(504, "PREVIEW_TIMEOUT", "timeout")));
                        let mut pending = svc.pending.lock().unwrap_or_else(|e| e.into_inner());
                        if pending.get(&k).is_some_and(|cur| Arc::ptr_eq(cur, &f)) {
                            pending.remove(&k);
                        }
                        let _ = tx.send(Some(out));
                    });
                    flight.lock().unwrap_or_else(|e| e.into_inner()).task =
                        Some(task.abort_handle());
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
        let _waiter = Waiter {
            svc: self,
            key,
            flight,
        };
        match rx.wait_for(Option::is_some).await {
            Ok(v) => v.clone().unwrap_or(Err(PreviewErr::Canceled)),
            Err(_) => Err(PreviewErr::Canceled),
        }
    }

    /// GetByURL: Ok(None) when absent.
    async fn cached(&self, url: &[u8]) -> Result<Option<(Preview, i64)>, String> {
        // PostgreSQL refuses a parameter that is not UTF-8, as it does Go's.
        let url = std::str::from_utf8(url).map_err(|e| e.to_string())?;
        let row = sqlx::query(concat!(
            "SELECT url, title, description, image_url, site_name, favicon_url, ",
            epoch_micros!("fetched_at"),
            ", error FROM link_previews WHERE url = $1"
        ))
        .bind(url)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        let Some(row) = row else {
            return Ok(None);
        };
        let get = |i: usize| -> Result<Option<Vec<u8>>, String> {
            Ok(row
                .try_get::<Option<String>, _>(i)
                .map_err(|e| e.to_string())?
                .map(String::into_bytes))
        };
        let fetched: i64 = row.try_get(6).map_err(|e| e.to_string())?;
        let flag: i64 = row.try_get(7).map_err(|e| e.to_string())?;
        let url: String = row.try_get(0).map_err(|e| e.to_string())?;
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

    /// Upsert; a failure is logged, as Go only logs it.
    async fn store(&self, p: &Preview, host: &[u8], deadline: Instant) {
        if Instant::now() >= deadline {
            // Go's write runs under the flight's expired context and fails.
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
        let res = tokio::time::timeout(Duration::from_secs(1), write).await;
        let err = match res {
            Ok(Ok(_)) => return,
            Ok(Err(e)) => e.to_string(),
            Err(_) => "context deadline exceeded".to_string(),
        };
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
    async fn load(&self, key: &[u8], parsed: &Url, deadline: Instant) -> Outcome {
        let lookup = tokio::time::timeout(Duration::from_secs(1), self.cached(key)).await;
        let cached = match lookup {
            Ok(Ok(c)) => c,
            Ok(Err(e)) => {
                eprintln!("ERROR service.link_preview cache read: {e}");
                return Err(failure(500, "PREVIEW_CACHE_READ", "database"));
            }
            Err(_) => return Err(failure(500, "PREVIEW_CACHE_READ", "database")),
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
                    return Err(failure(502, "PREVIEW_CACHED_FAILURE", "cached"));
                }
                return Ok(p);
            }
        }
        let Ok(_permit) = self.sem.clone().acquire_owned().await else {
            return Err(PreviewErr::Canceled);
        };
        let client = self.client;
        let host = parsed.hostname();
        let youtube = is_youtube_host(&parsed.host);
        let oembed = self.oembed_base.clone();
        let k = key.to_vec();
        let p = parsed.clone();
        let client_deadline = deadline.min(Instant::now() + Duration::from_secs(8));
        let fetched = tokio::task::spawn_blocking(move || {
            if youtube {
                fetch_youtube_oembed(client, &oembed, &k, client_deadline)
            } else {
                fetch_and_parse(client, &k, &p, client_deadline)
            }
        })
        .await
        .unwrap_or_else(|e| Err(FetchErr::Upstream(e.to_string())));
        match fetched {
            Ok(preview) => {
                self.store(&preview, &host, deadline).await;
                Ok(preview)
            }
            Err(e) => {
                let timed_out = Instant::now() >= deadline;
                let classified = if timed_out {
                    failure(504, "PREVIEW_TIMEOUT", "timeout")
                } else {
                    classify(&e)
                };
                if !matches!(e, FetchErr::Blocked(_)) {
                    let failed = Preview {
                        url: key.to_vec(),
                        error: true,
                        ..Default::default()
                    };
                    self.store(&failed, &host, deadline).await;
                }
                Err(classified)
            }
        }
    }
}

/// fetchYouTubeOEmbed.
fn fetch_youtube_oembed(
    client: Client,
    base: &[u8],
    original: &[u8],
    deadline: Instant,
) -> fetch::FetchResult<Preview> {
    let mut endpoint = base.to_vec();
    endpoint.extend(b"?url=");
    endpoint.extend(gourl::query_escape(original));
    endpoint.extend(b"&format=json");
    let url = fetch::request_url(&endpoint)?;
    let resp = client.get(&url, &[("Accept", b"application/json")], deadline)?;
    if resp.status != 200 {
        return Err(FetchErr::Upstream(format!("oembed HTTP {}", resp.status)));
    }
    let mut body = Vec::new();
    let mut limited = Limit {
        inner: resp.body,
        left: MAX_BODY,
    };
    // A read error ends the value early, as the decoder's read would.
    let _ = std::io::Read::read_to_end(&mut limited, &mut body);
    let (f, decoded) = gojson::decode(
        &body,
        &[
            ("title", Kind::Str),
            ("author_name", Kind::Str),
            ("thumbnail_url", Kind::Str),
        ],
    );
    if decoded.is_err() {
        return Err(FetchErr::Upstream("oembed decode".into()));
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
    client: Client,
    normalized: &[u8],
    parsed: &Url,
    deadline: Instant,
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
        deadline,
    )?;
    if resp.status != 200 {
        return Err(FetchErr::Upstream(format!("HTTP {}", resp.status)));
    }
    let ct = resp.header("Content-Type");
    let has = |needle: &[u8]| ct.windows(needle.len()).any(|w| w == needle);
    if !has(b"text/html") && !has(b"application/xhtml") {
        return Err(FetchErr::Upstream("not HTML".into()));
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

    /// linkPreviewService.Stop: the flight in the air ends with
    /// context.Canceled for its waiter, and nothing is admitted afterwards.
    #[tokio::test]
    async fn stop_cancels_flights_and_closes_admission() {
        // The cache lookup of a flight hangs on this pool (nothing listens
        // behind the accepted socket), within its one second.
        let held = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = held.local_addr().unwrap().port();
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy(&format!("postgres://u:p@127.0.0.1:{port}/d"))
            .unwrap();
        let previews = Arc::new(LinkPreviews::new(pool));
        let waiter = {
            let previews = previews.clone();
            tokio::spawn(async move { previews.get(b"https://example.com/a").await })
        };
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(previews.pending.lock().unwrap().len(), 1);
        let started = Instant::now();
        previews.stop();
        assert!(matches!(waiter.await.unwrap(), Err(PreviewErr::Canceled)));
        assert!(started.elapsed() < Duration::from_millis(500));
        assert!(previews.pending.lock().unwrap().is_empty());
        // After the stop: context.Canceled at once, for a valid URL only.
        assert!(matches!(
            previews.get(b"https://example.com/b").await,
            Err(PreviewErr::Canceled)
        ));
        assert!(matches!(
            previews.get(b"not a url").await,
            Err(PreviewErr::Failure { status: 400, .. })
        ));
        assert!(previews.pending.lock().unwrap().is_empty());
        drop(held);
    }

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
            Client {
                allow_private: true,
            },
            &key,
            &parsed,
            Instant::now() + Duration::from_secs(8),
        )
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
        let strict = Client {
            allow_private: false,
        };
        let deadline = Instant::now() + Duration::from_secs(8);
        let u = gourl::parse(b"http://127.0.0.1:8080/").unwrap();
        assert!(matches!(
            strict.get(&u, &[], deadline),
            Err(FetchErr::Blocked(_))
        ));
        let u = gourl::parse(b"http://localhost/").unwrap();
        assert!(matches!(
            strict.get(&u, &[], deadline),
            Err(FetchErr::Blocked(_))
        ));
        let u = gourl::parse(b"https://[::ffff:10.0.0.1]/").unwrap();
        assert!(matches!(
            strict.get(&u, &[], deadline),
            Err(FetchErr::Blocked(_))
        ));
    }

    fn oembed(reply: &str) -> fetch::FetchResult<Preview> {
        let port = serve(vec![reply.as_bytes().to_vec()]);
        let base = format!("http://127.0.0.1:{port}/oembed");
        fetch_youtube_oembed(
            Client {
                allow_private: true,
            },
            base.as_bytes(),
            b"https://youtu.be/x?a=1&b=2",
            Instant::now() + Duration::from_secs(8),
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
            Client {
                allow_private: true,
            },
            &parsed.string(),
            &parsed,
            Instant::now() + Duration::from_millis(500),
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
