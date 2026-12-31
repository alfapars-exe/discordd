import { useEffect, useState } from 'react';
import { FlatList, View } from 'react-native';
import type { NativeStackScreenProps } from '@react-navigation/native-stack';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useTranslation } from 'react-i18next';
import { getAuthGeneration } from '../../../client/src/api/client';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useFriendStore } from '../../../client/src/stores/friendStore';
import { useGroupDMStore } from '../../../client/src/stores/groupDMStore';
import { useBusy } from '../people/actions';
import { matches, memberName } from '../people/names';
import type { Routes } from '../routes';
import { Avatar } from '../ui/Avatar';
import { Field, Row } from '../ui/controls';
import { ListState } from '../ui/ListState';
import { space, themed } from '../ui/theme';
import { toastError } from './dms';
import { GroupMissing } from './GroupDmScreen';
import { useGroup } from './groups';
import { MOST_MEMBERS } from './NewConversationScreen';

/** A friend to take into a group. */
export function GroupAddScreen({ route, navigation }: NativeStackScreenProps<Routes, 'GroupAdd'>) {
  const styles = useStyles();
  const { t } = useTranslation('common');
  const { channelId } = route.params;
  const insets = useSafeAreaInsets();
  const { busy, run } = useBusy();
  const group = useGroup(channelId);
  const me = useAuthStore((s) => s.user?.id);
  const current = useFriendStore(
    (s) => s.ownerId === me && s.authGeneration === getAuthGeneration(),
  );
  const { friends, friendsStatus, fetchFriends } = useFriendStore();
  const [query, setQuery] = useState('');
  const title = t('addMember');
  useEffect(() => navigation.setOptions({ title }), [navigation, title]);
  useEffect(() => void fetchFriends(), [fetchFriends]);
  if (!group) return <GroupMissing />;

  const full = group.members.length >= MOST_MEMBERS || group.owner_id !== me;
  const add = async (userId: string) => {
    if (!(await useGroupDMStore.getState().addMember(channelId, userId))) toastError();
    else if (navigation.isFocused()) navigation.goBack();
  };
  const others = current
    ? friends.filter(
        (friend) =>
          !group.members.some(({ id }) => id === friend.user_id) && matches(friend, query),
      )
    : [];
  return (
    <View style={styles.page}>
      <View style={styles.field}>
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
        data={others}
        keyExtractor={(friend) => friend.user_id}
        keyboardShouldPersistTaps="handled"
        contentContainerStyle={{ paddingBottom: insets.bottom }}
        ListEmptyComponent={
          <ListState
            loading={!current || friendsStatus === 'idle' || friendsStatus === 'loading'}
            error={friendsStatus === 'error' && t('somethingWentWrong')}
            empty={t('noResults')}
            onRetry={() => void fetchFriends()}
          />
        }
        renderItem={({ item: friend }) => (
          <Row
            title={memberName(friend)}
            detail={`@${friend.username}`}
            start={<Avatar name={memberName(friend)} url={friend.avatar_url} size={40} />}
            disabled={busy || full}
            onPress={() => void run(() => add(friend.user_id))}
            testID={`add-${friend.user_id}`}
          />
        )}
      />
    </View>
  );
}

const useStyles = themed((theme) => ({
  page: { flex: 1, backgroundColor: theme.background },
  field: { padding: space[4] },
}));
