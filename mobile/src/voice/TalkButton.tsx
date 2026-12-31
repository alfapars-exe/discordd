import { useEffect, useRef, useState } from 'react';
import { Pressable, Text } from 'react-native';
import { useTranslation } from 'react-i18next';
import { useVoiceStore } from '../../../client/src/stores/voiceStore';
import { radius, space, target, themed } from '../ui/theme';

const key = (type: 'keydown' | 'keyup') =>
  document.dispatchEvent(
    Object.assign(new Event(type), { code: useVoiceStore.getState().pttKey }) as Event,
  );

/** Push to talk: the shared code takes it for the key of that setting. */
export function TalkButton({ muted }: { muted: boolean }) {
  const styles = useStyles();
  const { t } = useTranslation('phone');
  const [held, setHeld] = useState(false);
  const down = useRef(false);
  const hold = (on: boolean) => {
    if (down.current === on) return;
    down.current = on;
    setHeld(on);
    key(on ? 'keydown' : 'keyup');
  };
  // Muted by someone, or the page left, while the finger was still on it.
  useEffect(() => {
    const release = () => {
      if (!down.current) return;
      down.current = false;
      setHeld(false);
      key('keyup');
    };
    if (muted) release();
    return release;
  }, [muted]);
  return (
    <Pressable
      accessibilityRole="button"
      accessibilityState={{ disabled: muted, selected: held }}
      disabled={muted}
      onPressIn={() => hold(true)}
      onPressOut={() => hold(false)}
      style={[styles.button, held && styles.held, muted && styles.off]}
      testID="voice-talk"
    >
      <Text style={[styles.text, held && styles.heldText]}>
        {t(muted ? 'voice.talkMuted' : held ? 'voice.talking' : 'voice.talk')}
      </Text>
    </Pressable>
  );
}

const useStyles = themed((theme) => ({
  button: {
    minHeight: target.touch * 1.5,
    margin: space[3],
    marginBottom: 0,
    alignItems: 'center',
    justifyContent: 'center',
    borderRadius: radius.panel,
    backgroundColor: theme.selected,
  },
  held: { backgroundColor: theme.primary },
  off: { opacity: 0.5 },
  text: { color: theme.title, fontSize: 16, fontWeight: '700' },
  heldText: { color: theme.onPrimary },
}));
