import { useEffect, useState } from 'react';
import { FlatList, View } from 'react-native';
import { useNavigation } from '@react-navigation/native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useTranslation } from 'react-i18next';
import { getAuthGeneration } from '../../../client/src/api/client';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useDMStore } from '../../../client/src/stores/dmStore';
import { useFriendStore } from '../../../client/src/stores/friendStore';
import { useGroupDMStore } from '../../../client/src/stores/groupDMStore';
import { useUIStore } from '../../../client/src/stores/uiStore';
import { useBusy } from '../people/actions';
import { matches, memberName } from '../people/names';
import { Avatar } from '../ui/Avatar';
import { Button, Field, Row } from '../ui/controls';
import { Icon } from '../ui/Icon';
import { Segments } from '../ui/inputs';
import { ListState } from '../ui/ListState';
import { space, themed, useTheme } from '../ui/theme';
import { toastError } from './dms';

/** Ten people at most, oneself among them. */
export const MOST_MEMBERS = 10;

/** Friends to write to, one or several. */
export function NewConversationScreen() {
  const styles = useStyles();
  const theme = useTheme();
  const { t } = useTranslation('common');
  const navigation = useNavigation();
  const insets = useSafeAreaInsets();
  const { busy, run } = useBusy();
  const me = useAuthStore((s) => s.user?.id);
  const mine = useFriendStore((s) => s.ownerId === me && s.authGeneration === getAuthGeneration());
  const { friends, friendsStatus, fetchFriends } = useFriendStore();
  const [mode, setMode] = useState<'direct' | 'group'>('direct');
  const [name, setName] = useState('');
  const [query, setQuery] = useState('');
  const [chosen, setChosen] = useState<string[]>([]);
  const title = t('newConversation');
  useEffect(() => navigation.setOptions({ title }), [navigation, title]);
  useEffect(() => void fetchFriends(), [fetchFriends]);

  /** The conversation takes the place of this page. */
  const open = (id: string, type: 'dm' | 'group-dm', label: string) => {
    if (!navigation.isFocused()) return;
    navigation.goBack();
    useUIStore.getState().openTab(id, type, label);
  };
  const write = async (userId: string, label: string) => {
    const id = await useDMStore.getState().createOrGetChannel(userId);
    if (id) open(id, 'dm', label);
    else toastError(t('dmOpenFailed'));
  };
  const create = async () => {
    const group = await useGroupDMStore.getState().create(name.trim(), chosen);
    if (group) open(group.id, 'group-dm', group.name);
    else toastError();
  };
  const toggle = (id: string) =>
    setChosen((now) => (now.includes(id) ? now.filter((other) => other !== id) : [...now, id]));
  const found = mine ? friends.filter((friend) => matches(friend, query)) : [];

  return (
    <View style={[styles.page, { paddingBottom: insets.bottom }]}>
      <Segments
        value={mode}
        choices={[
          { value: 'direct', title: t('directMessage') },
          { value: 'group', title: t('groupMessage') },
        ]}
        onChange={setMode}
        testID="conversation-kind"
      />
      <View style={styles.fields}>
        {mode === 'group' && (
          <Field
            label={t('groupName')}
            value={name}
            onChangeText={setName}
            maxLength={100}
            testID="group-name"
          />
        )}
        <Field
          label={t('friendSearchPlaceholder')}
          value={query}
          onChangeText={setQuery}
          autoCapitalize="none"
          autoCorrect={false}
          testID="friend-search"
        />
      </View>
      <FlatList
        data={found}
        keyExtractor={(friend) => friend.user_id}
        keyboardShouldPersistTaps="handled"
        style={styles.list}
        ListHeaderComponent={
          mode === 'group' ? (
            <Row
              title={t('chooseGroupMembers')}
              detail={`${chosen.length}/${MOST_MEMBERS - 1}`}
              icon="members"
            />
          ) : null
        }
        ListEmptyComponent={
          <ListState
            loading={!mine || friendsStatus === 'idle' || friendsStatus === 'loading'}
            error={friendsStatus === 'error' && t('somethingWentWrong')}
            empty={query ? t('noResults') : t('noFriendsHint')}
            onRetry={() => void fetchFriends()}
          />
        }
        renderItem={({ item: friend }) => {
          const label = memberName(friend);
          const picked = chosen.includes(friend.user_id);
          return (
            <Row
              title={label}
              detail={`@${friend.username}`}
              start={<Avatar name={label} url={friend.avatar_url} size={40} />}
              end={mode === 'group' && picked && <Icon name="check" color={theme.primary} />}
              selected={mode === 'group' ? picked : undefined}
              disabled={busy || (mode === 'group' && !picked && chosen.length >= MOST_MEMBERS - 1)}
              onPress={() =>
                mode === 'group'
                  ? toggle(friend.user_id)
                  : void run(() => write(friend.user_id, label))
              }
              testID={`choose-${friend.user_id}`}
            />
          );
        }}
      />
      <View style={styles.fields}>
        {mode === 'group' && (
          <Button
            title={t('createGroup')}
            busy={busy}
            disabled={!name.trim() || chosen.length === 0}
            onPress={() => void run(create)}
            testID="create-group"
          />
        )}
        <Button
          title={t('findFriends')}
          kind="plain"
          onPress={() => navigation.navigate('Friends')}
          testID="find-friends"
        />
      </View>
    </View>
  );
}

const useStyles = themed((theme) => ({
  page: { flex: 1, backgroundColor: theme.background },
  fields: { padding: space[4], gap: space[3] },
  list: { flex: 1 },
}));
