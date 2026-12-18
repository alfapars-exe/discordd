//! services/ws_ticket_service.go: one-time WebSocket connect tickets.
//!
//! A ticket is 32 random bytes in lower-case hex, bound to the user, the
//! token_version they carried when it was minted and their auth session. It
//! lives 30 seconds (cache.TTLCache: expired entries are invisible to Get and
//! swept every minute) and is deleted on its first use.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const TTL: Duration = Duration::from_secs(30);
const TICKET_BYTES: usize = 32;

/// What a ticket was issued for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ticket {
    pub user_id: String,
    pub token_version: i64,
    pub session_id: String,
}

struct Entry {
    ticket: Ticket,
    expires_at: Instant,
}

#[derive(Default)]
pub struct WsTickets {
    entries: Mutex<HashMap<String, Entry>>,
}

impl WsTickets {
    /// IssueForSession. None only if the OS random source fails, which Go
    /// reports as a 500.
    pub fn issue(&self, user_id: &str, token_version: i64, session_id: &str) -> Option<String> {
        let mut raw = [0u8; TICKET_BYTES];
        getrandom::fill(&mut raw).ok()?;
        let ticket = raw.iter().map(|b| format!("{b:02x}")).collect::<String>();
        self.insert(
            ticket.clone(),
            Ticket {
                user_id: user_id.to_owned(),
                token_version,
                session_id: session_id.to_owned(),
            },
            Instant::now() + TTL,
        );
        Some(ticket)
    }

    fn insert(&self, key: String, ticket: Ticket, expires_at: Instant) {
        self.lock().insert(key, Entry { ticket, expires_at });
    }

    /// ConsumeSession: the ticket's record, removed so it cannot be used
    /// twice. Unknown, expired and empty tickets are all None.
    #[expect(
        dead_code,
        reason = "the /ws handshake consumes tickets once it is ported"
    )]
    pub fn consume(&self, ticket: &str) -> Option<Ticket> {
        self.consume_at(ticket, Instant::now())
    }

    fn consume_at(&self, ticket: &str, now: Instant) -> Option<Ticket> {
        if ticket.is_empty() {
            return None;
        }
        let mut entries = self.lock();
        let entry = entries.get(ticket)?;
        if now > entry.expires_at {
            return None;
        }
        entries.remove(ticket).map(|e| e.ticket)
    }

    /// The minute sweep of expired tickets.
    pub fn sweep(&self) {
        let now = Instant::now();
        self.lock().retain(|_, e| now <= e.expires_at);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Entry>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tickets_are_one_shot_and_expire() {
        let t = WsTickets::default();
        let a = t.issue("u1", 3, "s1").unwrap();
        assert_eq!(a.len(), 64);
        assert!(
            a.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
        let b = t.issue("u1", 3, "s1").unwrap();
        assert_ne!(a, b);
        assert_eq!(t.consume_at("", Instant::now()), None);
        let got = t.consume_at(&a, Instant::now()).unwrap();
        assert_eq!(
            got,
            Ticket {
                user_id: "u1".into(),
                token_version: 3,
                session_id: "s1".into()
            }
        );
        assert_eq!(t.consume_at(&a, Instant::now()), None);
        // Past its 30 seconds the ticket is gone, as TTLCache.Get sees it.
        assert_eq!(
            t.consume_at(&b, Instant::now() + TTL + Duration::from_secs(1)),
            None
        );
        assert!(t.consume_at(&b, Instant::now()).is_some());
        t.issue("u2", 0, "").unwrap();
        t.sweep();
        assert_eq!(t.lock().len(), 1);
    }
}
