import { useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { saveFile } from '../client/files';
import { playClip, stopClip, useClip } from './clip';
import { Notice } from './Notice';

/** Says that this phone is recording, and offers what was recorded. */
export function ClipNotice() {
  const { t } = useTranslation(['voice', 'phone']);
  const { leftOut, clip } = useClip();
  if (leftOut !== undefined) {
    return (
      <Notice
        text={t('clipRecordingActive', { count: leftOut })}
        actions={[{ title: t('clipRecordingStop'), onPress: stopClip, testID: 'clip-stop' }]}
      />
    );
  }
  return clip ? <Clip key={clip.name} clip={clip} /> : null;
}

function Clip({ clip }: { clip: File }) {
  const { t } = useTranslation(['voice', 'phone']);
  const [playing, setPlaying] = useState(false);
  const stop = useRef<(() => void) | undefined>(undefined);
  useEffect(() => () => stop.current?.(), []);
  const toggle = () => {
    if (playing) return stop.current?.();
    setPlaying(true);
    stop.current = playClip(clip, () => setPlaying(false));
  };
  return (
    <Notice
      text={t('phone:voice.clipReady')}
      actions={[
        {
          title: t(playing ? 'phone:voice.clipSilence' : 'phone:voice.clipPlay'),
          onPress: toggle,
          testID: 'clip-play',
        },
        {
          title: t('clipRecordingDownload'),
          // A failure is told by errors.ts.
          onPress: () => void saveFile(clip, clip.name),
          testID: 'clip-save',
        },
      ]}
    />
  );
}
