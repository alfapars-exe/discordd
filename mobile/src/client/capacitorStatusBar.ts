/** Stands in for @capacitor/status-bar: the app draws its own status bar. */
export const Style = { Dark: 'DARK', Light: 'LIGHT', Default: 'DEFAULT' } as const;
export const StatusBar = { setStyle: async (_options: { style: string }) => {} };
