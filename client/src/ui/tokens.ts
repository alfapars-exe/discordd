/**
 * HiChat design tokens: the single platform-neutral source.
 *
 * Plain data only (no DOM, no React) so the same file can move to a shared
 * package and feed the React Native theme later. The web reads these values
 * through the CSS variables that themes.ts writes on :root; ui.css maps them
 * to semantic names for the shared components.
 */

/** 4-based spacing scale, in px. */
export const space = { 0: 0, 1: 4, 2: 8, 3: 12, 4: 16, 5: 24, 6: 32, 7: 48 } as const;

/** Corner radii, in px. */
export const radius = { control: 8, field: 12, panel: 14, pill: 999 } as const;

/** Type scale (Manrope). Sizes in px. */
export const type = {
  family: "'Manrope', system-ui, sans-serif",
  title: { size: 24, weight: 800 },
  section: { size: 16, weight: 800 },
  body: { size: 14, weight: 500, lineHeight: 1.5 },
  label: { size: 11, weight: 700, letterSpacing: "0.06em" },
} as const;

/** Motion durations, in ms. "Reduce motion" sets them to zero at runtime. */
export const motion = { enter: 120, exit: 80 } as const;

/** Minimum touch target, and the compact desktop icon button, in px. */
export const target = { touch: 44, desktopIcon: 32 } as const;

/** Shell geometry of the new layout, in px. */
export const layout = {
  titleBar: 40,
  serverRail: 72,
  channelList: 248,
  memberList: 248,
} as const;

/**
 * Graphite palette, written with the variable names every theme already
 * uses, so it drops into THEMES unchanged. Mint accent needs dark text on
 * top of it (--on-primary).
 */
export const graphiteColors: Record<string, string> = {
  "--bg-0": "#0e1013",
  "--bg-1": "#14171b",
  "--bg-2": "#191c21",
  "--bg-3": "#1b1f25",
  "--bg-4": "#22262c",
  "--bg-5": "#2a2f36",
  "--bg-h": "#252a31",
  "--bg-ub": "#0e1013",
  "--b1": "rgba(255,255,255,0.06)",
  "--b2": "rgba(255,255,255,0.10)",
  "--t0": "#eceff3",
  "--t1": "#b9c0ca",
  "--t2": "#a3abb7",
  "--t3": "#8b94a1",
  "--primary": "#2ec4a0",
  "--primary-s": "rgba(46,196,160,0.12)",
  "--primary-m": "rgba(46,196,160,0.24)",
  "--primary-h": "#4fd3b3",
  "--on-primary": "#08110e",
  "--green": "#43c66b",
  "--green-s": "rgba(67,198,107,0.12)",
  "--red": "#f2555a",
  "--red-s": "rgba(242,85,90,0.12)",
  "--yellow": "#f0b232",
  "--yellow-s": "rgba(240,178,50,0.12)",
  "--teal": "#2ec4a0",
  "--info": "#a78bfa",
  "--info-s": "rgba(167,139,250,0.10)",
  "--secondary": "#7aa2ff",
  "--secondary-s": "rgba(122,162,255,0.10)",
  "--gradient": "none",
};

export const graphiteSwatches: [string, string, string] = ["#0e1013", "#2ec4a0", "#191c21"];

/**
 * Default dark theme in redesign builds: the approved Phase 1 draft's
 * surfaces and text colors with the HiChat blue accent. Applied over
 * "midnight" only when VITE_UI_REDESIGN is set; shipping builds keep their
 * own midnight values. Other themes are untouched.
 */
export const redesignMidnightColors: Record<string, string> = {
  "--bg-0": "#121214",
  "--bg-1": "#1A1A1E",
  "--bg-2": "#202024",
  "--bg-3": "#28282D",
  "--bg-4": "#2B2B31",
  "--bg-5": "#35353C",
  "--bg-h": "#2B2B31",
  "--bg-ub": "#1A1A1E",
  "--b1": "#2a2a30",
  "--b2": "#323238",
  "--t0": "#EFEFF1",
  "--t1": "#DBDCE0",
  "--t2": "#96979E",
  "--t3": "#81828A",
  "--primary": "#3b82f6",
  "--primary-h": "#2f6fd8",
  "--primary-s": "rgba(59,130,246,0.16)",
  "--primary-m": "rgba(59,130,246,0.30)",
  "--on-primary": "#ffffff",
  "--green": "#23A55A",
  "--green-s": "rgba(35,165,90,0.12)",
  "--red": "#D22D39",
  "--red-s": "rgba(210,45,57,0.16)",
  "--gradient": "none",
};

export const redesignMidnightSwatches: [string, string, string] = ["#121214", "#3b82f6", "#202024"];
