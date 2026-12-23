//! What the SDK's Room keeps of the other participants (server-sdk-go
//! v2.19.0 room.go, remoteparticipant.go), as far as a resume needs it:
//! `sendSyncState` lists every published track the bot has no media of
//! (room.go:733-740; the bot subscribes to everything, so those are the
//! ones that differ).
//!
//! A track counts as subscribed once its media arrived
//! (remotepublication.go IsSubscribed: `track != nil`) and its publication
//! was known by then, or within 5 s after it.

use super::proto::ParticipantInfo;
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;
use tokio::time::Instant;

/// ParticipantInfo_DISCONNECTED.
const DISCONNECTED: i32 = 3;
/// addSubscribedMediaTrack's wait for the metadata.
const METADATA_WAIT: Duration = Duration::from_secs(5);

struct Remote {
    sid: String,
    version: u32,
    /// Track sid to IsSubscribed. Go ranges over a sync.Map; the order in
    /// the message is free.
    tracks: BTreeMap<String, bool>,
}

/// Media without its publication yet.
struct Early {
    participant: String,
    track: String,
    /// None while the participant is unknown: Go keeps that one until an
    /// update of the participant (deferParticipantUpdate).
    until: Option<Instant>,
}

#[derive(Default)]
pub struct Remotes {
    /// By identity.
    known: HashMap<String, Remote>,
    early: Vec<Early>,
}

impl Remotes {
    /// OnParticipantUpdate (room.go:1143-1187) for one that is not us;
    /// addRemoteParticipant of a join is the same without the state.
    pub fn update(&mut self, p: &ParticipantInfo) {
        if p.state == DISCONNECTED {
            if let Some(gone) = self.known.remove(&p.identity) {
                self.early.retain(|e| e.participant != gone.sid);
            }
            return;
        }
        let r = self.known.entry(p.identity.clone()).or_insert(Remote {
            sid: p.sid.clone(),
            version: 0,
            tracks: BTreeMap::new(),
        });
        // An older version of the same session changes nothing
        // (participant.go:230-234).
        if !(r.sid == p.sid && r.version > p.version) {
            if r.sid != p.sid {
                let old = std::mem::replace(&mut r.sid, p.sid.clone());
                self.early
                    .retain(|e| e.participant != old || e.until.is_some());
            }
            r.version = p.version;
            r.tracks
                .retain(|sid, _| p.tracks.iter().any(|t| t.sid == *sid));
            for t in &p.tracks {
                r.tracks.entry(t.sid.clone()).or_insert(false);
            }
        }
        // clearParticipantDefers: a deferred track the update does not name.
        self.early.retain(|e| {
            e.until.is_some() || e.participant != p.sid || p.tracks.iter().any(|t| t.sid == e.track)
        });
        self.settle();
    }

    /// OnMediaTrack (room.go:1007-1033): the ids are the stream's,
    /// `<participant sid>|<stream or track sid>`, and the track's.
    pub fn media(&mut self, stream_id: &str, track_id: &str) {
        let (participant, stream) = stream_id.split_once('|').unwrap_or((stream_id, ""));
        let track = if stream.starts_with("TR_") {
            stream
        } else {
            track_id
        };
        self.early.push(Early {
            participant: participant.to_string(),
            track: track.to_string(),
            until: None,
        });
        self.settle();
    }

    fn settle(&mut self) {
        let now = Instant::now();
        let known = &mut self.known;
        self.early.retain_mut(|e| {
            let Some(r) = known.values_mut().find(|r| r.sid == e.participant) else {
                return e.until.is_none_or(|t| now < t);
            };
            if now >= *e.until.get_or_insert(now + METADATA_WAIT) {
                return false;
            }
            match r.tracks.get_mut(&e.track) {
                Some(subscribed) => {
                    *subscribed = true;
                    false
                }
                None => true,
            }
        });
    }

    /// OnRestarting (room.go:1077-1083), and OnRoomMoved ahead of
    /// its updates.
    pub fn clear(&mut self) {
        self.known.clear();
        self.early.clear();
    }

    /// The published tracks without media, sorted.
    pub fn unsubscribed(&self) -> Vec<String> {
        let mut sids: Vec<String> = self
            .known
            .values()
            .flat_map(|r| r.tracks.iter().filter(|(_, s)| !**s))
            .map(|(sid, _)| sid.clone())
            .collect();
        sids.sort();
        sids
    }
}

#[cfg(test)]
mod tests {
    use super::super::proto::TrackInfo;
    use super::*;

    fn p(identity: &str, sid: &str, version: u32, tracks: &[&str]) -> ParticipantInfo {
        ParticipantInfo {
            identity: identity.into(),
            sid: sid.into(),
            version,
            tracks: tracks
                .iter()
                .map(|t| TrackInfo {
                    sid: t.to_string(),
                    ..TrackInfo::default()
                })
                .collect(),
            ..ParticipantInfo::default()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn tracks_without_media_are_listed() {
        let mut r = Remotes::default();
        r.update(&p("a", "PA_a", 2, &["TR_1", "TR_2"]));
        assert_eq!(r.unsubscribed(), ["TR_1", "TR_2"]);
        r.media("PA_a|TR_1", "TR_1");
        assert_eq!(r.unsubscribed(), ["TR_2"]);
        // An older update of the session is dropped, a newer one is not.
        r.update(&p("a", "PA_a", 1, &[]));
        assert_eq!(r.unsubscribed(), ["TR_2"]);
        r.update(&p("a", "PA_a", 3, &["TR_1", "TR_3"]));
        assert_eq!(r.unsubscribed(), ["TR_3"]);
        // Media ahead of its publication, 4 s and 6 s.
        for (track, wait, left) in [("TR_4", 4, 1), ("TR_5", 6, 2)] {
            r.media("PA_a|stream", track);
            tokio::time::advance(Duration::from_secs(wait)).await;
            r.update(&p("a", "PA_a", 4, &["TR_1", "TR_3", track]));
            assert_eq!(r.unsubscribed().len(), left, "{track}");
        }
        // Media ahead of its participant has no limit of its own.
        r.media("PA_b|TR_6", "x");
        tokio::time::advance(Duration::from_secs(60)).await;
        r.update(&p("b", "PA_b", 0, &["TR_6"]));
        assert_eq!(r.unsubscribed(), ["TR_3", "TR_5"]);
        // Published again, its media is a new one's.
        r.update(&p("b", "PA_b", 1, &[]));
        r.update(&p("b", "PA_b", 2, &["TR_6"]));
        assert_eq!(r.unsubscribed(), ["TR_3", "TR_5", "TR_6"]);
        let mut gone = p("a", "PA_a", 9, &[]);
        gone.state = DISCONNECTED;
        r.update(&gone);
        assert_eq!(r.unsubscribed(), ["TR_6"]);
        r.clear();
        assert!(r.unsubscribed().is_empty());
    }
}
