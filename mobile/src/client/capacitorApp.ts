/** Stands in for @capacitor/app: only the change between foreground and background. */
import { AppState } from 'react-native';

export const App = {
  addListener: async (
    event: string,
    handler: (state: { isActive: boolean; canGoBack: boolean }) => void,
  ) => {
    if (event !== 'appStateChange') return { remove: async () => {} };
    const listener = AppState.addEventListener('change', (state) => {
      if (state !== 'inactive') handler({ isActive: state === 'active', canGoBack: false });
    });
    return { remove: async () => listener.remove() };
  },
  minimizeApp: async () => {},
};
