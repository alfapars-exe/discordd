/**
 * Stands in for @capacitor/core. The shared code asks it one thing, whether it
 * runs in the phone app, and reaches native parts by name.
 */
import { NativeModules, Platform } from 'react-native';

export const Capacitor = {
  isNativePlatform: () => true,
  getPlatform: () => Platform.OS,
};

export function registerPlugin<T extends object>(name: string): T {
  return new Proxy({} as T, {
    get: (_target, method) => {
      const found = NativeModules[name]?.[method as string];
      if (found) return found;
      return () => Promise.reject(new Error(`${name}.${String(method)} is not available`));
    },
  });
}
