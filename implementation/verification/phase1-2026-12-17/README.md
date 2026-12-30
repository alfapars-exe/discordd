# Phase 1 gate: RAM and startup against the Phase 0 baseline

Measured on 2026-12-17 on the same machine as Phase 0 (AMD Ryzen 9 7950X3D, Windows 11 10.0.26300). Phase 1 changed only the renderer (`client/`), so the comparison holds everything else fixed:

- **Control:** the released 2.11.133 Electron app with its own renderer.
- **Phase 1:** the same app with the renderer from `ui/phase1-foundation`, built with `VITE_UI_REDESIGN=true`.
- Both copies run from an unpacked `resources/app` folder (extracted from `app.asar`, updater file removed). That keeps packaging identical between them; it also means these numbers are compared with each other, not with the Phase 0 table.
- Before measuring, a launch of each copy confirmed `html.ui-redesign` is set in Phase 1 and not in the control.

Raw data: `resources-phase1-control-2.11.133.json`, `resources-phase1-ui.json`, `startup-and-scroll-phase1.json`.

## Result: the gate passes

| Measure | Control (2.11.133) | Phase 1 | Change |
| --- | ---: | ---: | ---: |
| Private MB, home idle | 444.8 | 440.9 | −0.9% |
| Private MB, channel idle | 365.0 | 372.9 | +2.2% |
| Private MB, scrolling | 556.2 | 535.4 | −3.7% |
| Private MB, minimized | 429.8 | 406.1 | −5.5% |
| Working set MB, home / channel | 553 / 573 | 550 / 587 | −0.6% / +2.4% |
| CPU % of one core, home / channel / minimized | 0.38 / 0.66 / 0.95 | 0.46 / 0.69 / 1.12 | within noise |
| Launch to visible window, median of 8 | 1,522 ms | 1,488 ms | −2% |
| Reload to server rail (usable), median of 8 | 921 ms | 924 ms | +0.3% |
| Reload to channel open, median of 8 | 964 ms | 969 ms | +0.5% |
| Scroll fps / frame p95, alternating rerun | 188–191 / 6 ms | 188–190 / 6–6.1 ms | same |
| Renderer JS / CSS | 9.51 MB / 0.33 MB | 9.53 MB / 0.38 MB | +21 KB / +50 KB |
| Files parsed at cold start (entry, vendor, CSS) | — | — | +2.7 KB |

RAM and CPU are the medians of 3 rounds of `scripts/measure-windows-resources.cjs` (Phase 0 method: 20 s settle, 60 s sampling, mocked network, 1000 messages). Run-to-run spread inside one copy was about ±20 MB, so differences under 5% are noise. Startup is 8 launches per copy of `scripts/measure-windows-startup.cjs`, alternating control and Phase 1.

## Notes

- **Scrolling:** in the main run Phase 1 scrolled at 193 fps against the control's 250 fps. An alternating rerun (three rounds each, back to back) gave both copies 188–191 fps, so the gap came from the machine's state during the first run, not from Phase 1. That drop also shows the absolute fps depends on the session; compare only runs made side by side.
- **Long frames:** across the rerun Phase 1 had 1–3 frames over 50 ms per 20 s scroll; the control had none. The fps and p95 are the same, so this is a few isolated hitches, not a slower list. It was not investigated; it is the one figure to watch in later phases.
- **Startup:** the startup script measures launch to visible window, then a reload to the server rail and to an open channel, with a 250 ms mocked response delay. It is not a cold first-frame measure. The two copies are equal within 2%.
- **Not measured:** voice, camera and screen share (need the real server stack), the light themes, and a packaged installer. The installer and installed size are unchanged apart from the renderer delta above, because Phase 1 touches no Electron or native code.

## Reproduce

```powershell
# Copy the 2.11.133 install twice, delete resources/app-update.yml, unpack app.asar into resources/app,
# then replace resources/app/client/dist in the Phase 1 copy with the redesign build.
node scripts/measure-windows-resources.cjs --shell electron --label phase1-control-2.11.133 --exe <control>\HiChat.exe --rounds 3
node scripts/measure-windows-resources.cjs --shell electron --label phase1-ui --exe <phase1>\HiChat.exe --rounds 3
node scripts/measure-windows-startup.cjs <label> <copy>\HiChat.exe 1   # repeat 8 times per copy, alternating
```

The measurement scripts are on the Phase 0 branch (`phase0-baseline`).
