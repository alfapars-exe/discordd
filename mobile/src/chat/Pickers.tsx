import { useEffect, useMemo, useState } from 'react';
import { FlatList, Image, Pressable, Text, useWindowDimensions, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { searchGifs, trendingGifs, type GifResult } from '../../../client/src/api/gif';
import {
  useEmojiCatalog,
  type EmojiCatalogServer,
} from '../../../client/src/hooks/useEmojiCatalog';
import { useStickerCatalog } from '../../../client/src/hooks/useStickerCatalog';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { buildEmojiToken, toReactionKey } from '../../../client/src/utils/expressionTokens';
import {
  buildStickerToken,
  matchStickerQuery,
  stickerStaticUrl,
} from '../../../client/src/utils/stickerTokens';
import { KLIPY_REGEX } from '../../../client/src/utils/messagePatterns';
import { MAX_GIF_FAVORITES, useGifFavorites } from '../../../client/src/hooks/useGifFavorites';
import { assetSource } from '../client/assets';
import { Field, IconButton } from '../ui/controls';
import { Segments } from '../ui/inputs';
import { ListState } from '../ui/ListState';
import { radius, space, target, themed } from '../ui/theme';
import { linesOf, type Cell } from './emoji';
import { CustomEmoji } from './Expression';
import { countEmoji, frequentEmoji } from './frequentEmoji';
import { useLook } from './look';
import { Panel } from './Panel';

const QUICK = ['👍', '❤️', '😂', '😮', '😢', '🙏'];

/** Picks the reaction for a message. */
export function ReactionPicker({
  onPick,
  onClose,
}: {
  onPick: (key: string) => void;
  onClose: () => void;
}) {
  const styles = useStyles();
  const { t } = useTranslation('chat');
  const pick = (value: string) => {
    onClose();
    countEmoji(value);
    onPick(toReactionKey(value));
  };
  return (
    <Panel title={t('addReaction')} onClose={onClose} testID="reaction-picker">
      <View style={styles.row}>
        {QUICK.map((emoji) => (
          <Pressable
            key={emoji}
            accessibilityRole="button"
            accessibilityLabel={emoji}
            onPress={() => pick(emoji)}
            style={styles.cell}
            testID={`quick-${emoji}`}
          >
            <Text style={styles.emoji}>{emoji}</Text>
          </Pressable>
        ))}
      </View>
      <EmojiList onPick={pick} />
    </Panel>
  );
}

/** Picks an emoji for a place that shows plain text, where those of a server would stay a code. */
export function EmojiPicker({
  onPick,
  onClose,
}: {
  onPick: (emoji: string) => void;
  onClose: () => void;
}) {
  const { t } = useTranslation('chat');
  return (
    <Panel title={t('emoji')} onClose={onClose} testID="emoji-picker">
      <EmojiList
        plain
        onPick={(emoji) => {
          onClose();
          onPick(emoji);
        }}
      />
    </Panel>
  );
}

type Tab = 'emoji' | 'gif' | 'sticker';

/** Emoji go into the text; a GIF or a sticker is a message of its own. */
export function ExpressionPicker({
  onEmoji,
  onSend,
  onClose,
  textOnly,
}: {
  /** While a message is edited there is nothing to send. */
  textOnly: boolean;
  onEmoji: (value: string) => void;
  onSend: (text: string) => void;
  onClose: () => void;
}) {
  const styles = useStyles();
  const { t } = useTranslation(['chat', 'expressions']);
  const [tab, setTab] = useState<Tab>('emoji');
  const send = (text: string) => {
    onClose();
    onSend(text);
  };
  return (
    <Panel title={t('chat:emoji')} onClose={onClose} testID="expressions">
      {!textOnly && (
        <View style={styles.tabs}>
          <Segments
            value={tab}
            choices={[
              { value: 'emoji', title: t('chat:emoji') },
              { value: 'gif', title: t('chat:gif') },
              { value: 'sticker', title: t('expressions:stickers') },
            ]}
            onChange={setTab}
            testID="expression"
          />
        </View>
      )}
      {tab === 'emoji' && (
        <EmojiList
          onPick={(value) => {
            countEmoji(value);
            onEmoji(value);
          }}
        />
      )}
      {tab === 'gif' && <GifList onPick={send} />}
      {tab === 'sticker' && <StickerList onPick={send} />}
    </Panel>
  );
}

type EmojiListProps = {
  /** Without the emoji of the servers. */
  plain?: boolean;
  onPick: (value: string) => void;
};

const NONE: EmojiCatalogServer[] = [];

function EmojiList({ plain, onPick }: EmojiListProps) {
  const styles = useStyles();
  const { t } = useTranslation(['common', 'phone', 'chat']);
  const { width } = useWindowDimensions();
  const catalog = useEmojiCatalog(!plain);
  const servers = plain ? NONE : catalog.servers;
  const [query, setQuery] = useState('');
  const [skins, setSkins] = useState<string[]>();
  // Read once, so that nothing moves under the finger.
  const [frequent] = useState(frequentEmoji);
  const columns = Math.max(6, Math.floor((width - space[4] * 2) / target.touch));
  const lines = useMemo(
    () =>
      linesOf(
        servers,
        query,
        columns,
        (id) => t(id === 'frequent' ? 'chat:emojiFrequent' : `phone:chat.emoji.${id}`),
        frequent,
      ),
    [servers, query, columns, t, frequent],
  );
  const press = (cell: Cell) =>
    onPick('custom' in cell ? buildEmojiToken(cell.custom) : cell.native);
  return (
    <>
      <View style={styles.search}>
        <Field
          label={t('common:search')}
          value={query}
          onChangeText={setQuery}
          autoCapitalize="none"
          testID="emoji-search"
        />
      </View>
      {skins && (
        <View style={styles.row}>
          {skins.map((native) => (
            <Pressable
              key={native}
              accessibilityRole="button"
              accessibilityLabel={native}
              onPress={() => {
                setSkins(undefined);
                onPick(native);
              }}
              style={styles.cell}
            >
              <Text style={styles.emoji}>{native}</Text>
            </Pressable>
          ))}
        </View>
      )}
      <FlatList
        data={lines}
        keyExtractor={(line) => line.key}
        keyboardShouldPersistTaps="handled"
        ListEmptyComponent={<ListState loading={false} empty={t('common:noResults')} />}
        renderItem={({ item }) =>
          'title' in item ? (
            <Text accessibilityRole="header" style={styles.heading}>
              {item.title}
            </Text>
          ) : (
            <View style={styles.row}>
              {item.cells.map((cell) => (
                <Pressable
                  key={cell.key}
                  accessibilityRole="button"
                  accessibilityLabel={cell.name}
                  onPress={() => press(cell)}
                  // Holding one offers its skin tones.
                  onLongPress={() =>
                    'skins' in cell && cell.skins.length > 1 && setSkins(cell.skins)
                  }
                  style={styles.cell}
                  testID={`${item.key.startsWith('frequent-') ? 'frequent' : 'emoji'}-${
                    'custom' in cell ? cell.custom.name : cell.key
                  }`}
                >
                  {'custom' in cell ? (
                    <CustomEmoji emoji={cell.custom} size={30} still />
                  ) : (
                    <Text style={styles.emoji}>{cell.native}</Text>
                  )}
                </Pressable>
              ))}
            </View>
          )
        }
      />
    </>
  );
}

function GifList({ onPick }: { onPick: (url: string) => void }) {
  const styles = useStyles();
  const { t } = useTranslation(['chat', 'expressions']);
  const { still, autoplayGifs } = useLook();
  const { favorites, isFavorite, toggle } = useGifFavorites();
  const [query, setQuery] = useState('');
  const [starred, setStarred] = useState(false);
  const [round, setRound] = useState(0);
  const [found, setFound] = useState<{ gifs: GifResult[]; loading: boolean; failed: boolean }>({
    gifs: [],
    loading: true,
    failed: false,
  });

  useEffect(() => {
    let wanted = true;
    setFound((now) => ({ ...now, loading: true, failed: false }));
    const words = query.trim();
    const timer = setTimeout(
      () =>
        void (words ? searchGifs(words) : trendingGifs())
          .catch(() => undefined)
          .then((answer) => {
            if (!wanted) return;
            setFound({
              gifs: (answer?.data?.results ?? []).filter(({ url }) => KLIPY_REGEX.test(url)),
              loading: false,
              failed: !answer?.success,
            });
          }),
      words ? 300 : 0,
    );
    return () => {
      wanted = false;
      clearTimeout(timer);
    };
  }, [query, round]);

  const star = (gif: GifResult) => {
    if (toggle(gif) === 'full')
      useToastStore
        .getState()
        .addToast('warning', t('expressions:favoritesFull', { max: MAX_GIF_FAVORITES }));
  };
  const gifs = starred ? favorites : found.gifs;
  return (
    <>
      <View style={styles.searchLine}>
        <View style={styles.grow}>
          <Field
            label={t('chat:gifSearch')}
            value={query}
            onChangeText={(text) => {
              setQuery(text);
              setStarred(false);
            }}
            testID="gif-search"
          />
        </View>
        <IconButton
          icon="star"
          label={t('expressions:gifFavorites')}
          selected={starred}
          onPress={() => setStarred(!starred)}
          testID="gif-favorites"
        />
      </View>
      <FlatList
        data={gifs}
        numColumns={2}
        keyExtractor={(gif) => gif.id}
        keyboardShouldPersistTaps="handled"
        ListEmptyComponent={
          <ListState
            loading={!starred && found.loading}
            error={!starred && found.failed && t('chat:gifUnavailable')}
            empty={t(starred ? 'expressions:noFavorites' : 'chat:gifNoResults')}
            onRetry={() => setRound(round + 1)}
          />
        }
        renderItem={({ item }) => (
          <View style={styles.gif}>
            <Pressable
              accessibilityRole="imagebutton"
              accessibilityLabel={item.title || t('chat:gif')}
              onPress={() => onPick(item.url)}
              style={styles.grow}
              testID={`gif-${item.id}`}
            >
              {autoplayGifs && !still ? (
                <Image
                  accessibilityIgnoresInvertColors
                  source={{ uri: item.preview_url }}
                  style={styles.fill}
                  resizeMode="cover"
                />
              ) : (
                <Text style={styles.gifName}>{item.title || t('chat:gif')}</Text>
              )}
            </Pressable>
            <View style={styles.star}>
              <IconButton
                icon="star"
                label={t(
                  isFavorite(item.id) ? 'expressions:removeFavorite' : 'expressions:addFavorite',
                )}
                selected={isFavorite(item.id)}
                onPress={() => star(item)}
                testID={`gif-star-${item.id}`}
              />
            </View>
          </View>
        )}
      />
      {/* Klipy's terms ask for its name. */}
      <Text style={styles.powered}>Powered by KLIPY</Text>
    </>
  );
}

function StickerList({ onPick }: { onPick: (token: string) => void }) {
  const styles = useStyles();
  const { t } = useTranslation('expressions');
  const { servers, status } = useStickerCatalog(true);
  const [query, setQuery] = useState('');
  const groups = servers
    .map((server) => ({
      ...server,
      stickers: server.stickers.filter((one) => matchStickerQuery(one, query)),
    }))
    .filter((server) => server.stickers.length);
  return (
    <>
      <View style={styles.search}>
        <Field
          label={t('stickerSearch')}
          value={query}
          onChangeText={setQuery}
          testID="sticker-search"
        />
      </View>
      <FlatList
        data={groups}
        keyExtractor={(server) => server.id}
        keyboardShouldPersistTaps="handled"
        ListEmptyComponent={<ListState loading={status === 'loading'} empty={t('noStickers')} />}
        renderItem={({ item: server }) => (
          <>
            <Text accessibilityRole="header" style={styles.heading}>
              {server.name}
            </Text>
            <View style={styles.row}>
              {server.stickers.map((sticker) => (
                <Pressable
                  key={sticker.id}
                  accessibilityRole="imagebutton"
                  accessibilityLabel={t('stickerAlt', { name: sticker.display_name })}
                  onPress={() => onPick(buildStickerToken(sticker))}
                  testID={`pick-sticker-${sticker.name}`}
                >
                  <Image
                    accessibilityIgnoresInvertColors
                    source={assetSource(stickerStaticUrl(sticker.id))}
                    style={styles.sticker}
                    resizeMode="contain"
                  />
                </Pressable>
              ))}
            </View>
          </>
        )}
      />
    </>
  );
}

const useStyles = themed((theme) => ({
  tabs: { paddingHorizontal: space[4], paddingBottom: space[2] },
  search: { paddingHorizontal: space[4], paddingBottom: space[2] },
  searchLine: { flexDirection: 'row', alignItems: 'flex-end', paddingHorizontal: space[4] },
  grow: { flex: 1 },
  row: { flexDirection: 'row', flexWrap: 'wrap', paddingHorizontal: space[4] },
  cell: {
    width: target.touch,
    height: target.touch,
    alignItems: 'center',
    justifyContent: 'center',
  },
  emoji: { fontSize: 28, color: theme.title },
  heading: {
    paddingHorizontal: space[4],
    paddingTop: space[2],
    color: theme.muted,
    fontWeight: '700',
  },
  gif: {
    flex: 1,
    height: 130,
    margin: space[1],
    overflow: 'hidden',
    borderRadius: radius.control,
    backgroundColor: theme.field,
  },
  fill: { width: '100%', height: '100%' },
  gifName: { padding: space[3], color: theme.text },
  star: { position: 'absolute', top: 0, right: 0, backgroundColor: theme.raised },
  powered: { padding: space[2], color: theme.muted, fontSize: 12, textAlign: 'center' },
  sticker: { width: 96, height: 96, margin: space[1] },
}));
