import { useCallback, useEffect } from 'react';
import { FlatList } from 'react-native';
import type { NativeStackScreenProps } from '@react-navigation/native-stack';
import { useTranslation } from 'react-i18next';
import { listPinnedGroupDMMessages, unpinGroupDMMessage } from '../../../client/src/api/groupDM';
import { decryptGroupDMMessages } from '../../../client/src/crypto/dmEncryption';
import { useE2EEStore } from '../../../client/src/stores/e2eeStore';
import type { GroupDMMessage } from '../../../client/src/types/groupDM';
import {
  captureGroupDMPinScope,
  GROUP_DM_PINS_CHANGED,
  type GroupDMPinsChangedDetail,
} from '../../../client/src/utils/groupDMPins';
import { useBusy } from '../people/actions';
import type { Routes } from '../routes';
import { IconButton } from '../ui/controls';
import { ListState } from '../ui/ListState';
import { useLoad } from '../ui/useLoad';
import { toastError } from './dms';
import { Found } from './Found';
import { GroupMissing } from './GroupDmScreen';
import { useGroup, useShowGroupMessage } from './groups';

async function loadPins(groupId: string) {
  const scope = captureGroupDMPinScope(groupId);
  if (!scope) return { success: false };
  const { owner: expectedUserId, isCurrent } = scope;
  const answer = await listPinnedGroupDMMessages(groupId, { expectedUserId, isCurrent });
  if (!answer.data?.messages || !isCurrent()) return { success: false };
  const own = answer.data.messages.filter((message) => message.group_id === groupId);
  return { success: true, data: await decryptGroupDMMessages(own, isCurrent) };
}

/** The pinned messages of a group. */
export function GroupPinsScreen({
  route,
  navigation,
}: NativeStackScreenProps<Routes, 'GroupPins'>) {
  const { t } = useTranslation(['chat', 'common']);
  const { channelId } = route.params;
  const group = useGroup(channelId);
  const keys = useE2EEStore((s) => s.initStatus);
  const { busy, run } = useBusy();
  const show = useShowGroupMessage(channelId);
  const epoch = group?.key_epoch;
  const { data, loading, failed, reload, change } = useLoad<GroupDMMessage[]>(
    // eslint-disable-next-line react-hooks/exhaustive-deps -- read again with new keys
    useCallback(() => loadPins(channelId), [channelId, epoch, keys]),
  );
  const title = t('pinnedMessages');
  useEffect(() => navigation.setOptions({ title }), [navigation, title]);
  useEffect(() => {
    const changed = (event: Event) => {
      const { detail } = event as CustomEvent<GroupDMPinsChangedDetail>;
      if (detail?.groupId === channelId) void reload();
    };
    window.addEventListener(GROUP_DM_PINS_CHANGED, changed);
    return () => window.removeEventListener(GROUP_DM_PINS_CHANGED, changed);
  }, [channelId, reload]);
  if (!group) return <GroupMissing />;

  const unpin = async (id: string) => {
    const scope = captureGroupDMPinScope(channelId);
    const answer =
      scope &&
      (await unpinGroupDMMessage(channelId, id, {
        expectedUserId: scope.owner,
        isCurrent: scope.isCurrent,
      }));
    if (answer?.data?.status === 'unpinned')
      change((now) => now.filter((message) => message.id !== id));
    else toastError(t('groupPinUpdateFailed'));
  };
  return (
    <FlatList
      data={data ?? []}
      keyExtractor={(message) => message.id}
      ListEmptyComponent={
        <ListState
          loading={loading}
          error={failed && t('groupPinsLoadFailed')}
          empty={t('noPinnedMessages')}
          onRetry={() => void reload()}
        />
      }
      renderItem={({ item }) => (
        <Found
          kind="group"
          channelId={channelId}
          message={item}
          writer={item.user ?? group.members.find(({ id }) => id === item.user_id)}
          onPress={() => void run(() => show(item.id))}
          end={
            <IconButton
              icon="close"
              label={t('unpinMessage')}
              disabled={busy}
              onPress={() => void run(() => unpin(item.id))}
              testID={`unpin-${item.id}`}
            />
          }
        />
      )}
    />
  );
}
