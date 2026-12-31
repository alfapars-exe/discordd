/** Errors nobody caught, told to the shared code as a browser would. */
import { installGlobalErrorLogger } from '../../../client/src/api/globalErrorLogger';

type Hermes = {
  enablePromiseRejectionTracker?(options: {
    allRejections: boolean;
    onUnhandled(id: number, reason: unknown): void;
  }): void;
};

const send = (type: string, about: object) =>
  window.dispatchEvent(Object.assign(new Event(type), { preventDefault() {} }, about));

const before = ErrorUtils.getGlobalHandler();
ErrorUtils.setGlobalHandler((error, fatal) => {
  send('error', { error, message: String(error?.message ?? error) });
  before(error, fatal);
});
// While developing, React Native shows them itself.
if (!__DEV__) {
  (globalThis as { HermesInternal?: Hermes }).HermesInternal?.enablePromiseRejectionTracker?.({
    allRejections: true,
    onUnhandled: (_id, reason) => void send('unhandledrejection', { reason }),
  });
}
installGlobalErrorLogger();
