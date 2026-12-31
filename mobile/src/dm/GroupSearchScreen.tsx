import { useEffect, useState } from 'react';
import { ActivityIndicator } from 'react-native';
import type { NativeStackScreenProps } from '@react-navigation/native-stack';
import { useTranslation } from 'react-i18next';
import { groupCacheScope } from '../../../client/src/crypto/groupMessageCache';
import { useE2EEStore } from '../../../client/src/stores/e2eeStore';
import { useGroupDMStore } from '../../../client/src/stores/groupDMStore';
import type { GroupDM } from '../../../client/src/types/groupDM';
import { SearchPage } from '../chat/SearchScreen';
import { useSearch, type Hit } from '../chat/useSearch';
import { useBusy } from '../people/actions';
import type { Routes } from '../routes';
import { Button } from '../ui/controls';
import { useTheme } from '../ui/theme';
import { toastError } from './dms';
import { Found } from './Found';
import { GroupMissing } from './GroupDmScreen';
import { readAllMessages, useGroup, useShowGroupMessage } from './groups';

/** Searches a group on this phone: the server cannot read it, and is not told the words. */
export function GroupSearchScreen({
  route,
  navigation,
}: NativeStackScreenProps<Routes, 'GroupSearch'>) {
  const { t } = useTranslation('chat');
  const theme = useTheme();
  const group = useGroup(route.params.channelId);
  const keysReady = useE2EEStore((s) => s.initStatus === 'ready');
  const title = t('searchMessages');
  useEffect(() => navigation.setOptions({ title }), [navigation, title]);

  if (!group) return <GroupMissing />;
  if (!keysReady) return <ActivityIndicator color={theme.primary} />;
  return <Search group={group} />;
}

function Search({ group }: { group: GroupDM }) {
  const { t } = useTranslation('phone');
  const search = useSearch(null, groupCacheScope(group.id), true);
  const messages = useGroupDMStore((s) => s.messages[group.id]);
  // Messages this phone has never loaded are not stored on it.
  const unread = useGroupDMStore(
    (s) => s.hasMoreByGroup[group.id] !== false || !!s.hasMoreAfterByGroup[group.id],
  );
  const [whole, setWhole] = useState(false);
  const show = useShowGroupMessage(group.id);
  const older = useBusy();
  const opening = useBusy();

  const readAll = async () => {
    if (!(await readAllMessages(group.id))) return toastError();
    setWhole(true);
    search.retry();
  };
  const writer = (hit: Hit) =>
    group.members.find(({ id }) => id === hit.user_id) ??
    messages?.find(({ id }) => id === hit.id)?.user;
  return (
    <SearchPage
      search={search}
      encrypted
      renderHit={(hit) => (
        <Found
          kind="group"
          channelId={group.id}
          message={hit}
          writer={writer(hit)}
          onPress={() => void opening.run(() => show(hit.id))}
        />
      )}
      more={
        unread && !whole ? (
          <Button
            title={t('dm.loadOlder')}
            kind="plain"
            busy={older.busy}
            onPress={() => void older.run(readAll)}
            testID="search-older"
          />
        ) : null
      }
    />
  );
}
