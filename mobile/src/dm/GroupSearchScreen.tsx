import { useEffect, useMemo, useState } from 'react';
import { FlatList, Text, View } from 'react-native';
import type { NativeStackScreenProps } from '@react-navigation/native-stack';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useTranslation } from 'react-i18next';
import { useGroupDMStore } from '../../../client/src/stores/groupDMStore';
import type { GroupDMMessage } from '../../../client/src/types/groupDM';
import { useBusy } from '../people/actions';
import type { Routes } from '../routes';
import { Button, Field } from '../ui/controls';
import { ListState } from '../ui/ListState';
import { space, themed } from '../ui/theme';
import { toastError } from './dms';
import { Found } from './Found';
import { GroupMissing } from './GroupDmScreen';
import { readAllMessages, useGroup, useShowGroupMessage } from './groups';

const NONE: GroupDMMessage[] = [];

/** Searches a group on this phone: the server cannot read it, and is not told the words. */
export function GroupSearchScreen({
  route,
  navigation,
}: NativeStackScreenProps<Routes, 'GroupSearch'>) {
  const styles = useStyles();
  const { t } = useTranslation(['chat', 'phone']);
  const { channelId } = route.params;
  const insets = useSafeAreaInsets();
  const group = useGroup(channelId);
  const messages = useGroupDMStore((s) => s.messages[channelId]) ?? NONE;
  const show = useShowGroupMessage(channelId);
  const [query, setQuery] = useState('');
  const [whole, setWhole] = useState(false);
  const older = useBusy();
  const opening = useBusy();
  const title = t('searchMessages');
  useEffect(() => navigation.setOptions({ title }), [navigation, title]);
  const wanted = query.trim().toLocaleLowerCase();
  const found = useMemo(
    () =>
      wanted
        ? messages
            .filter((message) => message.content?.toLocaleLowerCase().includes(wanted))
            .reverse()
        : NONE,
    [messages, wanted],
  );
  if (!group) return <GroupMissing />;

  const readAll = async () => {
    if (await readAllMessages(channelId)) setWhole(true);
    else toastError();
  };
  return (
    <View style={styles.page}>
      <View style={styles.field}>
        <Field
          label={t('searchPlaceholder')}
          value={query}
          onChangeText={setQuery}
          autoFocus
          autoCapitalize="none"
          testID="message-search"
        />
      </View>
      <FlatList
        data={found}
        keyExtractor={(message) => message.id}
        keyboardShouldPersistTaps="handled"
        contentContainerStyle={{ paddingBottom: insets.bottom }}
        ListHeaderComponent={<Text style={styles.note}>{t('phone:dm.searchLoaded')}</Text>}
        ListEmptyComponent={
          <ListState loading={false} empty={t(wanted ? 'noSearchResults' : 'searchHint')} />
        }
        ListFooterComponent={
          wanted && !whole ? (
            <Button
              title={t('phone:dm.loadOlder')}
              kind="plain"
              busy={older.busy}
              onPress={() => void older.run(readAll)}
              testID="search-older"
            />
          ) : null
        }
        renderItem={({ item }) => (
          <Found
            kind="group"
            channelId={channelId}
            message={item}
            writer={item.user ?? group.members.find(({ id }) => id === item.user_id)}
            onPress={() => void opening.run(() => show(item.id))}
          />
        )}
      />
    </View>
  );
}

const useStyles = themed((theme) => ({
  page: { flex: 1, backgroundColor: theme.background },
  field: { padding: space[4] },
  note: { paddingHorizontal: space[4], paddingBottom: space[2], color: theme.muted, fontSize: 12 },
}));
