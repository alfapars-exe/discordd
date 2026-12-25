import { useState, type ReactElement } from 'react';
import { FlatList, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { useTableFilter } from '../../../client/src/hooks/useTableFilter';
import { useTableSort } from '../../../client/src/hooks/useTableSort';
import { ListState } from '../ui/ListState';
import { Button, Field } from '../ui/controls';
import { SelectRow } from '../ui/inputs';
import { space, themed } from '../ui/theme';

type SortValue = string | number | boolean | null | undefined;
export type Sort<T> = { key: string; title: string; of: (row: T) => SortValue };

const order = (a: SortValue, b: SortValue) => {
  if (a == null || b == null) return a == null ? (b == null ? 0 : -1) : 1;
  return typeof a === 'string' ? a.localeCompare(String(b)) : Number(a) - Number(b);
};

type Props<T> = {
  /** Undefined until the first answer. */
  rows: T[] | undefined;
  loading: boolean;
  error: string | false;
  empty: string;
  noResults: string;
  onReload: () => void;
  /** Given while the server has older rows than these. */
  onMore?: () => void;
  searchHint: string;
  /** The words a search looks through. */
  words: (row: T) => (string | null)[];
  sorts: Sort<T>[];
  /** Newest or biggest first. */
  sortDown?: boolean;
  /** More filters, above the rows. */
  filters?: ReactElement;
  renderRow: (row: T) => ReactElement;
};

/** What the web shows as a table: rows to search, sort and open. */
export function AdminList<T extends { id: string }>({
  rows = [],
  loading,
  error,
  empty,
  noResults,
  onReload,
  onMore,
  searchHint,
  words,
  sorts,
  sortDown,
  filters,
  renderRow,
}: Props<T>) {
  const styles = useStyles();
  const { t } = useTranslation('phone');
  const [query, setQuery] = useState('');
  const found = useTableFilter(rows, query, (row, wanted) =>
    words(row).some((word) => word?.toLowerCase().includes(wanted)),
  );
  const { sortKey, sortDir, sortedRows, handleSort } = useTableSort(
    found,
    sorts.map(({ key }) => ({ key, sortable: true })),
    (a, b, key, dir) => {
      const { of } = sorts.find((sort) => sort.key === key)!;
      return dir === 'asc' ? order(of(a), of(b)) : order(of(b), of(a));
    },
    sorts[0]!.key,
    sortDown ? 'desc' : 'asc',
  );
  return (
    <FlatList
      data={sortedRows}
      keyExtractor={(row) => row.id}
      keyboardShouldPersistTaps="handled"
      ListHeaderComponent={
        <View>
          <View style={styles.search}>
            <Field
              label={t('common:search')}
              placeholder={searchHint}
              autoCapitalize="none"
              autoCorrect={false}
              value={query}
              onChangeText={setQuery}
              testID="admin-search"
            />
          </View>
          {filters}
          <View style={styles.sort}>
            <View style={styles.grow}>
              <SelectRow
                title={t('admin.sortBy')}
                value={sortKey}
                choices={sorts.map(({ key, title }) => ({ value: key, title }))}
                onChange={(key) => key !== sortKey && handleSort(key)}
                testID="admin-sort"
              />
            </View>
            <Button
              title={t(sortDir === 'asc' ? 'admin.ascending' : 'admin.descending')}
              kind="plain"
              onPress={() => handleSort(sortKey)}
              testID="admin-sort-direction"
            />
          </View>
        </View>
      }
      ListEmptyComponent={
        <ListState
          loading={loading}
          error={error}
          empty={rows.length > 0 ? noResults : empty}
          onRetry={onReload}
        />
      }
      ListFooterComponent={
        onMore &&
        (error ? (
          sortedRows.length > 0 && (
            <ListState loading={false} error={error} empty={empty} onRetry={onReload} />
          )
        ) : (
          <View style={styles.search}>
            <Button
              title={t('common:showMore')}
              kind="plain"
              busy={loading}
              onPress={onMore}
              testID="admin-more"
            />
          </View>
        ))
      }
      onRefresh={onReload}
      refreshing={loading && rows.length > 0}
      renderItem={({ item }) => renderRow(item)}
    />
  );
}

const useStyles = themed(() => ({
  search: { padding: space[4], paddingBottom: space[2] },
  sort: { flexDirection: 'row', alignItems: 'center', paddingRight: space[4] },
  grow: { flex: 1 },
}));
