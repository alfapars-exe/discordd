import { useCallback, useEffect, useState } from 'react';
import { FlatList, View } from 'react-native';
import { useNavigation } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { useUserCosmetics } from '../../../client/src/hooks/useUserCosmetics';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useDMStore } from '../../../client/src/stores/dmStore';
import { useGroupDMStore } from '../../../client/src/stores/groupDMStore';
import { useUIStore } from '../../../client/src/stores/uiStore';
import type { DMChannelWithUser } from '../../../client/src/types';
import type { GroupDM } from '../../../client/src/types/groupDM';
import { FramedAvatar, Nameplate } from '../account/cosmetics/art';
import { matches, memberName } from '../people/names';
import { StatusDot } from '../people/Person';
import { Avatar } from '../ui/Avatar';
import { Badge, Button, Field, IconButton, Row } from '../ui/controls';
import { Icon } from '../ui/Icon';
import { ListState } from '../ui/ListState';
import { Menu } from '../ui/Menu';
import { TabScreen } from '../ui/Screen';
import { space, themed, useTheme } from '../ui/theme';
import { dmName, isNotes, openDmPage, toastError, useStatus } from './dms';
import { useDmActions } from './useDmActions';
import { useGroupActions } from './useGroupActions';

type Item = { group: GroupDM; dm?: undefined } | { dm: DMChannelWithUser; group?: undefined };

/** Notes to oneself, groups, then people, in the order the web lists them. */
export function MessagesScreen() {
  const styles = useStyles();
  const { t } = useTranslation(['common', 'dm']);
  const navigation = useNavigation();
  const me = useAuthStore((s) => s.user?.id);
  const { channels, isLoading, fetchChannels } = useDMStore();
  const groups = useGroupDMStore((s) => s.groups);
  const [query, setQuery] = useState('');
  const [failed, setFailed] = useState(false);
  const [menu, setMenu] = useState<{ item: Item; open: boolean }>();

  const load = useCallback(async () => setFailed(!(await fetchChannels())), [fetchChannels]);
  useEffect(() => void load(), [load]);

  const wanted = query.trim().toLocaleLowerCase();
  const people = channels.filter((dm) => !isNotes(dm, me));
  const requests = people.filter((dm) => dm.status === 'pending' && dm.initiated_by !== me);
  const talks = [
    ...people.filter((dm) => dm.status !== 'pending'),
    ...people.filter((dm) => dm.status === 'pending' && dm.initiated_by === me),
  ];
  const items: Item[] = [
    ...groups
      .filter((group) => group.name.toLocaleLowerCase().includes(wanted))
      .map((group) => ({ group })),
    ...talks.filter((dm) => matches(dm.other_user, wanted)).map((dm) => ({ dm })),
  ];
  const hold = (item: Item) => setMenu({ item, open: true });

  return (
    <TabScreen
      title={t('messages')}
      actions={
        <>
          <IconButton
            icon="friends"
            label={t('friends')}
            onPress={() => navigation.navigate('Friends')}
            testID="open-friends"
          />
          <IconButton
            icon="plus"
            label={t('newConversation')}
            onPress={() => navigation.navigate('NewConversation')}
            testID="new-conversation"
          />
        </>
      }
    >
      <View style={styles.search}>
        <Field
          label={t('searchConversations')}
          value={query}
          onChangeText={setQuery}
          autoCapitalize="none"
          autoCorrect={false}
          testID="conversation-search"
        />
      </View>
      <FlatList
        data={items}
        keyExtractor={(item) => item.group?.id ?? item.dm!.id}
        keyboardShouldPersistTaps="handled"
        ListHeaderComponent={
          <>
            <Notes />
            {requests.length > 0 && (
              <Row
                title={t('dm:messageRequests')}
                icon="inbox"
                end={<Badge count={requests.length} />}
                onPress={() =>
                  useUIStore
                    .getState()
                    .navigate({ type: 'inbox', channelId: 'inbox', label: t('shellInbox') })
                }
                testID="message-requests"
              />
            )}
            {failed && channels.length > 0 && (
              <ListState loading={false} error={t('somethingWentWrong')} empty="" onRetry={load} />
            )}
          </>
        }
        ListEmptyComponent={
          <>
            <ListState
              loading={isLoading && channels.length === 0}
              error={failed && channels.length === 0 && t('somethingWentWrong')}
              empty={wanted ? t('noResults') : t('noConversationsYet')}
              onRetry={load}
            />
            {!wanted && !failed && !isLoading && (
              <Button
                title={t('findFriends')}
                kind="plain"
                onPress={() => navigation.navigate('Friends')}
                testID="find-friends"
              />
            )}
          </>
        }
        renderItem={({ item }) =>
          item.group ? (
            <GroupRow group={item.group} onHold={() => hold(item)} />
          ) : (
            <DmRow dm={item.dm!} onHold={() => hold(item)} />
          )
        }
      />
      <ItemMenu
        item={menu?.item}
        open={!!menu?.open}
        onClose={() => setMenu((now) => now && { ...now, open: false })}
      />
    </TabScreen>
  );
}

