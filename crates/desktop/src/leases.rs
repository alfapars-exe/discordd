//! Cancellation leases for relayed requests.
//! Port of electron/api-request-cancellation.ts.
//!
//! WebView2 does not say when the page aborts a fetch it has handed to the
//! shell. The client therefore reserves an id first, sends it with the
//! request, and cancels by id.
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

use crate::upstream::is_api_url;

const MAX_ENTRIES: usize = 128;
const CLAIM_WITHIN: Duration = Duration::from_secs(10);
const METHODS: &[&str] = &["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"];

#[derive(Debug, Clone, Deserialize)]
pub struct Binding {
    pub url: String,
    pub method: String,
    pub upstream: String,
}

type Key = (String, String, String);

impl Binding {
    /// What a later request must match exactly.
    fn key(&self) -> Result<Key, String> {
        let invalid = || "Invalid API request registration".to_string();
        let length = |text: &str| text.encode_utf16().count();
        if length(&self.url) > 4096
            || length(&self.upstream) > 2048
            || !METHODS.contains(&self.method.as_str())
        {
            return Err(invalid());
        }
        let url = Url::parse(&self.url).map_err(|_| invalid())?;
        let upstream = Url::parse(&self.upstream).map_err(|_| invalid())?;
        if !is_api_url(&url)
            || url.fragment().is_some_and(|f| !f.is_empty())
            || !matches!(upstream.scheme(), "http" | "https")
            || !upstream.username().is_empty()
            || upstream.password().is_some()
        {
            return Err(invalid());
        }
        Ok((
            url.into(),
            self.method.clone(),
            upstream.origin().ascii_serialization(),
        ))
    }
}

struct Entry {
    owner: String,
    key: Key,
    token: CancellationToken,
    /// None once a request has claimed the lease.
    claim_by: Option<Instant>,
}

#[derive(Default)]
struct State {
    entries: HashMap<String, Entry>,
    disposed: bool,
}

#[derive(Default, Clone)]
pub struct Leases(Arc<Mutex<State>>);

/// Held until the last byte of the response is here. Dropping it frees the id.
pub struct Lease {
    id: String,
    leases: Leases,
    pub token: CancellationToken,
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.leases.lock().entries.remove(&self.id);
    }
}

impl std::fmt::Debug for Lease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Lease")
    }
}

fn valid_id(id: &str) -> bool {
    Uuid::try_parse(id).is_ok_and(|uuid| {
        uuid.get_version_num() == 4
            && uuid.get_variant() == uuid::Variant::RFC4122
            && uuid.to_string() == id
    })
}

impl Leases {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn reserve(&self, owner: &str, binding: &Binding) -> Result<String, String> {
        self.reserve_at(owner, binding, Instant::now())
    }

    fn reserve_at(&self, owner: &str, binding: &Binding, now: Instant) -> Result<String, String> {
        let mut state = self.lock();
        if state.disposed {
            return Err("API request owner unavailable".into());
        }
        let key = binding.key()?;
        state
            .entries
            .retain(|_, entry| entry.claim_by.is_none_or(|by| by > now));
        if state.entries.len() >= MAX_ENTRIES {
            return Err("Too many active API requests".into());
        }
        let id = Uuid::new_v4().to_string();
        let entry = Entry {
            owner: owner.into(),
            key,
            token: CancellationToken::new(),
            claim_by: Some(now + CLAIM_WITHIN),
        };
        state.entries.insert(id.clone(), entry);
        Ok(id)
    }

    /// Once per id, by the request that was announced.
    pub fn claim(&self, owner: &str, id: &str, binding: &Binding) -> Result<Lease, String> {
        self.claim_at(owner, id, binding, Instant::now())
    }

    fn claim_at(
        &self,
        owner: &str,
        id: &str,
        binding: &Binding,
        now: Instant,
    ) -> Result<Lease, String> {
        let unavailable = || "API request registration unavailable".to_string();
        let key = binding.key().map_err(|_| unavailable())?;
        let mut state = self.lock();
        let entry = state
            .entries
            .get_mut(id)
            .filter(|entry| {
                entry.owner == owner
                    && entry.key == key
                    && entry.claim_by.is_some_and(|by| by > now)
            })
            .ok_or_else(unavailable)?;
        entry.claim_by = None;
        Ok(Lease {
            id: id.into(),
            leases: self.clone(),
            token: entry.token.clone(),
        })
    }

    /// False when the request has already ended.
    pub fn cancel(&self, owner: &str, id: &str) -> Result<bool, String> {
        if !valid_id(id) {
            return Err("Invalid API request ID".into());
        }
        let mut state = self.lock();
        let Some(entry) = state.entries.get(id) else {
            return Ok(false);
        };
        if entry.owner != owner {
            return Err("API request owner mismatch".into());
        }
        entry.token.cancel();
        state.entries.remove(id);
        Ok(true)
    }

    /// The owner's document is gone: nobody is left to read the answers.
    pub fn retire(&self, owner: &str) {
        self.lock().entries.retain(|_, entry| {
            let keep = entry.owner != owner;
            if !keep {
                entry.token.cancel();
            }
            keep
        });
    }

