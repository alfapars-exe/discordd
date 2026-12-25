import { useEffect, useState } from 'react';
import { Text, View } from 'react-native';
import { useNavigation, useRoute, type RouteProp } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import type { UserStatus } from '../../../client/src/types';
import * as memberApi from '../../../client/src/api/members';
import { useConfirm } from '../../../client/src/hooks/useConfirm';
import { useUserBadges } from '../../../client/src/hooks/useUserBadges';
import { invalidateUserProfile, useUserProfile } from '../../../client/src/hooks/useUserProfile';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useBlockStore } from '../../../client/src/stores/blockStore';
import { useCosmeticsStore } from '../../../client/src/stores/cosmeticsStore';
import { useDeveloperSettingsStore } from '../../../client/src/stores/developerSettingsStore';
import { useFriendStore } from '../../../client/src/stores/friendStore';
import { useMemberStore, useMemberTimeout } from '../../../client/src/stores/memberStore';
import { useP2PCallStore } from '../../../client/src/stores/p2pCallStore';
import { usePreferencesStore } from '../../../client/src/stores/preferencesStore';
import { usePresenceStore } from '../../../client/src/stores/presenceStore';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { showApiError } from '../../../client/src/utils/apiError';
import { copyToClipboard } from '../../../client/src/utils/constants';
import { formatFullDateTime } from '../../../client/src/utils/dateFormat';
import type { Routes } from '../routes';
import { useSocket } from '../Session';
import { Button, Heading, IconButton, Row } from '../ui/controls';
import { SelectRow } from '../ui/inputs';
import { Page } from '../ui/Screen';
import { radius, space, themed, useCustomColor } from '../ui/theme';
import { useAccess, useLoadedMembers } from './access';
import { friendProblem, openDm, tell, useBusy } from './actions';
import { BadgeSheet } from './Badges';
import { BanSheet, NicknameSheet, RolesSheet, TimeoutSheet } from './Moderation';
import { memberName } from './names';
import { Note } from './Person';
import { ProfileBoard } from './ProfileBoard';
import { ProfileHero, type Identity } from './ProfileHero';
import { ProfileNote } from './ProfileNote';
import { ReportSheet } from './ReportSheet';

export function ProfileScreen() {
  const { t } = useTranslation('common');
  const navigation = useNavigation();
  const { userId, serverId } = useRoute<RouteProp<Routes, 'Profile'>>().params;
  const title = t('userProfile');
  useEffect(() => navigation.setOptions({ title }), [navigation, title]);
  return (
    <Page>
      <Profile key={`${userId} ${serverId}`} userId={userId} serverId={serverId} />
    </Page>
  );
}

type Props = { userId: string; serverId?: string };

function Profile({ userId, serverId }: Props) {
  const { t } = useTranslation('common');
  const own = useAuthStore((s) => (s.user?.id === userId ? s.user : undefined));
  const { status: membersStatus } = useLoadedMembers(serverId);
  const { member } = useAccess(serverId, userId);
  const { profile: found, loading } = useUserProfile(userId, !own);
  const profile = own ?? found;
  const friend = useFriendStore((s) =>
    [...s.friends, ...s.incoming, ...s.outgoing].find((other) => other.user_id === userId),
  );
  const badges = useUserBadges(userId);
  const present = usePresenceStore((s) => s.statusByUserId[userId]);
  const online = useMemberStore((s) => s.onlineUserIds.has(userId));
  useEffect(() => {
    if (serverId) void useCosmeticsStore.getState().loadServer(serverId);
  }, [serverId]);

  const who: Identity | undefined =
    member ??
    profile ??
    (friend && { ...friend, id: userId, custom_status: friend.user_custom_status });
  if (!who) {
    const waiting = loading || (!!serverId && membersStatus === 'loading');
    return waiting ? (
      <Note text={t('loading')} />
    ) : (
      <Note text={t('phone:people.profileError')} onRetry={() => invalidateUserProfile(userId)} />
    );
  }
  const known = present ?? member?.status ?? friend?.user_status ?? own?.status;
  const status = known ?? (online ? 'online' : 'offline');
  return (
    <>
      <ProfileHero
        who={who}
        profile={profile}
        status={status}
        badges={badges}
        serverId={member && serverId}
      />
      {own ? <OwnStatus /> : <Contact who={who} />}
      {serverId && member && <InServer serverId={serverId} userId={userId} />}
      <ProfileBoard userId={userId} serverId={member && serverId} offline={status === 'offline'} />
      {!own && <ProfileNote userId={userId} />}
      <More who={who} own={!!own} />
    </>
  );
}

