/**
 * The web client's design tokens and themes, as React Native reads them.
 *
 *   const useStyles = themed((theme) => ({ title: { color: theme.title } }));
 *   function Title() { const styles = useStyles(); const theme = useTheme(); ... }
 *
 * Never keep a color outside of these: the person can change the theme.
 */
import { StyleSheet, type ImageStyle, type TextStyle, type ViewStyle } from 'react-native';
import { useAccessibilityStore } from '../../../client/src/stores/accessibilityStore';
import { useSettingsStore } from '../../../client/src/stores/settingsStore';
import { THEMES, type ThemeId } from '../../../client/src/styles/themes';
import { radius, redesignMidnightColors, space, target, type } from '../../../client/src/ui/tokens';
import { useSystemSetting } from '../client/globals';

/** `saturation` in percent, as in the accessibility settings. */
export function saturate(color: string, saturation: number): string {
  const hex = /^#([\da-f]{2})([\da-f]{2})([\da-f]{2})$/i.exec(color);
  if (saturation === 100 || !hex) return color;
  const [r, g, b] = hex.slice(1).map((part) => parseInt(part, 16)) as [number, number, number];
  const gray = 0.2126 * r + 0.7152 * g + 0.0722 * b;
  const mixed = [r, g, b].map((part) =>
    Math.min(255, Math.max(0, Math.round(gray + ((part - gray) * saturation) / 100))),
  );
  return `#${mixed.map((part) => part.toString(16).padStart(2, '0')).join('')}`;
}

function build(id: ThemeId, contrast: boolean, saturation: number) {
  const colors: Record<string, string> = {
    '--on-primary': '#ffffff',
    ...THEMES[id].colors,
    ...(id === 'midnight' && redesignMidnightColors),
  };
  const light = id === 'crispLight';
  const color = (name: string) => saturate(colors[`--${name}`] ?? '#000000', saturation);
  const strong = light ? '#000000' : '#ffffff';
  return {
    light,
    background: color('bg-0'),
    surface: color('bg-1'),
    raised: color('bg-2'),
    field: color('bg-3'),
    selected: color('bg-5'),
    border: contrast ? strong : color('b1'),
    title: contrast ? strong : color('t0'),
    text: contrast ? strong : color('t1'),
    muted: contrast ? (light ? '#1f1f1f' : '#d7d7d7') : color('t2'),
    primary: color('primary'),
    onPrimary: color('on-primary'),
    danger: color('red'),
    good: color('green'),
    warning: color('yellow'),
  };
}
export type Theme = ReturnType<typeof build>;

const built = new Map<string, Theme>();

export function useTheme(): Theme {
  const id = useSettingsStore((s) => s.themeId);
  const asked = useAccessibilityStore((s) => s.highContrast);
  const follow = useAccessibilityStore((s) => s.syncHighContrast);
  const saturation = useAccessibilityStore((s) => s.saturation);
  const system = useSystemSetting('(prefers-contrast: more)');
  const contrast = asked || (follow && system);
  const key = `${id} ${contrast} ${saturation}`;
  let theme = built.get(key);
  if (!theme) {
    // Dragging the saturation slider must not pile them up.
    if (built.size > 8) built.clear();
    theme = build(id, contrast, saturation);
    built.set(key, theme);
  }
  return theme;
}

type Styles<T> = { [K in keyof T]: ViewStyle | TextStyle | ImageStyle };

/** Styles that follow the theme: a hook, made once for each theme. */
export function themed<T extends Styles<T>>(make: (theme: Theme) => T & Styles<T>): () => T {
  const made = new WeakMap<Theme, T>();
  return () => {
    const theme = useTheme();
    let styles = made.get(theme);
    if (!styles) {
      styles = StyleSheet.create(make(theme) as never) as T;
      made.set(theme, styles);
    }
    return styles;
  };
}

export { radius, space, target, type };
