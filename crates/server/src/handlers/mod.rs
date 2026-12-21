//! Ported handlers, registered under the Go handler name from routes_table.rs.

pub mod health;

use crate::web::Handler;
use std::collections::HashMap;

pub fn registry() -> HashMap<&'static str, Handler> {
    let mut map: HashMap<&'static str, Handler> = HashMap::new();
    map.insert("healthHandler", health::health);
    map.insert("readyHandler", health::ready);
    map.insert("inline", health::version); // GET /api/version is the only inline route
    map.insert("Auth.Register", crate::auth::handlers::register);
    map.insert("Auth.Login", crate::auth::handlers::login);
    map.insert("Auth.Refresh", crate::auth::handlers::refresh);
    map.insert("Auth.Logout", crate::auth::handlers::logout);
    map.insert("Auth.WSTicket", crate::auth::handlers::ws_ticket);
    map.insert(
        "Server.ListMyServers",
        crate::servers::handlers::list_my_servers,
    );
    map.insert("Server.GetServer", crate::servers::handlers::get_server);
    map.insert(
        "Server.ReorderServers",
        crate::servers::handlers::reorder_servers,
    );
    map.insert("Server.LeaveServer", crate::servers::handlers::leave_server);
    map.insert("Server.JoinServer", crate::servers::handlers::join_server);
    map.insert("ServerEvent.List", crate::servers::handlers::list_events);
    map.insert("ServerEvent.Get", crate::servers::handlers::get_event);
    map.insert("ServerEvent.Create", crate::servers::handlers::create_event);
    map.insert("ServerEvent.Update", crate::servers::handlers::update_event);
    map.insert("ServerEvent.Cancel", crate::servers::handlers::cancel_event);
    map.insert("ServerEvent.RSVP", crate::servers::handlers::event_rsvp);
    map.insert(
        "Server.CreateServer",
        crate::servers::handlers::create_server,
    );
    map.insert(
        "Server.UpdateServer",
        crate::servers::handlers::update_server,
    );
    map.insert(
        "Server.DeleteServer",
        crate::servers::handlers::delete_server,
    );
    map.insert(
        "Server.GetLiveKitSettings",
        crate::servers::handlers::livekit_settings,
    );
    map.insert("Role.List", crate::servers::handlers::list_roles);
    map.insert("Member.List", crate::servers::handlers::list_members);
    map.insert("Member.Get", crate::servers::handlers::get_member);
    map.insert("Member.SetNickname", crate::servers::handlers::set_nickname);
    map.insert("ServerMute.Mute", crate::servers::handlers::mute_server);
    map.insert("ServerMute.Unmute", crate::servers::handlers::unmute_server);
    map.insert(
        "ServerMute.ListMuted",
        crate::servers::handlers::muted_servers,
    );
    map.insert("ChannelMute.Mute", crate::servers::handlers::mute_channel);
    map.insert(
        "ChannelMute.Unmute",
        crate::servers::handlers::unmute_channel,
    );
    map.insert(
        "ChannelMute.ListMuted",
        crate::servers::handlers::muted_channels,
    );
    map.insert("Invite.List", crate::servers::handlers::list_invites);
    map.insert("Invite.Create", crate::servers::handlers::create_invite);
    map.insert("Invite.Delete", crate::servers::handlers::delete_invite);
    map.insert("Invite.Preview", crate::servers::handlers::invite_preview);
    map.insert(
        "ChannelPermission.ListOverrides",
        crate::servers::handlers::list_overrides,
    );
    map.insert(
        "ChannelPermission.SetOverride",
        crate::servers::handlers::set_override,
    );
    map.insert(
        "ChannelPermission.DeleteOverride",
        crate::servers::handlers::delete_override,
    );
    map.insert(
        "Member.ModifyRoles",
        crate::servers::handlers::modify_member_roles,
    );
    map.insert("Member.Kick", crate::servers::handlers::kick_member);
    map.insert("Member.Ban", crate::servers::handlers::ban_member);
    map.insert("Member.Timeout", crate::servers::handlers::timeout_member);
    map.insert(
        "Member.RemoveTimeout",
        crate::servers::handlers::remove_timeout,
    );
    map.insert("Member.GetBans", crate::servers::handlers::list_bans);
    map.insert("Member.Unban", crate::servers::handlers::unban_member);
    map.insert("Role.Create", crate::servers::handlers::create_role);
    map.insert("Role.Update", crate::servers::handlers::update_role);
    map.insert("Role.Delete", crate::servers::handlers::delete_role);
    map.insert("Role.Reorder", crate::servers::handlers::reorder_roles);
    map.insert("Category.List", crate::servers::handlers::list_categories);
    map.insert("Category.Create", crate::servers::handlers::create_category);
    map.insert("Category.Update", crate::servers::handlers::update_category);
    map.insert(
        "Category.Reorder",
        crate::servers::handlers::reorder_categories,
    );
    map.insert("Category.Delete", crate::servers::handlers::delete_category);
    map.insert("Channel.List", crate::servers::handlers::list_channels);
    map.insert("Message.List", crate::messages::handlers::list);
    map.insert("Message.Events", crate::messages::handlers::events);
    map.insert("Message.Create", crate::messages::handlers::create);
    map.insert("Message.Update", crate::messages::handlers::update);
    map.insert("Message.Delete", crate::messages::handlers::delete);
    map.insert(
        "Message.DeliveryHealth",
        crate::messages::handlers::delivery_health,
    );
    map.insert("Channel.Create", crate::servers::handlers::create_channel);
    map.insert("Channel.Update", crate::servers::handlers::update_channel);
    map.insert("Channel.Delete", crate::servers::handlers::delete_channel);
    map.insert(
        "Channel.Reorder",
        crate::servers::handlers::reorder_channels,
    );
    map.insert(
        "EmailVerification.Status",
        crate::auth::handlers::email_verification_status,
    );
    map.insert(
        "EmailVerification.Request",
        crate::auth::handlers::email_verification_request,
    );
    map.insert(
        "EmailVerification.Verify",
        crate::auth::handlers::verify_email,
    );
    map.insert("Auth.LogoutAll", crate::auth::handlers::logout_all);
    map.insert("Auth.Me", crate::auth::handlers::me);
    map.insert("Auth.ListSessions", crate::auth::handlers::list_sessions);
    map.insert("Auth.RevokeSession", crate::auth::handlers::revoke_session);
    map.insert(
        "Auth.ChangePassword",
        crate::auth::handlers::change_password,
    );
    map.insert("Auth.ChangeEmail", crate::auth::handlers::change_email);
    map.insert(
        "Auth.ForgotPassword",
        crate::auth::handlers::forgot_password,
    );
    map.insert("Auth.ResetPassword", crate::auth::handlers::reset_password);
    map.insert("Auth.MFAStatus", crate::auth::handlers::mfa_status);
    map.insert("Auth.MFAAction", crate::auth::handlers::mfa_action);
    map.insert("AccountStatus.Get", crate::auth::handlers::account_status);
    map.insert(
        "AccountDeletionStatus.Get",
        crate::auth::handlers::deletion_status,
    );
    map.insert(
        "Auth.DisableAccount",
        crate::auth::handlers::disable_account,
    );
    map.insert("Auth.DeleteAccount", crate::auth::handlers::delete_account);
    map.insert(
        "Friendship.ListFriends",
        crate::social::handlers::list_friends,
    );
    map.insert(
        "Friendship.ListRequests",
        crate::social::handlers::list_requests,
    );
    map.insert(
        "Friendship.SendRequest",
        crate::social::handlers::send_request,
    );
    map.insert(
        "Friendship.AcceptRequest",
        crate::social::handlers::accept_request,
    );
    map.insert(
        "Friendship.DeclineRequest",
        crate::social::handlers::decline_request,
    );
    map.insert(
        "Friendship.RemoveFriend",
        crate::social::handlers::remove_friend,
    );
    map.insert("Block.ListBlocked", crate::social::handlers::list_blocked);
    map.insert("Block.BlockUser", crate::social::handlers::block_user);
    map.insert("Block.UnblockUser", crate::social::handlers::unblock_user);
    map.insert(
        "DownloadPrompt.Dismiss",
        crate::users::handlers::dismiss_download_prompt,
    );
    map.insert(
        "DownloadPrompt.DismissWelcome",
        crate::users::handlers::dismiss_welcome,
    );
    map.insert("ProfileShowcase.Get", crate::users::handlers::showcase_get);
    map.insert("ProfileShowcase.Put", crate::users::handlers::showcase_put);
    map.insert(
        "ProfileShowcase.GetPublic",
        crate::users::handlers::showcase_public,
    );
    map.insert(
        "Member.UpdateProfile",
        crate::users::handlers::update_profile,
    );
    map.insert(
        "Member.GetUserProfile",
        crate::users::handlers::get_user_profile,
    );
    map.insert("UserNote.Get", crate::users::handlers::get_note);
    map.insert("UserNote.Set", crate::users::handlers::set_note);
    map.insert("Preferences.Get", crate::users::handlers::get_preferences);
    map.insert(
        "Preferences.Update",
        crate::users::handlers::update_preferences,
    );
    map.insert("Device.Register", crate::devices::handlers::register);
    map.insert("Device.List", crate::devices::handlers::list);
    map.insert("Device.Delete", crate::devices::handlers::delete);
    map.insert(
        "Device.UploadPrekeys",
        crate::devices::handlers::upload_prekeys,
    );
    map.insert(
        "Device.UpdateSignedPrekey",
        crate::devices::handlers::update_signed_prekey,
    );
    map.insert(
        "Device.GetPrekeyCount",
        crate::devices::handlers::prekey_count,
    );
    map.insert(
        "Device.ListPublicDevices",
        crate::devices::handlers::list_public,
    );
    map.insert(
        "Device.GetPrekeyBundles",
        crate::devices::handlers::prekey_bundles,
    );
    map.insert("GroupDM.Create", crate::groups::handlers::create);
    map.insert("GroupDM.List", crate::groups::handlers::list);
    map.insert("GroupDM.Get", crate::groups::handlers::get);
    map.insert("GroupDM.Update", crate::groups::handlers::update);
    map.insert("GroupDM.AddMember", crate::groups::handlers::add_member);
    map.insert(
        "GroupDM.RemoveMember",
        crate::groups::handlers::remove_member,
    );
    map.insert("GroupDM.Leave", crate::groups::handlers::leave);
    map.insert(
        "GroupDM.ListMessages",
        crate::groups::handlers::list_messages,
    );
    map.insert("GroupDM.SendMessage", crate::groups::handlers::send_message);
    map.insert("GroupDM.EditMessage", crate::groups::handlers::edit_message);
    map.insert(
        "GroupDM.DeleteMessage",
        crate::groups::handlers::delete_message,
    );
    map.insert(
        "GroupDM.ToggleReaction",
        crate::groups::handlers::toggle_reaction,
    );
    map.insert("GroupDM.MarkRead", crate::groups::handlers::mark_read);
    map.insert("GroupDM.MarkUnread", crate::groups::handlers::mark_unread);
    map.insert("GroupDM.SetMuted", crate::groups::handlers::set_muted);
    map.insert(
        "GroupDM.ListPinnedMessages",
        crate::groups::handlers::list_pinned,
    );
    map.insert("GroupDM.PinMessage", crate::groups::handlers::pin);
    map.insert("GroupDM.UnpinMessage", crate::groups::handlers::unpin);
    map.insert(
        "GroupDM.GetSendOutcome",
        crate::groups::handlers::send_outcome,
    );
    map.insert("GroupDM.CancelSend", crate::groups::handlers::cancel_send);
    map.insert(
        "GroupDM.ReconcileSend",
        crate::groups::handlers::reconcile_send,
    );
    map.insert("GroupDM.CallToken", crate::groups::handlers::call_token);
    map.insert(
        "GroupDMDeviceRoster.Get",
        crate::groups::handlers::device_roster,
    );
    map
}
