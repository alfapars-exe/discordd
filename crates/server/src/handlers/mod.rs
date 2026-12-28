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
    map.insert("WS.HandleConnection", crate::hub::handle_connection);
    map.insert("WS.HandleBotConnection", crate::hub::handle_bot_connection);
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
    map.insert("DMSettings.GetSettings", crate::dms::handlers::get_settings);
    map.insert("DM.ListChannels", crate::dms::handlers::list_channels);
    map.insert(
        "DM.SendCapabilities",
        crate::dms::handlers::send_capabilities,
    );
    map.insert("DMDeviceRoster.Get", crate::dms::handlers::device_roster);
    map.insert("DM.GetEvents", crate::dms::handlers::get_events);
    map.insert(
        "DM.CreateOrGetChannel",
        crate::dms::handlers::create_or_get_channel,
    );
    map.insert(
        "DM.GetOrCreateSelfChannel",
        crate::dms::handlers::get_or_create_self_channel,
    );
    map.insert("DMSettings.HideDM", crate::dms::handlers::hide_dm);
    map.insert("DMSettings.UnhideDM", crate::dms::handlers::unhide_dm);
    map.insert(
        "DMSettings.PinConversation",
        crate::dms::handlers::pin_conversation,
    );
    map.insert(
        "DMSettings.UnpinConversation",
        crate::dms::handlers::unpin_conversation,
    );
    map.insert("DMSettings.MuteDM", crate::dms::handlers::mute_dm);
    map.insert("DMSettings.UnmuteDM", crate::dms::handlers::unmute_dm);
    map.insert("DM.AcceptRequest", crate::dms::handlers::accept_request);
    map.insert("DM.DeclineRequest", crate::dms::handlers::decline_request);
    map.insert("DM.GetMessages", crate::dms::handlers::get_messages);
    map.insert("DM.SendMessage", crate::dms::handlers::send_message);
    map.insert(
        "DM.SendIdempotentMessage",
        crate::dms::handlers::send_idempotent_message,
    );
    map.insert("DM.EditMessage", crate::dms::handlers::edit_message);
    map.insert("DM.DeleteMessage", crate::dms::handlers::delete_message);
    map.insert("DM.ToggleReaction", crate::dms::handlers::toggle_reaction);
    map.insert("DM.PinMessage", crate::dms::handlers::pin_message);
    map.insert("DM.UnpinMessage", crate::dms::handlers::unpin_message);
    map.insert(
        "DM.GetPinnedMessages",
        crate::dms::handlers::get_pinned_messages,
    );
    map.insert("DM.SearchMessages", crate::dms::handlers::search_messages);
    map.insert("DM.ToggleE2EE", crate::dms::handlers::toggle_e2ee);
    map.insert("DM.MarkRead", crate::dms::handlers::mark_read);
    map.insert("DM.MarkUnread", crate::dms::handlers::mark_unread);
    map.insert("Message.List", crate::messages::handlers::list);
    map.insert("Message.Events", crate::messages::handlers::events);
    map.insert("Message.Create", crate::messages::handlers::create);
    map.insert("Message.Update", crate::messages::handlers::update);
    map.insert("Message.Delete", crate::messages::handlers::delete);
    map.insert("Reaction.Toggle", crate::messages::reactions::toggle);
    map.insert("Pin.ListPins", crate::messages::pins::list);
    map.insert("Pin.Pin", crate::messages::pins::pin);
    map.insert("Pin.Unpin", crate::messages::pins::unpin);
    map.insert("ReadState.MarkRead", crate::messages::reads::mark_read);
    map.insert("ReadState.MarkUnread", crate::messages::reads::mark_unread);
    map.insert(
        "ReadState.MarkAllRead",
        crate::messages::reads::mark_all_read,
    );
    map.insert("ReadState.GetUnreads", crate::messages::reads::unreads);
    map.insert("Thread.List", crate::messages::threads::list);
    map.insert("Thread.Create", crate::messages::threads::create);
    map.insert("Thread.Get", crate::messages::threads::get);
    map.insert("Thread.SetArchived", crate::messages::threads::set_archived);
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
    map.insert("Saved.List", crate::msgextras::handlers::saved_list);
    map.insert("Saved.ListIDs", crate::msgextras::handlers::saved_ids);
    map.insert("Saved.Create", crate::msgextras::handlers::saved_create);
    map.insert(
        "Saved.UpdateNote",
        crate::msgextras::handlers::saved_update_note,
    );
    map.insert("Saved.Delete", crate::msgextras::handlers::saved_delete);
    map.insert("Reminder.List", crate::msgextras::handlers::reminder_list);
    map.insert(
        "Reminder.Create",
        crate::msgextras::handlers::reminder_create,
    );
    map.insert(
        "Reminder.Update",
        crate::msgextras::handlers::reminder_update,
    );
    map.insert(
        "Reminder.Cancel",
        crate::msgextras::handlers::reminder_cancel,
    );
    map.insert("Search.Search", crate::msgextras::handlers::search);
    map.insert("LinkPreview.Get", crate::msgextras::handlers::link_preview);
    map.insert("UserNote.Set", crate::users::handlers::set_note);
    map.insert("Preferences.Get", crate::users::handlers::get_preferences);
    map.insert(
        "Preferences.Update",
        crate::users::handlers::update_preferences,
    );
    map.insert("Stats.GetPublicStats", crate::admin::stats::public_stats);
    map.insert(
        "AuditLog.ListServerAudit",
        crate::admin::audit_list::list_server_audit,
    );
    map.insert("Badge.ListBadges", crate::admin::badges::list);
    map.insert("Badge.CreateBadge", crate::admin::badges::create);
    map.insert("Badge.UpdateBadge", crate::admin::badges::update);
    map.insert("Badge.DeleteBadge", crate::admin::badges::delete);
    map.insert("Badge.AssignBadge", crate::admin::badges::assign);
    map.insert("Badge.UnassignBadge", crate::admin::badges::unassign);
    map.insert("Badge.GetUserBadges", crate::admin::badges::user_badges);
    map.insert("Admin.ListUsers", crate::admin::users::list_users);
    map.insert("Admin.ListServers", crate::admin::users::list_servers);
    map.insert("Admin.PlatformBanUser", crate::admin::users::ban);
    map.insert("Admin.PlatformUnbanUser", crate::admin::users::unban);
    map.insert("Admin.SetUserPlatformAdmin", crate::admin::users::set_admin);
    map.insert("Admin.ListLiveKitInstances", crate::admin::livekit::list);
    map.insert("Admin.GetLiveKitInstance", crate::admin::livekit::get);
    map.insert("Admin.DeleteLiveKitInstance", crate::admin::livekit::delete);
    map.insert("Admin.CreateLiveKitInstance", crate::admin::livekit::create);
    map.insert("Admin.UpdateLiveKitInstance", crate::admin::livekit::update);
    map.insert(
        "Admin.GetLiveKitQuotaReport",
        crate::admin::livekit::quota_report,
    );
    map.insert(
        "Admin.UpdateLiveKitQuotaSettings",
        crate::admin::livekit::quota_settings,
    );
    map.insert(
        "Admin.GetLiveKitInstanceMetrics",
        crate::admin::livekit::metrics,
    );
    map.insert(
        "Admin.GetLiveKitInstanceMetricsHistory",
        crate::admin::livekit::metrics_history,
    );
    map.insert(
        "Admin.GetLiveKitInstanceMetricsTimeSeries",
        crate::admin::livekit::metrics_timeseries,
    );
    map.insert("Voice.Token", crate::voice::handlers::token);
    map.insert(
        "Voice.ScreenShareToken",
        crate::voice::handlers::screen_share_token,
    );
    map.insert("Voice.VoiceStates", crate::voice::handlers::voice_states);
    map.insert(
        "LiveKitWebhook.HandleWebhook",
        crate::voice::webhook::handle,
    );
    map.insert(
        "Admin.MigrateServerInstance",
        crate::admin::livekit::migrate_server,
    );
    map.insert("Feedback.CreateTicket", crate::admin::feedback::create);
    map.insert("Feedback.ListMyTickets", crate::admin::feedback::list_mine);
    map.insert("Feedback.GetTicket", crate::admin::feedback::get);
    map.insert("Feedback.AddReply", crate::admin::feedback::add_reply);
    map.insert("Feedback.DeleteTicket", crate::admin::feedback::delete);
    map.insert(
        "Feedback.AdminListTickets",
        crate::admin::feedback::admin_list,
    );
    map.insert("Feedback.AdminGetTicket", crate::admin::feedback::admin_get);
    map.insert("Feedback.AdminReply", crate::admin::feedback::admin_reply);
    map.insert(
        "Feedback.AdminUpdateStatus",
        crate::admin::feedback::admin_status,
    );
    map.insert("Report.CreateReport", crate::admin::reports::create);
    map.insert("Admin.ListReports", crate::admin::reports::list);
    map.insert(
        "Admin.UpdateReportStatus",
        crate::admin::reports::update_status,
    );
    map.insert("ClientLog.Log", crate::admin::clientlog::log);
    map.insert("Admin.ListAppLogs", crate::admin::logs::list);
    map.insert("Admin.AppLogHealth", crate::admin::logs::health);
    map.insert("Admin.ClearAppLogs", crate::admin::logs::clear);
    map.insert("Notification.List", crate::notifications::handlers::list);
    map.insert("Notification.Count", crate::notifications::handlers::count);
    map.insert(
        "Notification.MarkAllRead",
        crate::notifications::handlers::mark_all_read,
    );
    map.insert(
        "Notification.MarkRead",
        crate::notifications::handlers::mark_read,
    );
    map.insert(
        "Personalization.Recommendations",
        crate::notifications::personalization::handler,
    );
    map.insert(
        "EmailUnsubscribe.Confirm",
        crate::email::unsubscribe::confirm,
    );
    map.insert(
        "EmailUnsubscribe.Unsubscribe",
        crate::email::unsubscribe::unsubscribe,
    );
    map.insert("DataExport.Create", crate::export::handlers::create);
    map.insert("DataExport.Get", crate::export::handlers::get);
    map.insert("DataExport.Download", crate::export::handlers::download);
    map.insert(
        "DataExport.DownloadAttachments",
        crate::export::handlers::download_attachments,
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
    map.insert("GroupDM.Deleted", crate::groups::handlers::deleted);
    map.insert(
        "GroupDM.DeletedMessages",
        crate::groups::handlers::deleted_messages,
    );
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
    map.insert("MediaLabel.Get", crate::media::media_label::get);
    map.insert("MediaLabel.Set", crate::media::media_label::set);
    map.insert("MediaLabel.Delete", crate::media::media_label::delete);
    map.insert("Cosmetic.GetMine", crate::media::cosmetics::get_mine);
    map.insert("Cosmetic.Equip", crate::media::cosmetics::equip);
    map.insert(
        "Cosmetic.SetPlainServer",
        crate::media::cosmetics::set_plain_server,
    );
    map.insert(
        "Cosmetic.LookupGlobal",
        crate::media::cosmetics::lookup_global,
    );
    map.insert(
        "Cosmetic.ServerCosmetics",
        crate::media::cosmetics::server_cosmetics,
    );
    map.insert("GameJoin.Targets", crate::media::game_join::targets);
    map.insert("GameJoin.Mint", crate::media::game_join::mint);
    map.insert("GameJoin.Consume", crate::media::game_join::consume);
    map.insert("ClipRecording.Consent", crate::media::clips::consent);
    map.insert("ClipRecording.Start", crate::media::clips::start);
    map.insert("ClipRecording.Stop", crate::media::clips::stop);
    map.insert("Entrance.ListMine", crate::media::entrance::list_mine);
    map.insert("Entrance.Upload", crate::media::entrance::upload);
    map.insert("Entrance.Rename", crate::media::entrance::rename);
    map.insert("Entrance.Delete", crate::media::entrance::delete);
    map.insert(
        "Entrance.PutSelection",
        crate::media::entrance::put_selection,
    );
    map.insert("Entrance.GetSettings", crate::media::entrance::get_settings);
    map.insert(
        "Entrance.PatchSettings",
        crate::media::entrance::patch_settings,
    );
    map.insert("Entrance.SetChannel", crate::media::entrance::set_channel);
    map.insert("Entrance.ListMutes", crate::media::entrance::list_mutes);
    map.insert("Entrance.Mute", crate::media::entrance::mute);
    map.insert("Entrance.Unmute", crate::media::entrance::unmute);
    map.insert("Soundboard.List", crate::media::soundboard::list);
    map.insert("Soundboard.Create", crate::media::soundboard::create);
    map.insert("Soundboard.Update", crate::media::soundboard::update);
    map.insert("Soundboard.Delete", crate::media::soundboard::delete);
    map.insert("Soundboard.Play", crate::media::soundboard::play);
    map.insert("UploadDownload.Serve", crate::uploads::serve::serve);
    {
        use crate::uploads::avatar as a;
        map.insert("Avatar.UploadUserAvatar", a::upload_user_avatar);
        map.insert("Avatar.UploadUserBanner", a::upload_user_banner);
        map.insert("Avatar.DeleteUserBanner", a::delete_user_banner);
        map.insert("Avatar.UploadUserWallpaper", a::upload_user_wallpaper);
        map.insert("Avatar.DeleteUserWallpaper", a::delete_user_wallpaper);
        map.insert("Avatar.UploadServerIcon", a::upload_server_icon);
    }
    map.insert("Gif.Trending", crate::uploads::gif::trending);
    map.insert("Gif.Search", crate::uploads::gif::search);
    {
        use crate::uploads::expressions as x;
        map.insert("Emoji.List", x::emoji_list);
        map.insert("Emoji.ListMine", x::emoji_list_mine);
        map.insert("Emoji.Create", x::emoji_create);
        map.insert("Emoji.Update", x::emoji_update);
        map.insert("Emoji.Delete", x::emoji_delete);
        map.insert("Sticker.List", x::sticker_list);
        map.insert("Sticker.ListMine", x::sticker_list_mine);
        map.insert("Sticker.Create", x::sticker_create);
        map.insert("Sticker.Update", x::sticker_update);
        map.insert("Sticker.Delete", x::sticker_delete);
        map.insert("ExpressionClone.CloneEmoji", x::clone_emoji);
        map.insert("ExpressionClone.CloneSticker", x::clone_sticker);
    }
    map.insert("Music.Search", crate::music::handlers::search);
    map.insert("Music.Play", crate::music::handlers::play);
    map.insert("Music.Pause", crate::music::handlers::pause);
    map.insert("Music.Resume", crate::music::handlers::resume);
    map.insert("Music.Stop", crate::music::handlers::stop);
    map.insert("Music.Skip", crate::music::handlers::skip);
    map.insert("Music.Seek", crate::music::handlers::seek);
    map.insert("Music.State", crate::music::handlers::state);
    map.insert("Music.Restore", crate::music::handlers::restore);
    map.insert("Music.AdoptControl", crate::music::handlers::adopt_control);
    map.insert(
        "Music.RemoveQueueItem",
        crate::music::handlers::remove_queue_item,
    );
    map.insert("Music.ReorderQueue", crate::music::handlers::reorder_queue);
    map.insert("Music.ShuffleQueue", crate::music::handlers::shuffle_queue);
    map.insert(
        "Music.SetRepeatMode",
        crate::music::handlers::set_repeat_mode,
    );
    {
        use crate::e2ee::handlers as e;
        map.insert("E2EE.UpsertKeyBackup", e::upsert_key_backup);
        map.insert("E2EE.GetKeyBackup", e::get_key_backup);
        map.insert("E2EE.DeleteKeyBackup", e::delete_key_backup);
        map.insert("E2EE.CreateGroupSession", e::create_group_session);
        map.insert("E2EE.GetGroupSessions", e::get_group_sessions);
        map.insert("E2EE.GetSenderKeyRecipients", e::get_sender_key_recipients);
    }
    {
        use crate::spam::handlers as s;
        map.insert("SpamInbox.List", s::list);
        map.insert("SpamInbox.Decisions", s::decisions);
        map.insert("SpamInbox.Record", s::record);
        map.insert("SpamInbox.Restore", s::restore);
        map.insert("SpamInbox.Dismiss", s::dismiss);
    }
    map.insert(
        "Admin.HardDeleteUser",
        crate::admin::hard_delete::hard_delete_user,
    );
    map.insert(
        "Admin.AdminDeleteServer",
        crate::admin::hard_delete::admin_delete_server,
    );
    map.insert(
        "Badge.UploadBadgeIcon",
        crate::admin::badge_icon::upload_badge_icon,
    );
    map.insert(
        "Auth.RemoveApplication",
        crate::ownership::remove_application,
    );
    map.insert(
        "Auth.TransferServerOwnership",
        crate::ownership::transfer_server_ownership,
    );
    map.insert("Diagnostics.Report", crate::diagnostics::report);
    map.insert("EmailCampaign.CreateDraft", crate::campaign::create_draft);
    map.insert("EmailCampaign.Preview", crate::campaign::preview);
    map.insert("EmailCampaign.Publish", crate::campaign::publish);
    map.insert("d.botHandler.Create", crate::bots::create);
    map.insert("d.botHandler.List", crate::bots::list);
    map.insert("d.botHandler.Revoke", crate::bots::revoke);
    map.insert(
        "d.botHandler.RequestTransfer",
        crate::bots::request_transfer,
    );
    map.insert(
        "d.botHandler.ListIncomingTransfers",
        crate::bots::list_incoming_transfers,
    );
    map.insert(
        "d.botHandler.ResolveTransfer",
        crate::bots::resolve_transfer,
    );
    map.insert("landingHandler", crate::landing::serve);
    map.insert("d.botHandler.PutManifest", crate::bots::apps::put_manifest);
    map.insert(
        "d.botHandler.ListManifests",
        crate::bots::apps::list_manifests,
    );
    map.insert("d.botHandler.Install", crate::bots::apps::install);
    map.insert(
        "d.botHandler.ListInstallations",
        crate::bots::apps::list_installations,
    );
    map.insert(
        "d.botHandler.ListAvailableActions",
        crate::bots::apps::list_available_actions,
    );
    map.insert(
        "d.botHandler.RevokeInstallation",
        crate::bots::apps::revoke_installation,
    );
    map.insert(
        "d.botHandler.InvokeAction",
        crate::bots::apps::invoke_action,
    );
    map.insert("d.botHandler.InvokeTest", crate::bots::apps::invoke_test);
    map.insert(
        "d.botHandler.CompleteInvocation",
        crate::bots::apps::complete_invocation,
    );
    map.insert(
        "d.botHandler.GetInvocation",
        crate::bots::apps::get_invocation,
    );
    map.insert(
        "d.botHandler.RegisterGameIdentity",
        crate::bots::games::register_game_identity,
    );
    map.insert(
        "d.botHandler.ListGameGrants",
        crate::bots::games::list_game_grants,
    );
    map.insert(
        "d.botHandler.PutGameGrant",
        crate::bots::games::put_game_grant,
    );
    map.insert(
        "d.botHandler.RevokeGameGrant",
        crate::bots::games::revoke_game_grant,
    );
    crate::pprof::register(&mut map);
    crate::music::worker::register(&mut map);
    map
}
