// The phone's own upload form; Node's takes only its own blobs.
globalThis.FormData = jest.requireActual('react-native/Libraries/Network/FormData').default;
