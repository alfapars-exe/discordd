/** `navigator.onLine` and the window's online and offline events. */
import NetInfo from '@react-native-community/netinfo';

// Whether there is a network at all. The package would otherwise ask a
// server of Google's whether the internet can be reached.
NetInfo.configure({ reachabilityShouldRun: () => false });

let online = true;
Object.defineProperty(navigator, 'onLine', { get: () => online, configurable: true });
NetInfo.addEventListener(({ isConnected }) => {
  const now = isConnected !== false;
  if (now === online) return;
  online = now;
  window.dispatchEvent(new Event(online ? 'online' : 'offline'));
});
