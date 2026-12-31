import { useEffect, useState } from 'react';
import { FlatList, KeyboardAvoidingView, Platform, Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { useOpenAtMessage } from '../../../client/src/hooks/useOpenAtMessage';
import { useSavedStore } from '../../../client/src/stores/savedStore';
import type { SavedMessage } from '../../../client/src/types';
import { formatRelativePast } from '../../../client/src/utils/dateFormat';
import { Avatar } from '../ui/Avatar';
import { Button, Field } from '../ui/controls';
import { space, themed } from '../ui/theme';
import { ListState } from '../ui/ListState';
import { Preview } from './Preview';

export function SavedMessages() {
  const styles = useStyles();
  const { t } = useTranslation('saved');
  const items = useSavedStore((s) => s.items);
  const hasMore = useSavedStore((s) => s.hasMore);
  const loading = useSavedStore((s) => s.isLoading);
  const failed = useSavedStore((s) => s.loadError);
  const fetchInitial = useSavedStore((s) => s.fetchInitial);
  const fetchMore = useSavedStore((s) => s.fetchMore);
  useEffect(() => void fetchInitial(), [fetchInitial]);

  return (
    <KeyboardAvoidingView
      behavior={Platform.OS === 'ios' ? 'padding' : 'height'}
      keyboardVerticalOffset={96}
      style={styles.fill}
    >
      <FlatList
        data={items}
        keyExtractor={(item) => item.id}
        keyboardShouldPersistTaps="handled"
        ListEmptyComponent={
          <ListState
            loading={loading}
            error={failed && t('loadError')}
            empty={t('empty')}
            onRetry={() => void fetchInitial()}
          />
        }
        ListFooterComponent={
          hasMore ? (
            <View style={styles.more}>
              <Button
                title={t('inbox:loadMore')}
                kind="plain"
                busy={loading}
                onPress={() => void fetchMore()}
                testID="saved-more"
              />
            </View>
          ) : null
        }
        onRefresh={() => void fetchInitial()}
        refreshing={loading && items.length > 0}
        renderItem={({ item }) => <Saved item={item} />}
      />
    </KeyboardAvoidingView>
  );
}

function Saved({ item }: { item: SavedMessage }) {
  const styles = useStyles();
  const { t, i18n } = useTranslation('saved');
  const remove = useSavedStore((s) => s.remove);
  const setNote = useSavedStore((s) => s.setNote);
  const { openAtMessage, openAtDMMessage } = useOpenAtMessage();
  const [draft, setDraft] = useState(item.note ?? '');
  const { message, dm_message: direct } = item;
  const source = item.unavailable ? null : message ?? direct;

  const open = () => {
    if (message) {
      void openAtMessage(message.server_id, message.channel_id, message.id, message.channel_name);
    } else if (direct) void openAtDMMessage(direct.dm_channel_id, direct.id);
  };
  const keepNote = () => {
    const note = draft.trim();
    if (note !== (item.note ?? '')) void setNote(item.id, note);
  };

  const unsave = (
    <Button
      title={t('unsave')}
      kind="plain"
      onPress={() => void remove(item.id)}
      testID={`unsave-${item.id}`}
    />
  );
  if (!source) {
    return (
      <View style={styles.item}>
        <Text style={styles.muted}>{t(item.unavailable ? 'unavailable' : 'messageGone')}</Text>
        {unsave}
      </View>
    );
  }

  const name = source.author?.display_name || source.author?.username || '';
  const origin = message
    ? t('inChannel', { channel: message.channel_name, server: message.server_name })
    : t('inDM');
  const text = source.content || (source.encryption_version === 1 ? t('encrypted') : '');
  return (
    <View style={styles.item}>
      <View style={styles.head}>
        <Avatar name={name} url={source.author?.avatar_url} size={32} />
        <View style={styles.fill}>
          <Text numberOfLines={1} style={styles.name}>
            {name}
          </Text>
          <Text numberOfLines={1} style={styles.muted}>
            {`${origin} · ${formatRelativePast(source.created_at, i18n.language)}`}
          </Text>
        </View>
      </View>
      {!!text && (
        <Preview
          kind={message ? 'channel' : 'dm'}
          message={source}
          text={text}
          style={styles.text}
        />
      )}
      {source.attachment_count > 0 && (
        <Text style={styles.muted}>{t('attachments', { count: source.attachment_count })}</Text>
      )}
      <Field
        label={t('editNote')}
        placeholder={t('notePlaceholder')}
        value={draft}
        onChangeText={setDraft}
        onBlur={keepNote}
        multiline
        testID={`note-${item.id}`}
      />
      <View style={styles.actions}>
        <Button title={t('jump')} onPress={open} testID={`saved-open-${item.id}`} />
        {unsave}
      </View>
    </View>
  );
}

const useStyles = themed((theme) => ({
  fill: { flex: 1 },
  more: { padding: space[4] },
  item: {
    padding: space[4],
    gap: space[2],
    borderBottomWidth: 1,
    borderBottomColor: theme.border,
  },
  head: { flexDirection: 'row', alignItems: 'center', gap: space[2] },
  name: { color: theme.title, fontSize: 16, fontWeight: '700' },
  text: { color: theme.text, fontSize: 16 },
  muted: { color: theme.muted, fontSize: 13 },
  actions: { flexDirection: 'row', flexWrap: 'wrap', gap: space[2] },
}));
