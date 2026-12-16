# Phase 0 baseline: HiChat 2.11.133 on Windows

Measured on 2026-12-16 from the released 2.11.133 desktop build (`origin/main` 9f071003). This is the reference that every later phase (new UI, Rust server, Tauri, React Native) reruns and compares against.

Machine: AMD Ryzen 9 7950X3D, 32 logical cores, 95 GB RAM, Windows 11 10.0.26300, WebView2 159.0.4402.55, high-refresh display.

## Desktop resources: Electron vs a bare Tauri shell

Both runs use `scripts/measure-windows-resources.cjs` with the same method, 3 rounds each, medians of the per-round medians. Raw data: `resources-electron-2.11.133.json`, `resources-tauri-spike-2.11.133.json`.

- The renderer is the same 2.11.133 `client/dist`, extracted from the shipped `app.asar`.
- Network is mocked in the page (`scripts/bench/electron-mock.cjs`): one server, one channel, 1000 messages from 12 authors, 250 ms response delay. No real server or account is touched.
- RAM is the sum over the whole process tree (shell + GPU + renderer + utility processes). Private = commit charge (`PrivatePageCount`). CPU is the tree's CPU time over the window, as a percentage of one core.
- Scenarios: 20 s settle, then 60 s sampling every 5 s for idle scenarios; scroll is 20 s of wheel input over paged history; background is the main window minimized with `ShowWindow(SW_MINIMIZE)` on whichever process of the tree owns it.

| Scenario | Electron private MB | Tauri private MB | Change | Electron working set MB | Tauri working set MB | Change |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Home, idle | 444.3 | 245.2 | −45% | 547.1 | 425.1 | −22% |
| Channel open, idle | 380.1 | 220.2 | −42% | 585.4 | 443.6 | −24% |
| Scrolling history | 566.9 | 420.5 | −26% | 693.0 | 580.6 | −16% |
| Minimized | 454.6 | 244.8 | −46% | 600.0 | 471.5 | −21% |

| Scenario | Electron CPU % of one core | Tauri CPU % of one core |
| --- | ---: | ---: |
| Home, idle | 0.36 | 0.49 |
| Channel open, idle | 0.85 | 0.80 |
| Scrolling history | 41.1 | 39.7 |
| Minimized | 2.32 | 0.39 |

| Other | Electron | Tauri |
| --- | ---: | ---: |
| Launch to server rail visible, range of 3 rounds (not a startup measurement, see below) | 5.2–5.6 s | 4.4–4.8 s |
| Scroll: fps / frame p95 / frames over 50 ms | 238 / 4.3 ms / 2 | 241 / 4.3 ms / 0 |
| Processes in tree | 6 | 7 |
| Page errors | 0 | 0 |

### How far this result can be trusted

- **The Tauri number is an upper bound on the saving.** The spike is `tauri::Builder::default()` and nothing else. It has none of Electron's main-process work: IPC handlers, tray, updater, credential store, global shortcuts, game detection, overlay window, native audio and window helpers. The renderer also runs without `window.electronAPI`, so desktop-only code paths stay off. Porting those features will add memory back. Phase 3's gate must be measured on the real port, not on this spike.
- Working set falls less than private memory. The cause was not investigated; shared pages of the WebView2 runtime are one possible reason. Private memory is the closer measure of what HiChat itself costs.
- Idle CPU is near zero for both and within noise, except when minimized, where Electron stays at about 2% of a core. HiChat turns Chromium's background throttling off (`backgroundThrottling: false` in `electron/window.ts`), and the Tauri spike leaves it on. So this gap comes from the app's setting, not from the shell; a Tauri port that keeps voice running in the background would likely need the same setting and lose the gap.
- Both windows are 1280×800: the Tauri config sets it, and Electron uses the same default in `electron/window.ts` on a fresh profile.
- **The launch row is not a startup measurement.** It covers process start, a fixed 3 s wait, a forced navigation to `/` (a warm reload) and, for Tauri, CDP polling in 500 ms steps. Do not read it as "Tauri starts faster". A cold-start measurement is listed under "Not measured".
- An error toast ("Bir Şeyler Ters Gitti") appears in the mocked Electron session, probably from an endpoint the mock does not answer. It was not investigated, and whether the Tauri run shows it was not checked. `pageerror` counted 0 in both runs.
- Smoothness is equal: both run at the display refresh rate.
- One machine, one display, synthetic data. Media scenarios (voice, camera, screen share) were not measured here.

### Problems found and fixed in the method

- In an earlier Electron run (`resources-baseline` in the local `.tmp` only), one scroll round ran at 1 fps because the window was not in front. The script now brings the window forward before scrolling and leaves any round under 30 fps out of the summary (`validRounds`). All 3 rounds of both final runs were valid.
- Electron's window is not owned by the root process, so the first version could not minimize it. The script now searches the whole process tree for the window. The final Electron run reports `ok:HiChat` for both calls.

