/** The web client's design tokens, as React Native reads them. */
import {
  radius,
  redesignMidnightColors as colors,
  space,
  target,
  type,
} from '../../../client/src/ui/tokens';

const color = (name: string) => colors[`--${name}`] ?? '#000000';

export const theme = {
  background: color('bg-0'),
  surface: color('bg-1'),
  raised: color('bg-2'),
  field: color('bg-3'),
  selected: color('bg-5'),
  border: color('b1'),
  title: color('t0'),
  text: color('t1'),
  muted: color('t2'),
  primary: color('primary'),
  onPrimary: color('on-primary'),
  danger: color('red'),
} as const;

export { radius, space, target, type };
