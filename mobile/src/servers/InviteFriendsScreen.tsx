/* eslint-disable no-bitwise -- permissions are bits */
import { useCallback, useEffect, useRef, useState } from 'react';
import { FlatList, Share, Text, View } from 'react-native';
import { useRoute, type RouteProp } from '@react-navigation/native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useTranslation } from 'react-i18next';
import { useChannelPermissionStore } from '../../../client/src/stores/channelPermissionStore';
import { useChannelStore } from '../../../client/src/stores/channelStore';
import { useDMStore } from '../../../client/src/stores/dmStore';
import { useFriendStore } from '../../../client/src/stores/friendStore';
import { useInviteStore } from '../../../client/src/stores/inviteStore';
import type { FriendshipWithUser } from '../../../client/src/types';
import { getInviteUrl } from '../../../client/src/utils/constants';
import { Permissions } from '../../../client/src/utils/permissions';
import type { Routes } from '../routes';
import { Avatar } from '../ui/Avatar';
import { Button, Field, Heading, Row } from '../ui/controls';
import { Icon } from '../ui/Icon';
import { SelectRow } from '../ui/inputs';
import { radius, space, themed, useTheme } from '../ui/theme';
import { defaultExpiry, useInviteLimits } from './InvitesSection';
import { copy, Notice, ServerPage, tell, useTitle } from './shared';

export function InviteFriendsScreen() {
  const { t } = useTranslation('servers');
  const { serverId } = useRoute<RouteProp<Routes, 'InviteFriends'>>().params;
  useTitle(t('inviteFriends'));
  return (
    <ServerPage serverId={serverId} needs={[Permissions.ManageInvites]}>
      <InviteFriends key={serverId} serverId={serverId} />
    </ServerPage>
  );
}

/**
 * The link for the chosen channel, expiry and limit. One link for one choice:
 * what is shown is what the friends get.
 */
function useInviteLink(serverId: string, channelId: string, expiry: number, uses: number) {
  const choice = `${channelId} ${expiry} ${uses}`;
  const usual = expiry === defaultExpiry && uses === 0;
  const made = useRef(new Map<string, Promise<string | null>>());
  const [shown, setShown] = useState<{ choice: string; url: string }>();
  const [failed, setFailed] = useState<string>();

  const get = useCallback(() => {
    let link = made.current.get(choice);
    if (!link) {
      const store = useInviteStore.getState();
      link = (
        usual
          ? store.getOrCreateShareInvite(serverId, channelId || undefined)
          : store.createInvite(serverId, uses, expiry, channelId || undefined)
      ).then((invite) => {
        if (invite) {
          const url = getInviteUrl(invite.code);
          setShown({ choice, url });
          return url;
        }
        made.current.delete(choice);
        setFailed(choice);
        return null;
      });
      made.current.set(choice, link);
    } else void link.then((url) => url && setShown({ choice, url }));
    return link;
  }, [choice, usual, serverId, channelId, expiry, uses]);

  // The usual link is reused, so it can be there from the start; others are made when asked for.
  useEffect(() => {
    if (usual || made.current.has(choice)) void get();
  }, [usual, choice, get]);

  return {
    get,
    choice,
    url: shown?.choice === choice ? shown.url : undefined,
    failed: failed === choice,
  };
}

type Status = 'sending' | 'sent' | 'failed';

