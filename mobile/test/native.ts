// The phone's own upload form; Node's takes only its own blobs.
globalThis.FormData = jest.requireActual('react-native/Libraries/Network/FormData').default;

/** Reads the bodies of Node's answers, as React Native's reads its own. */
globalThis.FileReader ??= class {
  result?: ArrayBuffer;
  onload?: () => void;
  onerror?: () => void;
  readAsArrayBuffer(blob: Blob) {
    new Response(blob).arrayBuffer().then(
      (bytes) => {
        this.result = bytes;
        this.onload?.();
      },
      () => this.onerror?.(),
    );
  }
} as unknown as typeof FileReader;
