//! Joining a friend's Counter-Strike 2 lobby. Port of
//! electron/cs2-join-controller.ts and cs2-join-ipc.ts.
//!
//! The page passes a one-time ticket; the shell redeems it at the server the
//! page is signed in to and opens the Steam address made from the answer. The
//! page never learns or chooses that address. Tickets, tokens and lobby ids
//! are neither stored nor logged.
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use cookie::time::OffsetDateTime;
use cookie::time::format_description::well_known::Rfc3339;
use reqwest::header::{CONTENT_TYPE, HeaderMap};
use reqwest::{Client, Response, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::cs2_recipe::{record, steam_uri};
use crate::upstream::{is_loopback, sanitize_origin};

/// For all of it: connection, answer and the start of Steam.
const LIMIT: Duration = Duration::from_secs(8);
/// The server's tickets live 30 seconds; the rest is for clocks that differ.
const TICKET_LIFE: Duration = Duration::from_secs(35);
const ATTEMPTS: usize = 10;
const ATTEMPT_WINDOW: Duration = Duration::from_secs(10);
const MAX_USED: usize = 256;
const MAX_ANSWER: usize = 65_536;
const MAX_ORIGIN: usize = 2048;
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// Handed to Steam, which says nothing about whether it joined.
    Forwarded,
    Denied,
    Expired,
    Busy,
    Error,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Ack {
    pub accepted: bool,
    pub scope_nonce: Option<String>,
}

/// Who is signed in, and where.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Context {
    origin: String,
    owner_id: String,
    generation: u64,
    nonce: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Request {
    scope_nonce: String,
    ticket_id: String,
    ticket: String,
    target_user_id: String,
    offer_revision: u64,
    access_token: String,
    request_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    success: bool,
    data: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Redeemed {
    ticket_id: String,
    viewer_user_id: String,
    target_user_id: String,
    offer_revision: Value,
    expires_at: Value,
    recipe: Value,
}

/// Versions 1 to 5 in the usual form.
fn is_uuid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(at, byte)| match at {
            8 | 13 | 18 | 23 => byte == b'-',
            14 => (b'1'..=b'5').contains(&byte),
            19 => matches!(byte.to_ascii_lowercase(), b'8' | b'9' | b'a' | b'b'),
            _ => byte.is_ascii_hexdigit(),
        })
}

