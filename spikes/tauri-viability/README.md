# Tauri viability trial (phase 3)

Throwaway shell that answers what could have stopped the Electron to Tauri port on
Windows. Nothing here ships. Results: `implementation/verification/phase3-tauri-viability-2026-12-25.md`.

```
cargo build --release
cp ../../client/node_modules/livekit-client/dist/livekit-client.{esm,e2ee.worker}.mjs page/   # for the room trial
bash run.sh <empty profile folder> "<query>" [seconds]
```

| Query | Trial |
|---|---|
| `?echo=127.0.0.1:18977` | page origin; run `node echo.cjs 18977` first |
| `?cap=1920x1080x60x9` | native capture through a WebRTC loop, width x height x fps x seconds |
| `?cap=1920x1080x60x9xc` | the same with WebView2's own `getDisplayMedia` |
| `?overlay=1` | transparent click-through window; briefly brings the trial to the front |
| `?audio=1733x2477` | system audio without our own sound; `TRIAL_AUDIO_HELPER` names `audio-capture.exe`, another process plays 2477 Hz |
| `?room=<ws url>&key=<key>&secret=<secret>` | encrypted LiveKit room, also minimised; use a throwaway server |

`TRIAL_BROWSER_ARGS` replaces the browser arguments. The `getDisplayMedia` run needs
`--auto-select-desktop-capture-source=screen --use-fake-ui-for-media-stream` in it.