function Notes() {
  const { t } = useTranslation('dm');
  const me = useAuthStore((s) => s.user?.id);
  const known = useDMStore((s) => s.channels.find((dm) => isNotes(dm, me))?.id);
  const open = async () => {
    const id = known ?? (await useDMStore.getState().ensureSelfChannel());
    if (id) useUIStore.getState().openTab(id, 'dm', t('myNotes'));
    else toastError(t('common:dmOpenFailed'));
  };
  return (
    <Row
      title={t('myNotes')}
      detail={t('myNotesHint')}
      icon="edit"
      onPress={() => void open()}
      testID="my-notes"
    />
  );
}

function DmRow({ dm, onHold }: { dm: DMChannelWithUser; onHold: () => void }) {
  const styles = useStyles();
  const theme = useTheme();
  const { t } = useTranslation('dm');
  const status = useStatus(dm);
  const unread = useDMStore((s) => s.dmUnreadCounts[dm.id] ?? 0);
  const name = memberName(dm.other_user);
  const worn = useUserCosmetics(dm.other_user.id, null);
  return (
    <View style={dm.is_muted && styles.quiet}>
      <Row
        title={name}
        detail={dm.status === 'pending' ? t('dmRequestWaiting') : undefined}
        start={
          <>
            {dm.status === 'accepted' && <Nameplate item={worn.nameplate} />}
            <View>
              <FramedAvatar
                name={name}
                url={dm.other_user.avatar_url}
                size={40}
                frame={worn.avatar_frame}
              />
              {!!status && (
                <View style={styles.dot}>
                  <StatusDot status={status} />
                </View>
              )}
            </View>
          </>
        }
        end={
          <View style={styles.end}>
            {dm.is_pinned && <Icon name="pin" size={16} color={theme.muted} />}
            {dm.is_muted && <Icon name="speakerMuted" size={16} color={theme.muted} />}
            <Badge count={unread} />
          </View>
        }
        onPress={() => openDmPage(dm)}
        onLongPress={onHold}
        testID={`dm-${dm.id}`}
      />
    </View>
  );
}

function GroupRow({ group, onHold }: { group: GroupDM; onHold: () => void }) {
  const styles = useStyles();
  const theme = useTheme();
  const { t } = useTranslation('common');
  return (
    <View style={group.is_muted && styles.quiet}>
      <Row
        title={group.name}
        detail={t('memberCount', { count: group.members.length })}
        start={<Avatar name={group.name} url={group.icon_url} size={40} square />}
        end={
          <View style={styles.end}>
            {group.is_muted && <Icon name="speakerMuted" size={16} color={theme.muted} />}
            <Badge count={group.unread_count} />
          </View>
        }
        onPress={() => useUIStore.getState().openTab(group.id, 'group-dm', group.name)}
        onLongPress={onHold}
        testID={`group-${group.id}`}
      />
    </View>
  );
}

/** Follows the conversation it was opened for, whatever happens to it meanwhile. */
function ItemMenu({
  item,
  open,
  onClose,
}: {
  item: Item | undefined;
  open: boolean;
  onClose: () => void;
}) {
  const dm = useDMStore((s) => s.channels.find((other) => other.id === item?.dm?.id)) ?? item?.dm;
  const group = useGroupDMStore((s) => s.groups.find((other) => other.id === item?.group?.id));
  const { items, sheets } = useDmActions(dm);
  const groupItems = useGroupActions(group);
  return (
    <>
      <Menu
        title={dm ? dmName(dm) : group?.name}
        items={dm ? items : groupItems}
        open={open && !!(dm || group)}
        onClose={onClose}
      />
      {sheets}
    </>
  );
}

const useStyles = themed(() => ({
  search: { paddingHorizontal: space[4], paddingBottom: space[2] },
  quiet: { opacity: 0.6 },
  dot: { position: 'absolute', right: -2, bottom: -2 },
  end: { flexDirection: 'row', alignItems: 'center', gap: space[2] },
}));