fn is_word(text: &str) -> bool {
    text.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn is_user_id(text: &str) -> bool {
    (1..=128).contains(&text.len()) && is_word(text)
}

impl Context {
    fn parse(value: &Value, allow_loopback: bool) -> Option<Self> {
        let context: Self = record(value)?;
        let valid = context.origin.len() <= MAX_ORIGIN
            && sanitize_origin(&context.origin, allow_loopback).as_ref() == Some(&context.origin)
            && is_user_id(&context.owner_id)
            && context.generation <= MAX_SAFE_INTEGER
            && is_uuid(&context.nonce);
        valid.then_some(context)
    }
}

impl Request {
    fn parse(value: &Value) -> Option<Self> {
        let request: Self = record(value)?;
        let token = &request.access_token;
        let valid = is_uuid(&request.ticket_id)
            && is_uuid(&request.request_id)
            && request.ticket.len() == 43
            && is_word(&request.ticket)
            && is_user_id(&request.target_user_id)
            && (1..=MAX_SAFE_INTEGER).contains(&request.offer_revision)
            && (1..=8192).contains(&token.len())
            && token.bytes().all(|b| b.is_ascii_graphic());
        valid.then_some(request)
    }
}

/// At most so many tries in a row, and every ticket once. It outlives the
/// sign-in, so that signing in again does not give new tries.
#[derive(Default)]
struct Limiter {
    attempts: Vec<Instant>,
    used: HashMap<String, Instant>,
}

impl Limiter {
    fn take(&mut self, now: Instant, ids: [&str; 2]) -> bool {
        self.used.retain(|_, until| *until > now);
        self.attempts.retain(|at| *at + ATTEMPT_WINDOW > now);
        if self.attempts.len() >= ATTEMPTS
            || self.used.len() >= MAX_USED
            || ids.iter().any(|id| self.used.contains_key(*id))
        {
            return false;
        }
        self.attempts.push(now);
        for id in ids {
            self.used.insert(id.into(), now + TICKET_LIFE);
        }
        true
    }
}

#[derive(Default)]
struct State {
    context: Option<(Context, String)>,
    /// Ends the join under way. Cancelled only while the state is held.
    pending: Option<CancellationToken>,
    limiter: Limiter,
}

impl State {
    fn retire(&mut self) {
        self.context = None;
        if let Some(pending) = self.pending.take() {
            pending.cancel();
        }
    }
}

pub type Opened = Pin<Box<dyn Future<Output = Result<(), String>> + Send>>;
/// Hands an address to Windows.
pub type Open = Box<dyn Fn(String) -> Opened + Send + Sync>;

pub struct Cs2Join {
    state: Mutex<State>,
    client: Client,
    open: Open,
    allow_loopback: bool,
    /// Test runs: nothing may leave this computer.
    only_loopback: bool,
    limit: Duration,
}

impl Cs2Join {
    /// `client` must not follow redirects or keep cookies.
    pub fn new(client: Client, allow_loopback: bool, only_loopback: bool, open: Open) -> Self {
        Self {
            state: Mutex::default(),
            client,
            open,
            allow_loopback,
            only_loopback,
            limit: LIMIT,
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The page signed out, or is gone. Ends a join that is under way.
    pub fn retire(&self) {
        self.state().retire();
    }

    /// Null means signed out. The same context keeps its scope; any other one
    /// ends what was under way.
    pub fn sync(&self, value: &Value) -> Ack {
        let mut state = self.state();
        let context = Context::parse(value, self.allow_loopback);
        if let (Some(new), Some((old, scope))) = (&context, &state.context)
            && new == old
        {
            return Ack {
                accepted: true,
                scope_nonce: Some(scope.clone()),
            };
        }
        state.retire();
        let scope_nonce = context.map(|context| {
            let scope = uuid::Uuid::new_v4().to_string();
            state.context = Some((context, scope.clone()));
            scope
        });
        Ack {
            accepted: value.is_null() || scope_nonce.is_some(),
            scope_nonce,
        }
    }

    pub async fn launch(&self, value: &Value) -> Status {
        let (context, request, retired) = {
            let mut state = self.state();
            let Some((context, scope)) = state.context.clone() else {
                return Status::Denied;
            };
            let Some(request) = Request::parse(value).filter(|r| r.scope_nonce == scope) else {
                return Status::Denied;
            };
            if state.pending.is_some() {
                return Status::Busy;
            }
            // Used up before anything can fail: another try needs a new one.
            let ids = [request.ticket_id.as_str(), request.request_id.as_str()];
            if !state.limiter.take(Instant::now(), ids) {
                return Status::Denied;
            }
            let retired = CancellationToken::new();
            state.pending = Some(retired.clone());
            (context, request, retired)
        };
        let join = tokio::time::timeout(self.limit, self.join(&context, &request, &retired));
        // Cancelled first: at every step, an old sign-in wins over its answer.
        let status = tokio::select! {
            biased;
            () = retired.cancelled() => Status::Denied,
            status = join => status.unwrap_or(Ok(Status::Error)).unwrap_or_else(|status| status),
        };
        let mut state = self.state();
        if retired.is_cancelled() {
            return Status::Denied;
        }
        state.pending = None;
        status
    }

    /// Dropped, and with it the connection, when the join ends early.
    async fn join(
        &self,
        context: &Context,
        request: &Request,
        retired: &CancellationToken,
    ) -> Result<Status, Status> {
        let url = format!("{}/api/game-join/tickets/consume", context.origin);
        let url = Url::parse(&url).map_err(|_| Status::Error)?;
        if self.only_loopback && !is_loopback(&url) {
            return Err(Status::Error);
        }
        let body = json!({ "ticket": request.ticket, "expected_user_id": context.owner_id });
        let answer = self
            .client
            .post(url)
            .bearer_auth(&request.access_token)
            .header(CONTENT_TYPE, "application/json")
            .body(body.to_string())
            .send()
            .await
            .map_err(|_| Status::Error)?;
        let uri = redeemed(&read(answer).await?, context, request)?;
        // The last moment at which it can be stopped.
        if retired.is_cancelled() {
            return Err(Status::Denied);
        }
        (self.open)(uri).await.map_err(|_| Status::Error)?;
        Ok(Status::Forwarded)
    }
}

fn is_json(headers: &HeaderMap) -> bool {
    let kind = headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok());
    kind.and_then(|kind| kind.split(';').next())
        .is_some_and(|kind| kind.trim_end().eq_ignore_ascii_case("application/json"))
}

async fn read(mut answer: Response) -> Result<Value, Status> {
    match answer.status() {
        StatusCode::GONE => return Err(Status::Expired),
        StatusCode::UNAUTHORIZED
        | StatusCode::FORBIDDEN
        | StatusCode::NOT_FOUND
        | StatusCode::CONFLICT => return Err(Status::Denied),
        status if !status.is_success() => return Err(Status::Error),
        _ => {}
    }
    let declared = answer.content_length();
    if !is_json(answer.headers()) || declared.is_some_and(|n| n > MAX_ANSWER as u64) {
        return Err(Status::Error);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = answer.chunk().await.map_err(|_| Status::Error)? {
        if bytes.len() + chunk.len() > MAX_ANSWER {
            return Err(Status::Error);
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| Status::Error)
}

/// The Steam address, if the answer is about this very request.
fn redeemed(answer: &Value, context: &Context, request: &Request) -> Result<String, Status> {
    let envelope: Envelope = record(answer).ok_or(Status::Error)?;
    let data: Redeemed = record(&envelope.data).ok_or(Status::Error)?;
    if !envelope.success {
        return Err(Status::Error);
    }
    let expires_at = data.expires_at.as_str().filter(|text| is_utc(text));
    let same = data.ticket_id == request.ticket_id
        && data.viewer_user_id == context.owner_id
        && data.target_user_id == request.target_user_id
        && data.offer_revision == request.offer_revision;
    let (true, Some(expires_at)) = (same, expires_at) else {
        return Err(Status::Denied);
    };
    let now = OffsetDateTime::now_utc();
    match OffsetDateTime::parse(expires_at, &Rfc3339) {
        Ok(at) if at > now + TICKET_LIFE => Err(Status::Denied),
        Ok(at) if at > now => steam_uri(&data.recipe).ok_or(Status::Denied),
        _ => Err(Status::Expired),
    }
}

/// `2026-10-25T12:00:00Z`, with up to nine digits of a second.
fn is_utc(text: &str) -> bool {
    let Some((time, fraction)) = text
        .strip_suffix('Z')
        .and_then(|text| text.split_at_checked(19))
    else {
        return false;
    };
    let shaped = time.bytes().enumerate().all(|(at, byte)| match at {
        4 | 7 => byte == b'-',
        10 => byte == b'T',
        13 | 16 => byte == b':',
        _ => byte.is_ascii_digit(),
    });
    let digits = fraction.strip_prefix('.').is_some_and(|digits| {
        (1..=9).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
    });
    shaped && (fraction.is_empty() || digits)
}

#[cfg(test)]
mod tests;
