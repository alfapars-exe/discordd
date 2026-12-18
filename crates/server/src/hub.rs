//! The seam for ws.Broadcaster and the in-memory game-activity reconcile.
//!
//! `/ws` is not ported yet, so no client can be connected to this server and
//! there is nobody to deliver to: every event is dropped. Domain code calls
//! the hub exactly where Go broadcasts, with the payload built lazily, so the
//! real hub can take over these call sites unchanged. PARITY.md lists the
//! event ops that are dropped until then.

pub struct Hub;

impl Hub {
    /// Hub.BroadcastToUser(user, ws.Event{Op: op, Data: data()}).
    pub fn to_user(&self, _user: &str, _op: &'static str, _data: impl FnOnce() -> String) {}

    /// GameActivityService.RelationshipChanged.
    pub fn relationship_changed(&self, _a: &str, _b: &str) {}
}