### Found while building the spike

- The renderer loads its assets with relative paths (`./assets/...`). Electron's `app://` handler serves them from any route. Tauri's default asset resolver does not, so reloading on a deep route such as `/channels/@me/friends` returns `index.html` for scripts and the app stays blank. The Phase 3 port needs the same fallback, or an absolute asset base.

## Package size

Raw data: `size-electron-2.11.133.json` (`scripts/measure-package-size.cjs`).

| Item | MB |
| --- | ---: |
| Installer (`hichat-setup.exe`) | 157.95 |
| Installed folder | 442.84 |
| `app.asar` | 84.73 |
| Renderer (`client/dist`), 241 files | 81.77 |
| of which JavaScript | 9.07 |
| of which entry + vendor JS parsed at cold start | 0.66 |
| of which WASM / ONNX / model files | about 67 |

Most of the renderer is speech and media models, not code:

- `audio-engines/v1/deepfilter-model.bin` and `deepfilter/v2/models/DeepFilterNet3_onnx.tar.gz` are byte-identical (same SHA-256, 7.61 MB each), and both are still referenced from `client/src`. One copy can go once both loaders read the same file.
- Media classifier v1 (TensorFlow.js shards) and v2 (ONNX, 12.53 MB model + 13.58 MB runtime) both ship and both are referenced.
- DTLN ships four builds of the TFLite runtime (3.4–3.6 MB each); the client picks one at runtime.

For comparison, the Tauri spike's single executable with the same renderer embedded is 42.3 MB (44,308,480 bytes), but it has no bundled installer, no native helpers and no Electron features, so it is not a like-for-like installer size.

## Feature parity baseline

`scripts/parity-inventory.mjs --write` recorded every user-facing surface of this build in `implementation/parity/baseline.json`. `--check` fails if any of them disappears without an entry in `implementation/parity/exceptions.json` (moved, or retired with an approver).

| Surface | Count |
| --- | ---: |
| Client routes | 11 |
| Settings targets | 70 |
| React components | 291 |
| Server HTTP routes | 352 |
| WebSocket operations | 110 |
| Electron IPC channels | 94 |
| `window.electronAPI` members | 112 |
| Mobile native plugin methods | 15 |
| i18n keys, English / Turkish | 3455 / 3453 |

`--check` passes on this branch. That proves nothing yet, because the baseline was written from this same tree; it starts to matter once Phase 1 changes the code. This inventory counts surfaces (routes, IPC channels, components, keys). It is not the behaviour list the plan named: `implementation/coverage.json` (261 behaviours) was not extended with the missing mobile, admin and soundboard items, and that remains to do.

## Not measured in Phase 0, and why

| Item | Reason | What it needs |
| --- | --- | --- |
| Cold start time (launch to first usable frame) | The benchmark's launch row includes waits and a reload. `scripts/measure-windows-startup.cjs` covers Electron only. | Extend the startup script to both shells before Phase 1, whose gate compares startup. |
| Server load (latency p50/p95, RSS, WS fan-out) | `loadtest/run-local-fanout.ps1` exists but needs k6, which is not installed. | Permission to install k6. |
| Voice and screen share resources | Not rerun. The latest evidence is `implementation/verification/windows-voice-benchmark-2026-11-22.json`. | A Phase 3 rerun against the real Tauri port. |
| Encrypted LiveKit room, custom screen picker and transparent overlay in Tauri | The spike only loads the existing renderer. | Phase 3 work. |
| Linux audio with the Rust `livekit` crate | No Linux desktop on this machine. | A Linux machine or VM with audio. |
| React Native spike (Rust crypto call, encrypted LiveKit room) | No Android SDK or NDK, no JDK 17 (only Java 8), no emulator, no Mac for iOS. | Installing the Android toolchain (about 10 GB; C: has about 39 GB free), or devices and a Mac. |

## Reproduce

```powershell
node scripts/measure-package-size.cjs --label electron-2.11.133 --app-dir <copy of the HiChat folder> --installer-bytes 165625337
node scripts/measure-windows-resources.cjs --shell electron --label electron-2.11.133 --exe <copy of HiChat folder>\HiChat.exe --rounds 3
cargo build --release --manifest-path spikes/tauri-shell/Cargo.toml
node scripts/measure-windows-resources.cjs --shell tauri --label tauri-spike-2.11.133 --exe spikes/tauri-shell/target/release/hichat-tauri-shell-spike.exe --rounds 3
node scripts/parity-inventory.mjs --check
```

Run Electron from a copy of the install with `resources/app-update.yml` removed, so the updater stays inactive; the script uses its own `--user-data-dir` and never touches the user's profile or running HiChat. The Tauri spike reads the renderer from `e2e/.tmp/dist-2.11.133`, extracted with `scripts/bench/extract-asar-dir.cjs`.
