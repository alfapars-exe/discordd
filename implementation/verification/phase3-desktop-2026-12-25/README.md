# Tauri shell against Electron, 2026-12-25

Same client build and same Electron code (this branch) in both shells, three
alternating rounds each, on an otherwise unused desktop, synthetic data. Tool:
`scripts/measure-windows-resources.cjs`. Medians of the three rounds:

| | Tauri | Electron | Tauri uses |
|---|---|---|---|
| Home, idle: private memory | 313 MB | 435 MB | 28% less |
| Channel, idle: private memory | 306 MB | 358 MB | 15% less |
| Scrolling: private memory | 504 MB | 555 MB | 9% less |
| Minimised: private memory | 330 MB | 399 MB | 17% less |
| Minimised: working set | 132 MB | 581 MB | 77% less |
| Home, idle: CPU of one core | 0.41% | 0.38% | the same |
| Channel, idle: CPU | 0.64% | 0.78% | the same |
| Scrolling: CPU | 38.0% | 34.8% | the same |
| Minimised: CPU | 0.69% | 1.32% | less |
| Start to usable | 4.8 s | 5.5 s | 12% less |

The proposed gate was at least 25% less memory at idle and measurably less CPU.
Memory passes on the home screen and not in an open channel. CPU differs only
while minimised. CPU rounds at idle vary by more than the two shells differ.

More than half of the shell's memory is the browser's GPU process. Switching
off window occlusion tracking or the spare renderer changed nothing. The Phase 0
trial measured 245 MB on the home screen; the full shell needs 68 MB more, and
the reason was not looked for further.

The small minimised working set comes from WebView2's low memory target, which
the shell sets while its window is minimised or in the tray. It moves pages out;
it does not make the private memory smaller. With it, audio over a local WebRTC
connection ran 35 s without a lost packet or a concealed sample, and a 20 ms
timer never waited longer than 26 ms. A real call was not tried.

Not measured: voice, video, screen sharing, the overlay over a game, a
production server, other computers. The Tauri program had debug assertions on,
because only such a build takes a test identity.
