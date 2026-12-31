import { useCallback, useEffect, useState } from 'react';
import { FlatList } from 'react-native';
import type { NativeStackScreenProps } from '@react-navigation/native-stack';
import { useTranslation } from 'react-i18next';
import { useChannelPermissions } from '../../../client/src/hooks/useChannelPermissions';
import { usePinStore } from '../../../client/src/stores/pinStore';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { Permissions } from '../../../client/src/utils/permissions';
import type { Routes } from '../routes';
import { IconButton } from '../ui/controls';
import { ListState } from '../ui/ListState';
import { FoundMessage } from './FoundMessage';
import { useOpenAtMessage } from '../../../client/src/hooks/useOpenAtMessage';

export function PinsScreen({ route }: NativeStackScreenProps<Routes, 'Pins'>) {
  const { serverId, channelId } = route.params;
  const { t } = useTranslation(['chat', 'common']);
  const pins = usePinStore((s) => s.pins[channelId]);
  const [loading, setLoading] = useState(true);
  const { openAtMessage } = useOpenAtMessage();
  const { authorizationResolved, hasChannelPerm } = useChannelPermissions(channelId, serverId);
  const canUnpin = authorizationResolved && hasChannelPerm(Permissions.ManageMessages);

  const load = useCallback(async () => {
    setLoading(true);
    await usePinStore.getState().fetchPins(channelId, serverId);
    setLoading(false);
  }, [channelId, serverId]);
  useEffect(() => void load(), [load]);
  const unpin = async (messageId: string) => {
    const done = await usePinStore.getState().unpin(channelId, messageId, serverId);
    if (!done) useToastStore.getState().addToast('error', t('common:somethingWentWrong'));
  };

  return (
    <FlatList
      data={pins ?? []}
      keyExtractor={(pin) => pin.id}
      onRefresh={() => void load()}
      refreshing={loading && !!pins?.length}
      ListEmptyComponent={
        <ListState
          loading={loading}
          // The store keeps no list where the request failed.
          error={!pins && t('common:somethingWentWrong')}
          empty={t('chat:noPinnedMessages')}
          onRetry={() => void load()}
        />
      }
      renderItem={({ item }) => (
        <FoundMessage
          message={{ ...item.message, id: item.message_id }}
          onPress={() => void openAtMessage(serverId, channelId, item.message_id)}
          end={
            canUnpin && (
              <IconButton
                icon="close"
                label={t('chat:unpinMessage')}
                onPress={() => void unpin(item.message_id)}
                testID={`unpin-${item.message_id}`}
              />
            )
          }
        />
      )}
    />
  );
}
