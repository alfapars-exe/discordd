//! models/role.go: the permission bits and how they combine.

pub const MANAGE_ROLES: i64 = 1 << 1;
pub const MANAGE_NICKNAMES: i64 = 1 << 19;
pub const ADMIN: i64 = 1 << 9;
pub const VIEW_CHANNEL: i64 = 1 << 12;
/// PermAll: every one of the 24 bits.
pub const ALL: i64 = (1 << 24) - 1;

/// The Go constant names the route table uses, in iota order.
const NAMES: [&str; 24] = [
    "PermManageChannels",
    "PermManageRoles",
    "PermKickMembers",
    "PermBanMembers",
    "PermManageMessages",
    "PermSendMessages",
    "PermConnectVoice",
    "PermSpeak",
    "PermStream",
    "PermAdmin",
    "PermManageInvites",
    "PermReadMessages",
    "PermViewChannel",
    "PermMoveMembers",
    "PermMuteMembers",
    "PermDeafenMembers",
    "PermUseSoundboard",
    "PermManageSoundboard",
    "PermTimeoutMembers",
    "PermManageNicknames",
    "PermManageExpressions",
    "PermUseEntranceSound",
    "PermManageApplications",
    "PermManageEvents",
];

/// The bit of a permission constant named in the route table.
pub fn bit(name: &str) -> Option<i64> {
    NAMES.iter().position(|n| *n == name).map(|i| 1 << i)
}

/// Permission.Has: admin bypasses every check.
pub fn has(p: i64, perm: i64) -> bool {
    p & ADMIN != 0 || p & perm != 0
}

/// EffectiveChannelPermission: deny inherited bits, then apply explicit
/// allows; admin bypasses overrides.
pub fn effective_channel(base: i64, allow: i64, deny: i64) -> i64 {
    if has(base, ADMIN) {
        return ALL;
    }
    (base & !deny) | allow
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANAGE_CHANNELS: i64 = 1;

    #[test]
    fn bits_match_go() {
        assert_eq!(bit("PermManageChannels"), Some(MANAGE_CHANNELS));
        assert_eq!(bit("PermAdmin"), Some(ADMIN));
        assert_eq!(bit("PermViewChannel"), Some(VIEW_CHANNEL));
        assert_eq!(bit("PermManageEvents"), Some(8_388_608));
        assert_eq!(bit("PermNope"), None);
        assert_eq!(ALL, 16_777_215);
        // Every permission the route table gates on is known.
        for r in crate::routes_table::ROUTES {
            if let crate::routes::Gate::AuthServerPerm(p) = r.gate {
                assert!(bit(p).is_some(), "{p}");
            }
        }
    }

    #[test]
    fn combining_matches_go() {
        assert!(has(ADMIN, VIEW_CHANNEL));
        assert!(!has(MANAGE_CHANNELS, VIEW_CHANNEL));
        assert_eq!(effective_channel(ADMIN, 0, ALL), ALL);
        // Allow wins over deny for the same bit.
        assert_eq!(
            effective_channel(VIEW_CHANNEL, VIEW_CHANNEL, VIEW_CHANNEL),
            VIEW_CHANNEL
        );
        assert_eq!(effective_channel(VIEW_CHANNEL | 1, 0, VIEW_CHANNEL), 1);
    }
}
