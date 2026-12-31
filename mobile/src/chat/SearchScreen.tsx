import type { ReactElement, ReactNode } from 'react';
import { ActivityIndicator, FlatList, Text, View } from 'react-native';
import type { NativeStackScreenProps } from '@react-navigation/native-stack';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useTranslation } from 'react-i18next';
import { useE2EEStore } from '../../../client/src/stores/e2eeStore';
import { useServerStore } from '../../../client/src/stores/serverStore';
import type { Routes } from '../routes';
import { Button, Field } from '../ui/controls';
import { ListState } from '../ui/ListState';
import { space, themed, useTheme } from '../ui/theme';
import { FoundMessage } from './FoundMessage';
import { PAGE, useSearch, type Hit } from './useSearch';
import { useOpenAtMessage } from '../../../client/src/hooks/useOpenAtMessage';

export function SearchScreen({ route }: NativeStackScreenProps<Routes, 'Search'>) {
  const { serverId } = route.params;
  // Which way to search depends on the server, so it has to be known first.
  const server = useServerStore((s) =>
    s.activeServer?.id === serverId ? s.activeServer : undefined,
  );
  const keysReady = useE2EEStore((s) => s.initStatus === 'ready');
  const theme = useTheme();
  if (!server || (server.e2ee_enabled && !keysReady))
    return <ActivityIndicator color={theme.primary} />;
  return <Search {...route.params} encrypted={server.e2ee_enabled} />;
}

function Search(props: { serverId: string; channelId: string; encrypted: boolean }) {
  const { serverId, channelId, encrypted } = props;
  const { openAtMessage } = useOpenAtMessage();
  const search = useSearch(serverId, channelId, encrypted);

  const open = async (id: string) => {
    // A message that is gone has been reported; its row goes too.
    if (!(await openAtMessage(serverId, channelId, id))) search.drop(id);
  };
  return (
    <SearchPage
      search={search}
      encrypted={encrypted}
      renderHit={(hit) => <FoundMessage message={hit} onPress={() => void open(hit.id)} />}
    />
  );
}

/** Where to write what is looked for, and what was found. */
export function SearchPage(props: {
  search: ReturnType<typeof useSearch>;
  encrypted: boolean;
  renderHit: (hit: Hit) => ReactElement;
  /** Follows the results, once something is looked for. */
  more?: ReactNode;
}) {
  const { search, encrypted, renderHit, more } = props;
  const insets = useSafeAreaInsets();
  const styles = useStyles();
  const { t } = useTranslation(['chat', 'e2ee']);
  const { found, page, searching } = search;
  const total = found?.total_count ?? 0;
  return (
    <View style={styles.fill}>
      <View style={styles.top}>
        <Field
          label={t('searchMessages')}
          placeholder={t('searchPlaceholder')}
          value={search.query}
          onChangeText={search.setQuery}
          autoFocus
          returnKeyType="search"
          testID="search"
        />
        {encrypted && <Text style={styles.muted}>{t('e2ee:clientSearchNote')}</Text>}
        {!!found && <Text style={styles.muted}>{t('searchResultCount', { count: total })}</Text>}
      </View>
      <FlatList
        data={found?.messages ?? []}
        keyExtractor={(message) => message.id}
        keyboardShouldPersistTaps="handled"
        contentContainerStyle={{ paddingBottom: insets.bottom }}
        ListEmptyComponent={
          <ListState
            loading={searching}
            error={search.failed && t('searchFailed')}
            empty={t(found ? 'noSearchResults' : 'searchHint')}
            onRetry={search.failed ? search.retry : undefined}
          />
        }
        ListFooterComponent={
          <>
            {total > PAGE && (
              <View style={styles.pages}>
                <Button
                  kind="plain"
                  title={t('searchPrev')}
                  disabled={!page || searching}
                  onPress={() => search.setPage(page - 1)}
                  testID="search-previous"
                />
                <Button
                  kind="plain"
                  title={t('searchNext')}
                  disabled={(page + 1) * PAGE >= total || searching}
                  onPress={() => search.setPage(page + 1)}
                  testID="search-next"
                />
              </View>
            )}
            {!!search.query.trim() && more}
          </>
        }
        renderItem={({ item }) => renderHit(item)}
      />
    </View>
  );
}

const useStyles = themed((theme) => ({
  fill: { flex: 1, backgroundColor: theme.surface },
  top: { padding: space[4], gap: space[2] },
  muted: { color: theme.muted, fontSize: 13 },
  pages: { flexDirection: 'row', justifyContent: 'space-between', padding: space[4] },
}));