const STATUSES = ['online', 'idle', 'dnd', 'offline'] as const;

function OwnStatus() {
  const { t } = useTranslation('common');
  const { sendWS } = useSocket();
  const status = useAuthStore((s) => s.manualStatus);
  const choose = (next: UserStatus) => {
    useAuthStore.getState().setManualStatus(next);
    sendWS('presence_update', { status: next, is_auto: false });
  };
  return (
    <SelectRow<UserStatus>
      title={t('setStatus')}
      value={status}
      choices={STATUSES.map((value) => ({
        value,
        title: t(value === 'offline' ? 'invisible' : value),
      }))}
      onChange={choose}
      testID="own-status"
    />
  );
}

/** Writing, calling, and being friends or not. */
function Contact({ who }: { who: Identity }) {
  const styles = useStyles();
  const { t } = useTranslation('common');
  const confirm = useConfirm();
  const { busy, run } = useBusy();
  const friends = useFriendStore((s) => s.friends.some((f) => f.user_id === who.id));
  const incoming = useFriendStore((s) => s.incoming.find((f) => f.user_id === who.id));
  const outgoing = useFriendStore((s) => s.outgoing.find((f) => f.user_id === who.id));
  const store = useFriendStore.getState();
  const call = (type: 'voice' | 'video') => useP2PCallStore.getState().initiateCall(who.id, type);

  const remove = async () => {
    const sure = await confirm({
      message: t('confirmRemoveFriend', { username: who.username }),
      confirmLabel: t('removeFriend'),
      danger: true,
    });
    if (sure) await tell(store.removeFriend(who.id));
  };
  const add = async () => {
    const answer = await store.sendRequest(who.username);
    const text = answer.success
      ? t('friendRequestSent', { username: who.username })
      : friendProblem(answer);
    useToastStore.getState().addToast(answer.success ? 'success' : 'error', text);
  };
  return (
    <>
      <View style={styles.contact}>
        <View style={styles.grow}>
          <Button
            title={t('sendMessage')}
            onPress={() => void run(() => openDm(who.id, who.display_name || who.username))}
            disabled={busy}
            testID="profile-message"
          />
        </View>
        <IconButton
          icon="phone"
          label={t('voiceCall')}
          onPress={() => call('voice')}
          testID="profile-call"
        />
        <IconButton
          icon="camera"
          label={t('videoCall')}
          onPress={() => call('video')}
          testID="profile-video"
        />
      </View>
      {friends ? (
        <Row
          title={t('removeFriend')}
          icon="friends"
          danger
          disabled={busy}
          onPress={() => void run(remove)}
          testID="friend-remove"
        />
      ) : incoming ? (
        <>
          <Row
            title={t('acceptRequest')}
            icon="check"
            disabled={busy}
            onPress={() => void run(() => tell(store.acceptRequest(incoming.id)))}
            testID="friend-accept"
          />
          <Row
            title={t('friendDecline')}
            icon="close"
            disabled={busy}
            onPress={() => void run(() => tell(store.declineRequest(incoming.id)))}
            testID="friend-decline"
          />
        </>
      ) : outgoing ? (
        <Row
          title={t('cancelRequest')}
          icon="close"
          disabled={busy}
          onPress={() => void run(() => tell(store.declineRequest(outgoing.id)))}
          testID="friend-cancel"
        />
      ) : (
        <Row
          title={t('addFriend')}
          icon="plus"
          disabled={busy}
          onPress={() => void run(add)}
          testID="friend-add"
        />
      )}
    </>
  );
}

