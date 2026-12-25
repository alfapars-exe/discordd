import { useCallback, useEffect } from 'react';
import { FlatList } from 'react-native';
import type { NativeStackScreenProps } from '@react-navigation/native-stack';
import { useTranslation } from 'react-i18next';
import { getDMPinnedMessages, unpinDMMessage } from '../../../client/src/api/dm';
import { useDMStore } from '../../../client/src/stores/dmStore';
import { useBusy } from '../people/actions';
import type { Routes } from '../routes';
import { IconButton } from '../ui/controls';
import { ListState } from '../ui/ListState';
import { useLoad } from '../ui/useLoad';
import { readable, toastError, useShowMessage } from './dms';
import { Found } from './Found';

/** The pinned messages of a direct conversation. */
export function DmPinsScreen({ route, navigation }: NativeStackScreenProps<Routes, 'DmPins'>) {
  const { t } = useTranslation(['chat', 'common']);
  const { channelId } = route.params;
  const { busy, run } = useBusy();
  const show = useShowMessage(channelId);
  const loaded = useDMStore((s) => s.messagesByChannel[channelId]);
  const { data, loading, failed, reload, change } = useLoad(
    useCallback(() => getDMPinnedMessages(channelId), [channelId]),
  );
  const title = t('pinnedMessages');
  useEffect(() => navigation.setOptions({ title }), [navigation, title]);

  const unpin = async (id: string) => {
    if ((await unpinDMMessage(id)).success) change((now) => now.filter((pin) => pin.id !== id));
    else toastError();
  };
  return (
    <FlatList
      data={data ?? []}
      keyExtractor={(pin) => pin.id}
      ListEmptyComponent={
        <ListState
          loading={loading}
          error={failed && t('common:somethingWentWrong')}
          empty={t('noPinnedMessages')}
          onRetry={() => void reload()}
        />
      }
      renderItem={({ item }) => (
        <Found
          kind="dm"
          channelId={channelId}
          message={readable(item, loaded)}
          writer={item.author}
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
