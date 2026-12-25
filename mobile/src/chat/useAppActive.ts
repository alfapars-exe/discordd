import { useEffect, useState } from 'react';
import { AppState } from 'react-native';

export function useAppActive(): boolean {
  // iOS says "unknown" for a moment at the start.
  const [active, setActive] = useState(AppState.currentState !== 'background');
  useEffect(() => {
    const listening = AppState.addEventListener('change', (state) => setActive(state === 'active'));
    return () => listening.remove();
  }, []);
  return active;
}
