import Svg, { Path } from 'react-native-svg';
import { useTheme } from './theme';

/** HiChat's own icons on a 24-unit grid; the first ones are the web client's. */
const paths = {
  members:
    'M17 20h5v-2a3 3 0 00-5.356-1.857M17 20H7m10 0v-2c0-.656-.126-1.283-.356-1.857M7 20H2v-2a3 3 0 015.356-1.857M7 20v-2c0-.656.126-1.283.356-1.857m0 0a5.002 5.002 0 019.288 0M15 7a3 3 0 11-6 0 3 3 0 016 0zm6 3a2 2 0 11-4 0 2 2 0 014 0zM7 10a2 2 0 11-4 0 2 2 0 014 0z',
  friends:
    'M16 21v-2a4 4 0 00-4-4H6a4 4 0 00-4 4v2M22 21v-2a4 4 0 00-3-3.87M16 3.13a4 4 0 010 7.75M5 7a4 4 0 1 0 8 0a4 4 0 1 0 -8 0',
  inbox:
    'M22 12h-6l-2 3h-4l-2-3H2M5.45 5.11L2 12v6a2 2 0 002 2h16a2 2 0 002-2v-6l-3.45-6.89A2 2 0 0016.76 4H7.24a2 2 0 00-1.79 1.11z',
  bell: 'M18 8A6 6 0 006 8c0 7-3 9-3 9h18s-3-2-3-9M13.73 21a2 2 0 01-3.46 0',
  speaker:
    'M15.536 8.464a5 5 0 010 7.072M17.95 6.05a8 8 0 010 11.9M5.586 15H4a1 1 0 01-1-1v-4a1 1 0 011-1h1.586l4.707-4.707C10.923 3.663 12 4.109 12 5v14c0 .891-1.077 1.337-1.707.707L5.586 15z',
  speakerMuted:
    'M5.586 15H4a1 1 0 01-1-1v-4a1 1 0 011-1h1.586l4.707-4.707C10.923 3.663 12 4.109 12 5v14c0 .891-1.077 1.337-1.707.707L5.586 15zM17 14l2-2m0 0l2-2m-2 2l-2-2m2 2l2 2',
  speakerOff:
    'M5.586 15H4a1 1 0 01-1-1v-4a1 1 0 011-1h1.586l4.707-4.707C10.923 3.663 12 4.109 12 5v14c0 .891-1.077 1.337-1.707.707L5.586 15zM17 9l-6 6M11 9l6 6',
  headphones:
    'M3 18v-6a9 9 0 0118 0v6M21 19a2 2 0 01-2 2h-1a2 2 0 01-2-2v-3a2 2 0 012-2h3zM3 19a2 2 0 002 2h1a2 2 0 002-2v-3a2 2 0 00-2-2H3z',
  mic: 'M19 11a7 7 0 01-7 7m0 0a7 7 0 01-7-7m7 7v4m0 0H8m4 0h4M12 15a3 3 0 003-3V5a3 3 0 00-6 0v7a3 3 0 003 3z',
  micMuted:
    'M19 11a7 7 0 01-7 7m0 0a7 7 0 01-7-7m7 7v4m0 0H8m4 0h4M12 15a3 3 0 003-3V5a3 3 0 00-6 0v7a3 3 0 003 3zM3 3l18 18',
  headphonesMuted:
    'M3 18v-6a9 9 0 0118 0v6M21 19a2 2 0 01-2 2h-1a2 2 0 01-2-2v-3a2 2 0 012-2h3zM3 19a2 2 0 002 2h1a2 2 0 002-2v-3a2 2 0 00-2-2H3zM3 3l18 18',
  message: 'M21 12a8 8 0 01-8 8H4l2.2-3A8 8 0 1121 12z',
  servers: 'M4 4h16v6H4zM4 14h16v6H4zM8 7h.01M8 17h.01',
  person: 'M20 21v-2a4 4 0 00-4-4H8a4 4 0 00-4 4v2M8 7a4 4 0 108 0a4 4 0 10-8 0',
  plus: 'M12 5v14M5 12h14',
  close: 'M6 6l12 12M18 6L6 18',
  back: 'M15 5l-7 7 7 7',
  forward: 'M9 5l7 7-7 7',
  up: 'M5 15l7-7 7 7',
  down: 'M5 9l7 7 7-7',
  check: 'M5 13l4 4L19 7',
  search: 'M4 11a7 7 0 1014 0a7 7 0 10-14 0M21 21l-5-5',
  grip: 'M5 9h14M5 15h14',
  more: 'M5 12h.01M12 12h.01M19 12h.01',
  send: 'M4 12l16-8-6 16-3-7z',
  trash: 'M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13',
  edit: 'M4 20h4L19 9l-4-4L4 16z',
  reply: 'M9 6L4 11l5 5M4 11h9a7 7 0 017 7v1',
  pin: 'M12 17v5M8 3h8l-1 7 3 4H6l3-4z',
  smile: 'M3 12a9 9 0 1018 0a9 9 0 10-18 0M8 14s1.5 2 4 2 4-2 4-2M9 9h.01M15 9h.01',
  attach:
    'M20 11l-8.5 8.5a5 5 0 01-7-7L13 4a3.3 3.3 0 014.7 4.7l-8.5 8.5a1.7 1.7 0 01-2.3-2.3L14 8',
  lock: 'M6 11h12v9H6zM8 11V8a4 4 0 018 0v3',
  hash: 'M9 4L7 20M17 4l-2 16M4 9h16M3 15h16',
  phone: 'M5 4h4l2 5-2.5 1.5a11 11 0 005 5L15 13l5 2v4a1 1 0 01-1 1A16 16 0 014 5a1 1 0 011-1z',
  camera: 'M3 7h12v10H3zM15 11l6-3v8l-6-3z',
  screen: 'M3 5h18v11H3zM8 21h8M12 16v5',
  settings:
    'M4 7h10M18 7h2M4 17h2M10 17h10M14 7a2 2 0 104 0a2 2 0 10-4 0M6 17a2 2 0 104 0a2 2 0 10-4 0',
  shield: 'M12 3l8 3v6c0 5-3.5 8-8 9-4.5-1-8-4-8-9V6z',
  music: 'M9 18V5l11-2v13M3 18a3 3 0 106 0a3 3 0 10-6 0M14 16a3 3 0 106 0a3 3 0 10-6 0',
  bookmark: 'M6 3h12v18l-6-4-6 4z',
  play: 'M7 4l13 8-13 8z',
  clock: 'M3 12a9 9 0 1018 0a9 9 0 10-18 0M12 7v5l3 2',
  thread: 'M4 5h16v11H11l-4 4v-4H4zM8 9h8M8 12h5',
  copy: 'M9 9h11v11H9zM5 15H4V4h11v1',
  link: 'M10 14a4 4 0 006 0l3-3a4 4 0 00-6-6l-1 1M14 10a4 4 0 00-6 0l-3 3a4 4 0 006 6l1-1',
  flag: 'M5 21V4h12l-2 4 2 4H5',
  star: 'M12 3l2.7 6 6.3.6-4.8 4.3 1.5 6.3-5.7-3.4-5.7 3.4 1.5-6.3L3 9.6 9.3 9z',
  apps: 'M4 4h6v6H4zM14 4h6v6h-6zM4 14h6v6H4zM14 14h6v6h-6z',
} as const;

export type IconName = keyof typeof paths;
type Props = { name: IconName; size?: number; color?: string };

/** Decoration only: the control around it carries the name for screen readers. */
export function Icon({ name, size = 22, color }: Props) {
  const theme = useTheme();
  return (
    <Svg width={size} height={size} viewBox="0 0 24 24" fill="none" accessible={false}>
      <Path
        d={paths[name]}
        stroke={color ?? theme.muted}
        strokeWidth={2}
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </Svg>
  );
}