type Task = 'roles' | 'nickname' | 'timeout' | 'ban';

/** Someone's roles in the server, and what this account may do about them there. */
function InServer({ serverId, userId }: { serverId: string; userId: string }) {
  const styles = useStyles();
  const { t, i18n } = useTranslation('common');
  const navigation = useNavigation();
  const confirm = useConfirm();
  const { busy, run } = useBusy();
  const custom = useCustomColor();
  const { member, me, ...may } = useAccess(serverId, userId);
  const timeout = useMemberTimeout(serverId, userId);
  const [open, setOpen] = useState<Task>();
  if (!member || !me) return null;
  const close = () => setOpen(undefined);
  const leave = () => navigation.goBack();
  // A right that was taken away closes its sheet, too.
  const task = open && may[open] ? open : undefined;
  const sheet = { serverId, member, onClose: close };

  const kick = async () => {
    const sure = await confirm({
      message: t('confirmKick', { username: memberName(member) }),
      confirmLabel: t('kick'),
      danger: true,
    });
    if (!sure) return;
    const answer = await memberApi.kickMember(serverId, userId);
    if (!answer.success) return showApiError(answer, { fallbackKey: 'common:kickError' });
    useToastStore.getState().addToast('success', t('settings:memberKicked'));
    leave();
  };
  const release = async () => {
    const answer = await memberApi.removeTimeout(serverId, userId);
    if (!answer.success) showApiError(answer, { fallbackKey: 'common:removeTimeoutError' });
    else useToastStore.getState().addToast('success', t('settings:memberTimeoutRemoved'));
  };
  const roles = [...member.roles].sort((a, b) => b.position - a.position);

  return (
    <>
      {timeout && (
        <Row
          title={t('timeoutActive')}
          detail={t('timeoutActiveUntil', {
            date: formatFullDateTime(timeout.expires_at, i18n.language),
          })}
          icon="micMuted"
          testID="timed-out"
        />
      )}
      {roles.length > 0 && (
        <>
          <Heading>{t('roles')}</Heading>
          <View style={styles.roles} testID="profile-roles">
            {roles.map((role) => (
              <View key={role.id} style={styles.role}>
                <View
                  style={[styles.dot, !!role.color && { backgroundColor: custom(role.color) }]}
                  testID={`dot-${role.name}`}
                />
                <Text style={styles.roleText}>{role.name}</Text>
              </View>
            ))}
          </View>
        </>
      )}
      {(may.roles || may.nickname || may.timeout || may.kick || may.ban) && (
        <Heading>{t('moderation')}</Heading>
      )}
      {may.roles && (
        <Row
          title={t('editRoles')}
          icon="shield"
          onPress={() => setOpen('roles')}
          testID="member-roles"
        />
      )}
      {may.nickname && (
        <Row
          title={t('editNickname')}
          icon="edit"
          onPress={() => setOpen('nickname')}
          testID="member-nickname"
        />
      )}
      {may.timeout && timeout && (
        <Row
          title={t('removeTimeout')}
          icon="mic"
          disabled={busy}
          onPress={() => void run(release)}
          testID="member-timeout-remove"
        />
      )}
      {may.timeout && (
        <Row
          title={t('timeout')}
          icon="micMuted"
          onPress={() => setOpen('timeout')}
          testID="member-timeout"
        />
      )}
      {may.kick && (
        <Row
          title={t('kick')}
          icon="close"
          danger
          disabled={busy}
          onPress={() => void run(kick)}
          testID="member-kick"
        />
      )}
      {may.ban && (
        <Row
          title={t('ban')}
          icon="lock"
          danger
          onPress={() => setOpen('ban')}
          testID="member-ban"
        />
      )}
      {task === 'roles' && <RolesSheet {...sheet} me={me} />}
      {task === 'nickname' && <NicknameSheet {...sheet} />}
      {task === 'timeout' && <TimeoutSheet {...sheet} />}
      {task === 'ban' && <BanSheet {...sheet} onGone={leave} />}
    </>
  );
}

