import { useEffect } from 'react';
import { ActivityIndicator } from 'react-native';
import type { NativeStackScreenProps } from '@react-navigation/native-stack';
import { useTranslation } from 'react-i18next';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useE2EEStore } from '../../../client/src/stores/e2eeStore';
import type { DMChannelWithUser } from '../../../client/src/types';
import { SearchPage } from '../chat/SearchScreen';
import { useSearch } from '../chat/useSearch';
import { useBusy } from '../people/actions';
import type { Routes } from '../routes';
import { ListState } from '../ui/ListState';
import { useTheme } from '../ui/theme';
import { useDm, useShowMessage } from './dms';
import { Found } from './Found';

/** Searches one conversation: on the server, or on this phone when it is encrypted. */
export function DmSearchScreen({ route, navigation }: NativeStackScreenProps<Routes, 'DmSearch'>) {
  const { t } = useTranslation(['chat', 'common']);
  const theme = useTheme();
  const dm = useDm(route.params.channelId);
  const keysReady = useE2EEStore((s) => s.initStatus === 'ready');
  const title = t('searchMessages');
  useEffect(() => navigation.setOptions({ title }), [navigation, title]);

  if (!dm) return <ListState loading={false} empty={t('common:dmOpenFailed')} />;
  if (dm.e2ee_enabled && !keysReady) return <ActivityIndicator color={theme.primary} />;
  return <Search dm={dm} />;
}

function Search({ dm }: { dm: DMChannelWithUser }) {
  const search = useSearch(null, dm.id, dm.e2ee_enabled);
  const me = useAuthStore((s) => s.user);
  const show = useShowMessage(dm.id);
  const { run } = useBusy();
  return (
    <SearchPage
      search={search}
      encrypted={dm.e2ee_enabled}
      renderHit={(hit) => (
        <Found
          kind="dm"
          channelId={dm.id}
          message={hit}
          writer={[me, dm.other_user].find((one) => one?.id === hit.user_id)}
          onPress={() => void run(() => show(hit.id))}
        />
      )}
    />
  );
}
