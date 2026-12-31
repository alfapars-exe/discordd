import { useRef, useState } from 'react';
import { View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { playMusic, searchMusic } from '../../../../client/src/api/music';
import { captureMusicScope } from '../../../../client/src/api/musicProtocol';
import i18n from '../../../../client/src/i18n';
import { useToastStore } from '../../../../client/src/stores/toastStore';
import type { MusicTrack } from '../../../../client/src/types/music';
import { showMusicRequestError } from '../../../../client/src/utils/musicRequestError';
import { Button, Field, IconButton, Row } from '../../ui/controls';
import { space, themed } from '../../ui/theme';
import { clock, type useMusic } from './useMusic';

const toast = (kind: 'success' | 'info' | 'error', text: string) =>
  useToastStore.getState().addToast(kind, text);

/** A playlist may hold videos that cannot be played. */
export function tellSkipped(data: unknown) {
  if ((data as { may_have_skipped_tracks?: boolean } | undefined)?.may_have_skipped_tracks) {
    toast('info', i18n.t('music:playlistItemsUnavailable'));
  }
}

type Props = { serverId: string; channelId: string; bot: ReturnType<typeof useMusic> };

/** One field: a link to a song or a playlist is played, anything else is searched for. */
export function AddMusic({ serverId, channelId, bot }: Props) {
  const styles = useStyles();
  const { t } = useTranslation('music');
  const [text, setText] = useState('');
  const [found, setFound] = useState<MusicTrack[]>([]);
  const [searching, setSearching] = useState(false);
  const search = useRef(0);
  const wanted = text.trim();
  // What the server takes: a search is at most 100 characters, a link longer.
  const link = /^https?:\/\//i.test(wanted);
  const ready = !!wanted && (link || wanted.length <= 100) && !bot.busy;

  const type = (next: string) => {
    // Results belong to exactly what was asked for.
    search.current++;
    setSearching(false);
    setFound([]);
    setText(next);
  };

  const add = async (url: string) => {
    toast('info', t('addingTrack'));
    const done = await bot.change((s, c) => playMusic(s, c, url), 'play');
    if (!done) return false;
    const count = done.data?.added_tracks?.length ?? 0;
    if (count) toast('success', t('addedToQueue', { count }));
    else toast('error', t('playError'));
    tellSkipped(done.data);
    return count > 0;
  };

  const look = async () => {
    const mine = ++search.current;
    const scope = captureMusicScope(serverId, channelId);
    setSearching(true);
    const res = await searchMusic(serverId, channelId, wanted).catch(() => undefined);
    if (mine !== search.current) return;
    setSearching(false);
    if (!scope.current()) return;
    if (!res) toast('error', t('searchError'));
    else if (res.success) setFound(res.data?.results ?? []);
    else showMusicRequestError(res, 'play');
  };

  const submit = async () => {
    if (!ready || searching) return;
    if (!link) await look();
    else if (await add(wanted)) setText((now) => (now.trim() === wanted ? '' : now));
  };

  return (
    <>
      <View style={styles.form}>
        <Field
          label={t('songQuery')}
          placeholder={t('searchPlaceholder')}
          value={text}
          onChangeText={type}
          maxLength={2048}
          autoCapitalize="none"
          autoCorrect={false}
          returnKeyType="search"
          onSubmitEditing={() => void submit()}
          testID="music-query"
        />
        <Button
          title={t(link ? 'add' : 'search')}
          busy={searching || (link && bot.busy)}
          disabled={!ready}
          onPress={() => void submit()}
          testID="music-submit"
        />
      </View>
      {found.map((track) => (
        <Row
          key={track.video_id}
          title={track.title}
          detail={[track.duration_seconds > 0 && clock(track.duration_seconds), track.artist]
            .filter(Boolean)
            .join(' · ')}
          end={
            <IconButton
              icon="plus"
              label={`${t('add')}: ${track.title}`}
              disabled={bot.busy}
              onPress={() =>
                void add(track.url).then(
                  (done) =>
                    done &&
                    setFound((all) => all.filter(({ video_id }) => video_id !== track.video_id)),
                )
              }
              testID={`music-add-${track.video_id}`}
            />
          }
        />
      ))}
    </>
  );
}

const useStyles = themed(() => ({ form: { padding: space[4], gap: space[2] } }));
