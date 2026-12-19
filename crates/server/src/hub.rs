//! The seam for ws.Broadcaster and the in-memory game-activity reconcile.
//!
//! `/ws` is not ported yet, so no client can be connected to this server and
//! there is nobody to deliver to: every event is dropped. Domain code calls
//! the hub exactly where Go broadcasts, with the payload built lazily, so the
//! real hub can take over these call sites unchanged. PARITY.md lists the
//! event ops that are dropped until then.

pub struct Hub;

impl Hub {
    /// Hub.BroadcastToServer(server, ws.Event{Op: op, Data: data()}).
    pub fn to_server(&self, _server: &str, _op: &'static str, _data: impl FnOnce() -> String) {}

    /// broadcastVisibleChannel: the online members of the channel's server
    /// who may view it. With nobody online Go returns before any lookup.
    pub fn channel_to_viewers(
        &self,
        _server: &str,
        _channel: &str,
        _op: &'static str,
        _data: impl FnOnce() -> String,
    ) {
    }

    /// VoiceChannelDeletionHandler.DeleteVoiceChannel: the in-memory voice
    /// states, screen shares, force-move grants and music bots of the
    /// channel. Voice is not ported, so there is no state to clear.
    pub fn voice_channel_deleted(&self, _server: &str, _channel: &str) {}

    /// MemberVoiceDisconnecter.DisconnectSanctionedMember: no voice state yet.
    pub fn member_sanctioned(&self, _server: &str, _user: &str) {}

    /// cachingPermResolver.invalidateChannelCache and the voice recheck it
    /// triggers: no permission cache or voice state yet.
    pub fn channel_permissions_changed(&self, _channel: &str) {}

    /// RemoveClientServerID and GameActivityService.MembershipRemoved: the
    /// hub's subscriptions and grants, none of which exist yet.
    pub fn membership_removed(&self, _server: &str, _user: &str) {}

    /// serverService.membershipVoiceCleanup on a voluntary leave: no voice
    /// state yet.
    pub fn membership_voice_cleanup(&self, _server: &str, _user: &str) {}

    /// AddClientServerID and GameActivityService.MembershipAdded: no
    /// subscriptions or grants yet.
    pub fn membership_added(&self, _server: &str, _user: &str) {}

    /// broadcastJoinedServerMember: the redacted member_join to the
    /// server. Go reads the user and roles for it only when it broadcasts.
    pub fn member_joined(&self, _server: &str, _user: &str) {}

    /// GameActivityService.ServerDeleted: no activity grants yet.
    pub fn server_deleted(&self, _server: &str) {}

    /// Hub.BroadcastToUser(user, ws.Event{Op: op, Data: data()}).
    pub fn to_user(&self, _user: &str, _op: &'static str, _data: impl FnOnce() -> String) {}

    /// The hub side of memberService.UpdateProfile: Hub.UpdateUserInfo, the
    /// redacted member_update to each of the user's servers, and
    /// profile_audience_invalidated to the viewers the audience admits.
    pub fn profile_updated(&self, _user: &str, _member: impl FnOnce() -> String) {}

    /// GameActivityService.RelationshipChanged.
    pub fn relationship_changed(&self, _a: &str, _b: &str) {}
}
