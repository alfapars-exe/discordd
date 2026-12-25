window.updates = [];
window.media = [];
electronAPI.onVoiceOverlayUpdate((state) => updates.push(state));
electronAPI.onOverlayMedia((value) => media.push(value));
electronAPI.onOverlayMediaLease((lease) => media.push({ lease }));
