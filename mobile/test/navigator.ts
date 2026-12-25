// Node's own navigator knows more than a phone's.
Object.defineProperty(globalThis, 'navigator', {
  value: { product: 'ReactNative' },
  configurable: true,
});

export {};
