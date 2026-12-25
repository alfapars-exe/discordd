# Phase 3: can the Windows shell move to Tauri?

Trial shell: `spikes/tauri-viability` in commit b908dd82, removed since. Tauri 2.13.1, WebView2 159, Windows 11 26300,
Ryzen 9 7950X3D, RTX 5080, 2560x1440 at 239 Hz. One run per figure unless stated.
A full-screen game was open on this machine during at least the overlay runs, so
frame rates and CPU are figures from a busy machine, not a quiet one.

**None of the trials found a blocker.** Memory against the 25% gate is not measured
here; that needs the real client in the new shell.

## Origin

The shell creates its own WebView2 environment and registers the `app` scheme, instead
of the `http://tauri.localhost` address wry would use. Seen by the page and by a local
echo server:

| Check | Result |
|---|---|
| `location.origin`, worker origin | `app://hichat` |
| `Origin` header, HTTP and WebSocket | `app://hichat` |
| Secure context, `crypto.subtle`, IndexedDB | available |
| `localStorage` after a restart on the same profile | kept |
| Microphone | opened, permission answered by the shell |
| Tauri commands from this origin | work, with `app://hichat/*` listed as remote in the capability |

This is the origin the Electron app sends, so the servers' allow-lists need no change.
It was not tried against the live server.

Consequences for the port:
- Tauri treats the page as remote, so every command must be listed in `build.rs` and allowed per window.
- The capability needs a second pattern, `app://hichat/*?*`, or commands fail on addresses with a query.
- If the shell dies, its WebView2 processes can outlive it and hold the profile. The next start then fails with `0x800700AA`. The port must handle that.

## Screen capture

WebView2 does not let the shell choose the source in `getDisplayMedia`, so HiChat's own
picker needs native capture: Windows Graphics Capture, scaling and NV12 on the GPU, a
shared buffer, `VideoFrame`, `MediaStreamTrackGenerator`. Both rows go through the same
WebRTC sender and receiver in the page.

| 1920x1080, 60 wanted | Frames from source /s | Encoded /s | Encode ms | CPU cores, all processes |
|---|---|---|---|---|
| Native capture | 60.1 | 54.8 | 8.3 | 2.31 |
| WebView2's `getDisplayMedia` | not measured | 47.2 | 9.2 | 2.29 |

Native work is 1.8 ms per frame and page work 0.3 ms. An earlier build with the default
capture interval delivered 51 per second at 1080p, 53 at 1440p, and an exact 30 of 30 at
720p; the shorter interval fixed the 1080p figure and 1440p was not repeated. The
CPU figures include encoding and decoding in software. Window capture, HDR, a window
being resized and a second monitor were not tried.

## Encrypted voice and video

Three participants in one page against a throwaway LiveKit 1.13.11, same library and
encryption worker as the client.

| Per second | Window shown | Minimised 12 s | Wrong key |
|---|---|---|---|
| Audio packets / concealed samples | 50 / 0 | 50 / 0 | 50 / no audio decoded |
| Video frames decoded | 28.8 | 27.4 | 0 |

Timers kept 50 ticks per second while minimised. The sound was a generated tone and the
video a canvas, not a real microphone or camera.

## Overlay

A second transparent, topmost window from the same environment, placed over the game that
was open. Read from the screen: the solid area showed its own colour, the half-transparent
one blended with the game, and the empty one showed the game. Clicks at all three points
belonged to the game, the overlay did not take focus, and it received clicks once
click-through was switched off. Exclusive full-screen games were not tried.

## System audio without our own voice

The shipped `audio-capture.exe`, one tone from the page and one from another process:

| Process tree excluded | Our tone | Other process |
|---|---|---|
| None | 0.00415 | 0.00413 |
| Shell (what Electron passes) | **0.00416** | 0.00413 |
| WebView2 browser process | 0.000001 | 0.00413 |

Passing the shell's own process id, as the Electron app does, **does not work**: people
would hear themselves in a screen share. The port must pass
`ICoreWebView2::BrowserProcessId`, and again after WebView2 restarts.

## Still open

- RAM and CPU of the real client with tray and overlay, against the 25% gate.
- A window handover for people who already have the Electron app: keys, session, settings.
- Tray, updater, global key down and up, game detection: no known obstacle, not tried.
