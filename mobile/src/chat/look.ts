import { useReducedMotion } from '../../../client/src/hooks/useReducedMotion';
import { useAccessibilityStore } from '../../../client/src/stores/accessibilityStore';
import { useTimeFormatStore } from '../../../client/src/stores/timeFormatStore';
import { saturate, space } from '../ui/theme';

const spread = { compact: 0.85, default: 1, cozy: 1.15 };

/** The reader's own choices for how messages look. */
export function useLook() {
  const choices = useAccessibilityStore();
  const still = useReducedMotion();
  useTimeFormatStore((s) => s.timeFormat); // read by the date helpers
  const { chatFontSize: size, density } = choices;
  return {
    ...choices,
    still,
    /** Whether a GIF plays by itself. */
    playsGifs: choices.autoplayGifs && !still,
    text: { fontSize: size, lineHeight: Math.round(size * 1.45) },
    size,
    gap: space[1] * spread[density],
    /** A role's own colour, softened where the reader asked for it. */
    color: (color?: string) =>
      color && choices.saturateCustomColors ? saturate(color, choices.saturation) : color,
  };
}
