import { useEffect, useState } from 'react';
import { Pressable, Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { useMemberStore } from '../../../../client/src/stores/memberStore';
import { useSoundboardStore } from '../../../../client/src/stores/soundboardStore';
import { useVoiceStore } from '../../../../client/src/stores/voiceStore';
import type { SoundboardSound } from '../../../../client/src/types';
import { Permissions } from '../../../../client/src/utils/permissions';
import { usePermission } from '../../servers/shared';
import { Button, Field, IconButton } from '../../ui/controls';
import { Slider } from '../../ui/inputs';
import { ListState } from '../../ui/ListState';
import { Sheet } from '../../ui/Sheet';
import { radius, space, target, themed } from '../../ui/theme';
import { DEFAULT_EMOJI, Problem, SoundEditor } from './SoundEditor';

/** The sounds of the server whose voice room this person is in. */
export function SoundboardSheet({ open, onClose }: { open: boolean; onClose: () => void }) {
  const { t } = useTranslation('soundboard');
  return (
    <Sheet open={open} onClose={onClose} title={t('soundboard')}>
      {open && <Board />}
    </Sheet>
  );
}

function Board() {
  const { t } = useTranslation('soundboard');
  const styles = useStyles();
  const serverId = useVoiceStore((s) => s.currentVoiceServerId);
  const channelId = useVoiceStore((s) => s.currentVoiceChannelId);
  const joined = useVoiceStore((s) => s._joinGeneration);
  const fetchSounds = useSoundboardStore((s) => s.fetchSounds);
  useEffect(() => () => useSoundboardStore.getState().closePanel(), []);
  useEffect(() => {
    void fetchSounds();
    if (serverId) void useMemberStore.getState().fetchMembers(serverId);
  }, [fetchSounds, serverId, channelId, joined]);

  if (!serverId || !channelId) return <Text style={styles.empty}>{t('mustBeInVoice')}</Text>;
  return <Sounds key={`${serverId}:${channelId}:${joined}`} serverId={serverId} />;
}

function Sounds({ serverId }: { serverId: string }) {
  const { t } = useTranslation('soundboard');
  const styles = useStyles();
  const { sounds, isLoading, playingSound, error, volume, muted } = useSoundboardStore();
  const { playSound, fetchSounds, setVolume, toggleMuted, handleSoundCreate, handleSoundUpdate } =
    useSoundboardStore.getState();
  const canPlay = !!usePermission(serverId, Permissions.UseSoundboard);
  const canManage = !!usePermission(serverId, Permissions.ManageSoundboard);
  const [search, setSearch] = useState('');
  const [editing, setEditing] = useState<SoundboardSound | 'new'>();

  if (editing && canManage) {
    const old = editing === 'new' ? undefined : editing;
    return (
      <SoundEditor
        serverId={serverId}
        sound={old}
        onClose={() => setEditing(undefined)}
        onSaved={old ? handleSoundUpdate : handleSoundCreate}
        onDeleted={(id) =>
          useSoundboardStore.getState().handleSoundDelete({ id, server_id: serverId })
        }
      />
    );
  }
  const wanted = search.trim().toLowerCase();
  const found = sounds.filter(({ name }) => name.toLowerCase().includes(wanted));
  const change = (level: number) => {
    if (muted && level > 0) toggleMuted();
    setVolume(level / 100);
  };
  return (
    <>
      <View style={styles.volume}>
        <IconButton
          icon={muted ? 'speakerOff' : 'speaker'}
          label={t(muted ? 'unmute' : 'mute')}
          selected={muted}
          onPress={toggleMuted}
          testID="soundboard-mute"
        />
        <View style={styles.grow}>
          <Slider
            title={t('soundboard')}
            value={muted ? 0 : Math.round(volume * 100)}
            min={0}
            max={100}
            step={5}
            show={(level) => `${level}%`}
            onDone={change}
            testID="soundboard-volume"
          />
        </View>
      </View>
      <View style={styles.form}>
        {!!error && (error !== 'loadFailed' || found.length > 0) && <Problem>{t(error)}</Problem>}
        {sounds.length > 3 && (
          <Field
            label={t('search')}
            value={search}
            onChangeText={setSearch}
            testID="soundboard-search"
          />
        )}
        {canManage && (
          <Button
            title={t('addSound')}
            kind="plain"
            onPress={() => setEditing('new')}
            testID="soundboard-add"
          />
        )}
      </View>
      {!found.length && (
        <ListState
          loading={isLoading}
          error={error === 'loadFailed' && t('loadFailed')}
          empty={sounds.length ? t('noResults') : `${t('noSounds')}\n${t('noSoundsDesc')}`}
          onRetry={() => void fetchSounds()}
        />
      )}
      <View style={styles.grid}>
        {found.map((sound) => {
          const playing = playingSound?.soundId === sound.id;
          return (
            <View key={sound.id} style={[styles.tile, playing && styles.playing]}>
              <Pressable
                accessibilityRole="button"
                accessibilityLabel={
                  playing ? `${sound.name}, ${playingSound.username}` : sound.name
                }
                accessibilityState={{ disabled: !canPlay, selected: playing }}
                disabled={!canPlay}
                onPress={() => void playSound(sound.id)}
                style={[styles.play, !canPlay && styles.off]}
                testID={`sound-${sound.id}`}
              >
                <Text style={styles.emoji}>{sound.emoji || DEFAULT_EMOJI}</Text>
                <View style={styles.grow}>
                  <Text numberOfLines={2} style={styles.name}>
                    {sound.name}
                  </Text>
                  {playing && (
                    <Text numberOfLines={1} style={styles.who} testID={`sound-playing-${sound.id}`}>
                      {playingSound.username}
                    </Text>
                  )}
                </View>
              </Pressable>
              {canManage && (
                <IconButton
                  icon="edit"
                  label={`${t('entrance:rename')}: ${sound.name}`}
                  onPress={() => setEditing(sound)}
                  testID={`sound-edit-${sound.id}`}
                />
              )}
            </View>
          );
        })}
      </View>
    </>
  );
}

const useStyles = themed((theme) => ({
  empty: { padding: space[5], color: theme.muted, textAlign: 'center', fontSize: 16 },
  volume: { flexDirection: 'row', alignItems: 'center', paddingLeft: space[2] },
  form: { paddingHorizontal: space[4], paddingVertical: space[2], gap: space[3] },
  grid: { flexDirection: 'row', flexWrap: 'wrap', paddingHorizontal: space[3], gap: space[2] },
  tile: {
    flexBasis: '46%',
    flexGrow: 1,
    flexDirection: 'row',
    alignItems: 'center',
    borderRadius: radius.control,
    borderWidth: 2,
    borderColor: 'transparent',
    backgroundColor: theme.field,
  },
  playing: { borderColor: theme.primary },
  play: {
    flex: 1,
    minHeight: target.touch,
    flexDirection: 'row',
    alignItems: 'center',
    gap: space[2],
    padding: space[2],
  },
  off: { opacity: 0.5 },
  emoji: { fontSize: 22 },
  grow: { flex: 1 },
  name: { color: theme.title, fontSize: 15 },
  who: { color: theme.primary, fontSize: 12 },
}));
