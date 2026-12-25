import { useCallback, useEffect, useRef, useState } from 'react';
import { FlatList, Text, View } from 'react-native';
import type { NativeStackScreenProps } from '@react-navigation/native-stack';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useTranslation } from 'react-i18next';
import { searchDMMessages } from '../../../client/src/api/dm';
import { useDMStore } from '../../../client/src/stores/dmStore';
import type { DMMessage } from '../../../client/src/types';
import { useBusy } from '../people/actions';
import type { Routes } from '../routes';
import { Button, Field } from '../ui/controls';
import { ListState } from '../ui/ListState';
import { space, themed } from '../ui/theme';
import { useDm, useShowMessage } from './dms';
import { Found } from './Found';

const PAGE = 25;

/** Searches one conversation: on the server, or on this phone when it is encrypted. */
export function DmSearchScreen({ route, navigation }: NativeStackScreenProps<Routes, 'DmSearch'>) {
  const styles = useStyles();
  const { t } = useTranslation(['chat', 'common']);
  const { channelId } = route.params;
  const insets = useSafeAreaInsets();
  const dm = useDm(channelId);
  const [query, setQuery] = useState('');
  const title = t('searchMessages');
  useEffect(() => navigation.setOptions({ title }), [navigation, title]);
  const wanted = query.trim();

  return (
    <View style={[styles.page, { paddingBottom: insets.bottom }]}>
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
      {!dm ? (
        <ListState loading={false} empty={t('common:dmOpenFailed')} />
      ) : dm.e2ee_enabled ? (
        <OnPhone channelId={channelId} wanted={wanted} />
      ) : (
        <OnServer channelId={channelId} wanted={wanted} />
      )}
    </View>
  );
}

type Search = { channelId: string; wanted: string };

function OnServer({ channelId, wanted }: Search) {
  const styles = useStyles();
  const { t } = useTranslation('chat');
  const [found, setFound] = useState<{ messages: DMMessage[]; total: number }>();
  const [state, setState] = useState<'idle' | 'loading' | 'failed'>('idle');
  const latest = useRef(0);

  const search = useCallback(
    async (before: DMMessage[]) => {
      const mine = ++latest.current;
      setState('loading');
      const answer = await searchDMMessages(channelId, wanted, PAGE, before.length);
      if (mine !== latest.current) return;
      setState(answer.data ? 'idle' : 'failed');
      if (answer.data)
        setFound({
          messages: [...before, ...answer.data.messages],
          total: answer.data.total_count,
        });
    },
    [channelId, wanted],
  );
  useEffect(() => {
    const asked = latest;
    asked.current++;
    setFound(undefined);
    setState(wanted ? 'loading' : 'idle');
    const timer = wanted ? setTimeout(() => void search([]), 300) : undefined;
    return () => {
      asked.current++;
      clearTimeout(timer);
    };
  }, [wanted, search]);

  const messages = found?.messages ?? [];
  return (
    <Results
      channelId={channelId}
      messages={messages}
      header={
        !!found?.total && (
          <Text style={styles.note}>{t('searchResultCount', { count: found.total })}</Text>
        )
      }
      empty={
        <ListState
          loading={state === 'loading'}
          error={state === 'failed' && t('searchFailed')}
          empty={t(wanted ? 'noSearchResults' : 'searchHint')}
          onRetry={() => void search([])}
        />
      }
      onEnd={() => {
        if (found && messages.length < found.total && state !== 'loading') void search(messages);
      }}
    />
  );
}

/** The server cannot read these messages, and is not told what is looked for. */
function OnPhone({ channelId, wanted }: Search) {
  const styles = useStyles();
  const { t } = useTranslation(['chat', 'phone']);
  const { busy, run } = useBusy();
  const loaded = useDMStore((s) => s.messagesByChannel[channelId]);
  const more = useDMStore((s) => s.hasMoreByChannel[channelId]);
  const { fetchMessages, fetchOlderMessages } = useDMStore.getState();
  useEffect(() => void fetchMessages(channelId), [channelId, fetchMessages]);

  const lower = wanted.toLocaleLowerCase();
  const messages = wanted
    ? (loaded ?? [])
        .filter((message) => message.content?.toLocaleLowerCase().includes(lower))
        .reverse()
    : [];
  return (
    <Results
      channelId={channelId}
      messages={messages}
      header={<Text style={styles.note}>{t('phone:dm.searchLoaded')}</Text>}
      empty={<ListState loading={!loaded} empty={t(wanted ? 'noSearchResults' : 'searchHint')} />}
      footer={
        !!wanted &&
        more && (
          <Button
            title={t('phone:dm.loadOlder')}
            kind="plain"
            busy={busy}
            onPress={() => void run(() => fetchOlderMessages(channelId))}
            testID="search-older"
          />
        )
      }
    />
  );
}

function Results({
  channelId,
  messages,
  header,
  empty,
  footer,
  onEnd,
}: {
  channelId: string;
  messages: DMMessage[];
  header: React.ReactNode;
  empty: React.ReactElement;
  footer?: React.ReactNode;
  onEnd?: () => void;
}) {
  const show = useShowMessage(channelId);
  const { run } = useBusy();
  return (
    <FlatList
      data={messages}
      keyExtractor={(message) => message.id}
      keyboardShouldPersistTaps="handled"
      ListHeaderComponent={<>{header}</>}
      ListEmptyComponent={empty}
      ListFooterComponent={<>{footer}</>}
      onEndReached={onEnd}
      renderItem={({ item }) => (
        <Found message={item} writer={item.author} onPress={() => void run(() => show(item.id))} />
      )}
    />
  );
}

const useStyles = themed((theme) => ({
  page: { flex: 1, backgroundColor: theme.background },
  field: { padding: space[4] },
  note: { paddingHorizontal: space[4], paddingBottom: space[2], color: theme.muted, fontSize: 12 },
}));