    pub fn dispose(&self) {
        let mut state = self.lock();
        state.disposed = true;
        for (_, entry) in state.entries.drain() {
            entry.token.cancel();
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.lock().entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding() -> Binding {
        Binding {
            url: "app://hichat/api/messages?x=1".into(),
            method: "GET".into(),
            upstream: "https://chat.example/ignored".into(),
        }
    }

    #[test]
    fn a_lease_is_bound_to_its_request_and_used_once() {
        let leases = Leases::default();
        let id = leases.reserve("main", &binding()).expect("reserve");
        let others = [
            Binding {
                url: "app://hichat/api/messages?x=2".into(),
                ..binding()
            },
            Binding {
                method: "POST".into(),
                ..binding()
            },
            Binding {
                upstream: "https://other.example".into(),
                ..binding()
            },
        ];
        for other in &others {
            assert!(leases.claim("main", &id, other).is_err());
        }
        assert!(leases.claim("overlay", &id, &binding()).is_err());
        assert_eq!(
            leases.cancel("overlay", &id).unwrap_err(),
            "API request owner mismatch"
        );
        let same_origin = Binding {
            upstream: "https://chat.example".into(),
            ..binding()
        };
        let lease = leases.claim("main", &id, &same_origin).expect("claim");
        assert!(leases.claim("main", &id, &same_origin).is_err());
        assert_eq!(leases.cancel("main", &id), Ok(true));
        assert!(lease.token.is_cancelled());
        assert_eq!(leases.cancel("main", &id), Ok(false));
    }

    #[test]
    fn registrations_are_checked() {
        let leases = Leases::default();
        let long = format!("app://hichat/api/{}", "x".repeat(4096));
        for bad in [
            Binding {
                url: long,
                ..binding()
            },
            Binding {
                url: "app://hichat/index.html".into(),
                ..binding()
            },
            Binding {
                url: "app://evil/api/x".into(),
                ..binding()
            },
            Binding {
                url: "app://hichat/api/x#y".into(),
                ..binding()
            },
            Binding {
                url: "app://u:p@hichat/api/x".into(),
                ..binding()
            },
            Binding {
                method: "TRACE".into(),
                ..binding()
            },
            Binding {
                method: "get".into(),
                ..binding()
            },
            Binding {
                upstream: "ftp://chat.example".into(),
                ..binding()
            },
            Binding {
                upstream: "https://u:p@chat.example".into(),
                ..binding()
            },
            Binding {
                upstream: "nonsense".into(),
                ..binding()
            },
        ] {
            let error = leases.reserve("main", &bad).unwrap_err();
            assert_eq!(error, "Invalid API request registration", "{bad:?}");
        }
        assert_eq!(leases.len(), 0);
    }

    #[test]
    fn registrations_are_bounded_and_expire_unclaimed() {
        let leases = Leases::default();
        let start = Instant::now();
        let first = leases
            .reserve_at("main", &binding(), start)
            .expect("reserve");
        for _ in 1..MAX_ENTRIES {
            leases
                .reserve_at("main", &binding(), start)
                .expect("reserve");
        }
        let error = leases.reserve_at("main", &binding(), start).unwrap_err();
        assert_eq!(error, "Too many active API requests");
        let late = start + CLAIM_WITHIN;
        assert!(leases.claim_at("main", &first, &binding(), late).is_err());
        assert!(leases.reserve_at("main", &binding(), late).is_ok());
        assert_eq!(leases.len(), 1);
    }

    #[test]
    fn a_claimed_lease_does_not_expire() {
        let leases = Leases::default();
        let start = Instant::now();
        let id = leases
            .reserve_at("main", &binding(), start)
            .expect("reserve");
        let lease = leases
            .claim_at("main", &id, &binding(), start)
            .expect("claim");
        leases
            .reserve_at("main", &binding(), start + CLAIM_WITHIN * 9)
            .expect("reserve");
        assert_eq!(leases.cancel("main", &id), Ok(true));
        assert!(lease.token.is_cancelled());
    }

    #[test]
    fn cancelled_retired_and_disposed_ids_cannot_be_claimed() {
        let leases = Leases::default();
        let cancelled = leases.reserve("main", &binding()).expect("reserve");
        assert_eq!(leases.cancel("main", &cancelled), Ok(true));
        assert!(leases.claim("main", &cancelled, &binding()).is_err());

        let retired = leases.reserve("main", &binding()).expect("reserve");
        let kept = leases.reserve("other", &binding()).expect("reserve");
        leases.retire("main");
        assert!(leases.claim("main", &retired, &binding()).is_err());
        let lease = leases.claim("other", &kept, &binding()).expect("claim");

        leases.dispose();
        assert!(lease.token.is_cancelled());
        assert_eq!(
            leases.reserve("main", &binding()).unwrap_err(),
            "API request owner unavailable"
        );
    }

    #[test]
    fn finishing_frees_the_id_without_cancelling() {
        let leases = Leases::default();
        let id = leases.reserve("main", &binding()).expect("reserve");
        let lease = leases.claim("main", &id, &binding()).expect("claim");
        let token = lease.token.clone();
        drop(lease);
        assert!(!token.is_cancelled());
        assert_eq!(leases.len(), 0);
    }

    #[test]
    fn only_lower_case_v4_ids_are_ids() {
        let leases = Leases::default();
        let id = leases.reserve("main", &binding()).expect("reserve");
        let upper = "A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11";
        let version_one = "c232ab00-9414-11ec-b3c8-9f6bdeced846";
        let braces = format!("{{{id}}}");
        for bad in ["", "x", upper, version_one, braces.as_str()] {
            assert_eq!(
                leases.cancel("main", bad).unwrap_err(),
                "Invalid API request ID"
            );
        }
    }
}
