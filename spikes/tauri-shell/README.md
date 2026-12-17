# Tauri shell spike (Phase 0, not a product)

Question it answers: on Windows, does a Tauri 2 / WebView2 shell use less RAM and CPU
than Electron when it runs **the same renderer files** doing the same work?

- `frontendDist` points at `e2e/.tmp/dist-2.11.133`, extracted byte-for-byte from the
  measured Electron build's `app.asar` with `scripts/bench/extract-asar-dir.cjs`.
- No IPC bridge, no `window.electronAPI`: the client runs in its web mode. Desktop-only
  features (tray, PTT, overlay, updater) are out of scope for this spike.
- Measured by `scripts/measure-windows-resources.cjs --shell tauri`, which connects to
  WebView2 over CDP (`WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS`) and runs the identical
  synthetic scenarios.

Build: `cargo build --release` here (needs the extracted dist first).
