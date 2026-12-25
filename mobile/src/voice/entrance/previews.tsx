import { useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { getEntranceListenerPrefs } from '../../../../client/src/hooks/useEntranceListenerPrefs';
import { useToastStore } from '../../../../client/src/stores/toastStore';
import { useVoiceStore } from '../../../../client/src/stores/voiceStore';
import type { EntrancePreset, EntranceSound } from '../../../../client/src/types/entrance';
import { playEntrancePreset } from '../../../../client/src/utils/entrancePreset';
import { GlyphButton } from '../music/glyphs';
import '../soundboard/audioElement';

/** As loud as this person hears the others; the usual loudness when that is off. */
export function previewVolume() {
  const wanted = getEntranceListenerPrefs().volume || 70;
  return Math.min(1, (wanted / 100) * (useVoiceStore.getState().masterVolume / 100));
}

/** Plays one of the person's own clips. */
export function ClipPreview({ clip }: { clip: EntranceSound }) {
  const { t } = useTranslation('soundboard');
  const start = (ended: () => void) => {
    const audio = new Audio(clip.url);
    let stopped = false;
    audio.volume = previewVolume();
    audio.addEventListener('ended', ended);
    audio.play().catch(() => {
      if (stopped) return;
      ended();
      useToastStore.getState().addToast('error', t('playbackFailed'));
    });
    return () => {
      stopped = true;
      audio.pause();
    };
  };
  return <PreviewButton start={start} name={clip.name} testID={`clip-preview-${clip.id}`} />;
}

/** Plays a ready-made sound as it is being set. */
export function PresetPreview({ preset, testID }: { preset: EntrancePreset; testID: string }) {
  const start = (ended: () => void) => {
    const silence = playEntrancePreset(preset, preset.duration_ms, previewVolume());
    const timer = setTimeout(ended, preset.duration_ms + 50);
    return () => {
      clearTimeout(timer);
      silence();
    };
  };
  return <PreviewButton key={JSON.stringify(preset)} start={start} testID={testID} />;
}

type Props = {
  /** Begins to play and answers with the way to stop. */
  start: (ended: () => void) => () => void;
  name?: string;
  testID: string;
};

/** Stops the sound that is being tried; only one is at a time. */
let stopOther: (() => void) | undefined;

function PreviewButton({ start, name, testID }: Props) {
  const { t } = useTranslation('entrance');
  const [playing, setPlaying] = useState(false);
  const stop = useRef<() => void>(undefined);
  useEffect(() => () => stop.current?.(), []);

  const toggle = () => {
    if (stop.current) return stop.current();
    stopOther?.();
    const silence = start(() => stop.current?.());
    const end = () => {
      silence();
      stop.current = undefined;
      if (stopOther === end) stopOther = undefined;
      setPlaying(false);
    };
    stop.current = stopOther = end;
    setPlaying(true);
  };
  const label = t(playing ? 'stop' : 'preview');
  return (
    <GlyphButton
      glyph={playing ? 'stop' : 'play'}
      label={name ? `${label}: ${name}` : label}
      onPress={toggle}
      testID={testID}
    />
  );
}