function InviteFriends({ serverId }: { serverId: string }) {
  const styles = useStyles();
  const theme = useTheme();
  const { t } = useTranslation('servers');
  const insets = useSafeAreaInsets();
  const limits = useInviteLimits();
  const asked = useRoute<RouteProp<Routes, 'InviteFriends'>>().params.channelId;
  const [channelId, setChannelId] = useState(asked ?? '');
  const [expiry, setExpiry] = useState(defaultExpiry);
  const [uses, setUses] = useState(0);
  const link = useInviteLink(serverId, channelId, expiry, uses);
  const [search, setSearch] = useState('');
  const [picked, setPicked] = useState<ReadonlySet<string>>(new Set());
  // By choice of link: another link has not been sent to anyone yet.
  const [states, setStates] = useState<Record<string, Status>>({});
  const stateOf = (id: string) => states[`${link.choice} ${id}`];
  const [round, setRound] = useState<{ sent: number; total: number }>();

  const groups = useChannelStore((s) => s.categories);
  const channels = groups.flatMap((group) => group.channels).filter((one) => one.type === 'text');
  const channel = channels.find((one) => one.id === channelId);
  const hidden = useChannelPermissionStore((s) =>
    s.overridesByChannel[channelId]?.some((one) => one.deny & Permissions.ViewChannel),
  );
  const friends = useFriendStore((s) => s.friends);
  const friendsStatus = useFriendStore((s) => s.friendsStatus);

  useEffect(() => void useFriendStore.getState().fetchFriends(), []);
  useEffect(() => {
    if (channelId)
      void useChannelPermissionStore.getState().fetchOverrides(channelId, serverId, true);
  }, [channelId, serverId]);

  const wanted = search.trim().toLocaleLowerCase();
  const found = friends.filter((friend) =>
    [friend.display_name, friend.username].some((name) =>
      name?.toLocaleLowerCase().includes(wanted),
    ),
  );
  const open = found.filter((friend) => !['sent', 'sending'].includes(stateOf(friend.user_id)));
  const chosen = friends.filter(
    (friend) => picked.has(friend.user_id) && stateOf(friend.user_id) !== 'sent',
  );

  const send = async ({ user_id }: FriendshipWithUser): Promise<boolean> => {
    const key = `${link.choice} ${user_id}`;
    const set = (status: Status) => setStates((now) => ({ ...now, [key]: status }));
    set('sending');
    const url = await link.get();
    if (!url) tell(false, '', t('inviteCreateFailed'));
    const dm = url && (await useDMStore.getState().createOrGetChannel(user_id));
    const ok = !!dm && (await useDMStore.getState().sendMessage(dm, url));
    set(ok ? 'sent' : 'failed');
    return ok;
  };
  const sendAll = async () => {
    let done = 0;
    setRound({ sent: 0, total: chosen.length });
    for (const [index, friend] of chosen.entries()) {
      if (await send(friend)) done += 1;
      setRound({ sent: index + 1, total: chosen.length });
    }
    setRound(undefined);
    setPicked(new Set());
    if (done) tell(true, t('invitesSent', { count: done }), '');
  };
  const copyLink = async () => {
    const url = await link.get();
    if (!url) return tell(false, '', t('inviteCreateFailed'));
    await copy(url, t('inviteLinkCopied'), t('inviteCopyFailed'));
  };
  const share = async () => {
    const url = await link.get();
    if (!url) return tell(false, '', t('inviteCreateFailed'));
    await Share.share({ message: url }).catch(() => undefined);
  };

  const all = open.length > 0 && open.every((friend) => picked.has(friend.user_id));
  return (
    <FlatList
      data={found}
      keyExtractor={(friend) => friend.user_id}
      keyboardShouldPersistTaps="handled"
      contentContainerStyle={{ paddingBottom: insets.bottom + space[4] }}
      testID="invite-friends"
      ListHeaderComponent={
        <>
          <SelectRow
            title={t('inviteTargetChannel')}
            value={channelId}
            onChange={setChannelId}
            disabled={!!round}
            testID="invite-target"
            choices={[
              { value: '', title: t('inviteServerHome') },
              ...channels.map((one) => ({ value: one.id, title: `# ${one.name}` })),
            ]}
          />
          {channel && hidden && (
            <Text accessibilityRole="alert" style={styles.warning} testID="private-warning">
              {t('invitePrivateChannelWarning', { channel: channel.name })}
            </Text>
          )}
          <SelectRow
            title={t('settings:inviteExpiry')}
            value={expiry}
            choices={limits.expiries}
            onChange={setExpiry}
            disabled={!!round}
            testID="invite-expiry"
          />
          <SelectRow
            title={t('settings:inviteMaxUses')}
            value={uses}
            choices={limits.uses}
            onChange={setUses}
            disabled={!!round}
            testID="invite-uses"
          />
          <View style={styles.form}>
            <Text style={styles.label}>{t('inviteLink')}</Text>
            <Text selectable style={styles.link} testID="invite-link">
              {link.url ?? (link.failed ? t('inviteCreateFailed') : '…')}
            </Text>
            <Button title={t('copyInviteLink')} onPress={copyLink} testID="copy-invite" />
            <Button
              title={t('phone:servers.shareLink')}
              kind="plain"
              onPress={share}
              testID="share-invite"
            />
            <Field
              label={t('searchFriends')}
              value={search}
              onChangeText={setSearch}
              autoCorrect={false}
              testID="search-friends"
            />
          </View>
          {found.length > 0 && (
            <>
              <Heading>{t('common:friends')}</Heading>
              <Row
                title={t(all ? 'deselectAll' : 'selectAll')}
                disabled={!open.length || !!round}
                onPress={() =>
                  setPicked(all ? new Set() : new Set(open.map((friend) => friend.user_id)))
                }
                testID="select-all"
              />
            </>
          )}
          {chosen.length > 0 && (
            <View style={styles.form}>
              <Button
                title={
                  round ? t('sendingInvites', round) : `${t('sendInvites')} (${chosen.length})`
                }
                disabled={!!round}
                onPress={sendAll}
                testID="send-invites"
              />
            </View>
          )}
        </>
      }
      ListEmptyComponent={
        friendsStatus === 'error' ? (
          <Notice
            text={t('common:somethingWentWrong')}
            onRetry={() => void useFriendStore.getState().fetchFriends()}
          />
        ) : friendsStatus !== 'ready' ? (
          <Notice busy />
        ) : (
          <Notice text={t(friends.length ? 'common:noResults' : 'noFriends')} />
        )
      }
      renderItem={({ item }) => {
        const id = item.user_id;
        const name = item.display_name ?? item.username;
        const state = stateOf(id);
        const title = {
          sending: 'inviteSending',
          sent: 'inviteSent',
          failed: 'retryInvite',
          open: 'invite',
        }[state ?? 'open'];
        return (
          <View style={styles.friend}>
            <View style={styles.grow}>
              <Row
                title={name}
                detail={item.display_name ? item.username : undefined}
                start={
                  <>
                    <Icon
                      name={picked.has(id) && state !== 'sent' ? 'check' : 'plus'}
                      color={picked.has(id) ? theme.primary : theme.muted}
                      size={18}
                    />
                    <Avatar name={name} url={item.avatar_url} size={36} />
                  </>
                }
                selected={picked.has(id)}
                disabled={!!round || state === 'sent' || state === 'sending'}
                onPress={() =>
                  setPicked((now) => {
                    const next = new Set(now);
                    if (!next.delete(id)) next.add(id);
                    return next;
                  })
                }
                testID={`select-${item.username}`}
              />
            </View>
            <Button
              title={t(title)}
              kind={state === 'failed' ? 'danger' : 'plain'}
              disabled={!!round || state === 'sent' || state === 'sending'}
              onPress={() => void send(item)}
              testID={`invite-${item.username}`}
            />
          </View>
        );
      }}
    />
  );
}

const useStyles = themed((theme) => ({
  form: { padding: space[4], gap: space[3] },
  label: { color: theme.muted, fontSize: 13, fontWeight: '700' },
  link: {
    padding: space[3],
    borderRadius: radius.field,
    backgroundColor: theme.field,
    color: theme.title,
    fontSize: 15,
  },
  warning: { paddingHorizontal: space[4], color: theme.warning },
  friend: { flexDirection: 'row', alignItems: 'center', paddingRight: space[4] },
  grow: { flex: 1 },
}));