type Privacy = { ignoredUsers?: Record<string, boolean> };

function More({ who, own }: { who: Identity; own: boolean }) {
  const { t } = useTranslation('common');
  const confirm = useConfirm();
  const { busy, run } = useBusy();
  const [open, setOpen] = useState<'report' | 'badges'>();
  const blocked = useBlockStore((s) => s.blockedUserIds.includes(who.id));
  const privacy = usePreferencesStore((s) => s.get<Privacy>('privacy'));
  const ignored = privacy?.ignoredUsers?.[who.id] === true;
  const admin = useAuthStore((s) => s.user?.is_platform_admin === true);
  const developer = useDeveloperSettingsStore((s) => s.developerMode);
  const name = who.display_name || who.username;

  const ignore = () => {
    // Preferences are merged into the kept ones: leaving the name out would change nothing.
    const ignoredUsers = { ...privacy?.ignoredUsers, [who.id]: !ignored };
    usePreferencesStore.getState().set({ privacy: { ...privacy, ignoredUsers } });
  };
  const block = async () => {
    const { blockUser, unblockUser } = useBlockStore.getState();
    if (blocked) return tell(unblockUser(who.id));
    const sure = await confirm({
      message: t('confirmBlock', { username: who.username }),
      confirmLabel: t('block'),
      danger: true,
    });
    if (sure) await tell(blockUser(who.id));
  };
  const copy = () =>
    copyToClipboard(who.id).catch(() =>
      useToastStore.getState().addToast('error', t('shortcutCopyFailed')),
    );
  if (own && !admin && !developer) return null;

  return (
    <>
      <Heading>{t('userActions')}</Heading>
      {admin && (
        <Row
          title={t('assignBadge')}
          icon="bookmark"
          onPress={() => setOpen('badges')}
          testID="profile-badges"
        />
      )}
      {developer && (
        <Row
          title={t('copyUserId')}
          icon="hash"
          onPress={() => void copy()}
          testID="profile-copy-id"
        />
      )}
      {!own && (
        <>
          <Row
            title={t(ignored ? 'unignore' : 'ignore')}
            icon="speakerMuted"
            onPress={ignore}
            testID="profile-ignore"
          />
          <Row
            title={t(blocked ? 'unblock' : 'block')}
            icon="lock"
            danger={!blocked}
            disabled={busy}
            onPress={() => void run(block)}
            testID="profile-block"
          />
          <Row
            title={t('report')}
            icon="shield"
            danger
            onPress={() => setOpen('report')}
            testID="profile-report"
          />
        </>
      )}
      {open === 'report' && (
        <ReportSheet target={{ userId: who.id, name }} onClose={() => setOpen(undefined)} />
      )}
      {open === 'badges' && (
        <BadgeSheet userId={who.id} name={name} onClose={() => setOpen(undefined)} />
      )}
    </>
  );
}

const useStyles = themed((theme) => ({
  contact: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: space[2],
    paddingHorizontal: space[4],
    paddingVertical: space[3],
  },
  grow: { flex: 1 },
  roles: { flexDirection: 'row', flexWrap: 'wrap', gap: space[2], paddingHorizontal: space[4] },
  role: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: space[1],
    paddingHorizontal: space[2],
    paddingVertical: space[1],
    borderRadius: radius.control,
    backgroundColor: theme.surface,
  },
  roleText: { color: theme.text, fontSize: 13 },
  dot: { width: 10, height: 10, borderRadius: 5, backgroundColor: theme.muted },
}));
