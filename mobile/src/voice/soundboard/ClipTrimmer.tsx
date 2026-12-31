import { Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { Button, IconButton } from '../../ui/controls';
import { Slider } from '../../ui/inputs';
import { space, themed } from '../../ui/theme';
import { GlyphButton } from '../music/glyphs';
import type { Clip } from './useClip';

/** The finest move, in milliseconds. */
const STEP = 100;

type Props = { clip: Clip; disabled?: boolean; onFile: (file: File) => void };

/** Chooses a sound file and cuts it; used for the soundboard and the entrance clips. */
export function ClipTrimmer({ clip, disabled, onFile }: Props) {
  const styles = useStyles();
  const { t } = useTranslation(['soundboard', 'entrance']);
  const { total, start, end, playing } = clip;
  const seconds = (ms: number) => t('entrance:seconds', { value: (ms / 1000).toFixed(1) });
  const kept = (bar: number) => {
    const at = ((bar + 0.5) / clip.bars.length) * total;
    return at >= start && at <= end;
  };

  return (
    <>
      <Button
        title={t(clip.file ? 'changeFile' : 'selectFile')}
        kind="plain"
        busy={clip.reading}
        disabled={disabled}
        onPress={async () => {
          const file = await clip.choose();
          if (file) onFile(file);
        }}
        testID="clip-choose"
      />
      {clip.problem === 'unreadable' && (
        <Text accessibilityRole="alert" style={styles.problem} testID="clip-unreadable">
          {t('readError')}
        </Text>
      )}
      {!!clip.file && (
        <View>
          <View style={styles.preview}>
            <GlyphButton
              glyph={playing ? 'stop' : 'play'}
              label={t(playing ? 'stop' : 'preview')}
              disabled={disabled}
              onPress={clip.togglePlay}
              testID="clip-play"
            />
            <View
              accessibilityElementsHidden
              importantForAccessibility="no-hide-descendants"
              style={styles.bars}
            >
              {clip.bars.map((height, bar) => (
                <View
                  key={bar}
                  style={[
                    styles.bar,
                    kept(bar) && styles.kept,
                    { height: `${Math.max(6, height * 100)}%` },
                  ]}
                />
              ))}
            </View>
            <Text style={styles.length} testID="clip-length">
              {seconds(end - start)}
            </Text>
          </View>
          {(['start', 'end'] as const).map((edge) => {
            const title = t(edge === 'start' ? 'trimStart' : 'trimEnd');
            return (
              <View key={edge} style={styles.edge}>
                <IconButton
                  icon="back"
                  label={`${title}: −${seconds(STEP)}`}
                  disabled={disabled}
                  onPress={() => clip.move(edge, clip[edge] - STEP)}
                  testID={`clip-${edge}-back`}
                />
                <View style={styles.grow}>
                  <Slider
                    title={title}
                    value={clip[edge]}
                    min={0}
                    max={total}
                    step={STEP}
                    show={seconds}
                    disabled={disabled}
                    onChange={(at) => clip.move(edge, at)}
                    onDone={(at) => clip.move(edge, at)}
                    testID={`clip-${edge}`}
                  />
                </View>
                <IconButton
                  icon="forward"
                  label={`${title}: +${seconds(STEP)}`}
                  disabled={disabled}
                  onPress={() => clip.move(edge, clip[edge] + STEP)}
                  testID={`clip-${edge}-forward`}
                />
              </View>
            );
          })}
        </View>
      )}
    </>
  );
}

const useStyles = themed((theme) => ({
  problem: { color: theme.danger },
  preview: { flexDirection: 'row', alignItems: 'center', gap: space[2] },
  bars: { flex: 1, height: 56, flexDirection: 'row', alignItems: 'center', gap: 1 },
  bar: { flex: 1, borderRadius: 1, backgroundColor: theme.selected },
  kept: { backgroundColor: theme.primary },
  length: { color: theme.muted, fontVariant: ['tabular-nums'] },
  edge: { flexDirection: 'row', alignItems: 'center' },
  grow: { flex: 1 },
}));
