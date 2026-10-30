# HiChat technology implementation — 2026-10-30

Base: e20b1ce983b918e41e4d4ff58ad0ed17cfdc00f9 (remote main rechecked unchanged). Eight independent worktrees/PRs; original dirty checkout untouched. Local integration branch `test/technology-integration` combines all eight without conflicts. No live migration, email, deployment, merge or store release.

| Plan item | PR | Delivery |
|---|---|---|
| Release/rollback common manifest | https://github.com/alfapars-exe/discordd/pull/192 | Common tracked-source coverage, three Electron contracts, local temporary-Git tests |
| Dependency gates | https://github.com/alfapars-exe/discordd/pull/193 | Three npm lockfiles, both Go modules, high/critical gates, minimum compatible fixes |
| Mobile consistency | https://github.com/alfapars-exe/discordd/pull/194 | Capacitor 8.5.3, Android numeric/iOS dotted build versions, native CI and WebKit smoke |
| Durable outbox | https://github.com/alfapars-exe/discordd/pull/195 | Coalesced wake, 500ms fallback, separate maintenance, default pool stays 4 |
| Email retry safety | https://github.com/alfapars-exe/discordd/pull/196 | Additive migration 050, immutable payload/key, provider receipt, terminal review/conflict |
| Lazy translations | https://github.com/alfapars-exe/discordd/pull/197 | Bundled dynamic locale chunks, atomic language switch, fallback, main/overlay bootstrap |
| Sentry maps | https://github.com/alfapars-exe/discordd/pull/198 | Exact-build Debug IDs, hidden map upload, fail-closed builds, map-free desktop artifacts |
| Group DM virtualization | https://github.com/alfapars-exe/discordd/pull/199 | Measured rows, ID indexes, scroll/jump/focus preservation |

Apply #193 before the client dependency changes in #198. #195 supplies the additional PostgreSQL race lane, which also covers #196 after integration. The local integration merged all files automatically; main was not merged or modified.

## Automated evidence

- Combined client suite: **454 files, 4516 tests passed**, one opt-in benchmark skipped. Final group anchor adjustment: focused 47 tests passed afterward.
- Combined TypeScript and Vite production build passed. ESLint: zero errors, seven warnings (including TanStack Virtual's documented React Compiler incompatibility warning).
- Combined isolated PostgreSQL service/repository email and channel-delivery tests passed. Provider HTTP fixture passed; no provider network call. Go vet passed in the email branch. The final combined source also passed golangci-lint 2.12.2 with Go 1.26.10: 0 issues.
- Release/rollback: 18 temporary-Git/local tests passed.
- Combined npm audits: root/E2E zero findings; client three moderate findings through Capacitor CLI/xcode/uuid, **zero high or critical**. Server and welcome-bot govulncheck passed using Go 1.27.3; dependency PR CI also passed.
- Native Android build/unit tests/instrumentation APK compilation and unsigned iOS Simulator build passed again at the latest mobile head in CI run 41098581331, including the lifecycle-script hardening. WebKit/Chromium smoke and the Playwright lane passed in run 41093809559. Instrumentation APKs were not run on physical devices.
- Windows/Linux unpacked desktop builds and archive checks passed again after the CI hardening in run 41098564593; no .map files in app.asar. Sentry-disabled build output also contains zero maps. Loopback-only upload-failure fixture confirms Debug ID injection and failed-build behavior.
- Combined Capacitor sync copied **147 identical asset files** to each native target, including lazy translation chunks. See technology-integrated-native-assets.json.
- Production initial static JS: 1,749,855 → 1,404,531 bytes; gzip 514,593 → 406,898. Same-machine jsdom group mount: 2000 → 17 articles; 30020 → 276 elements. These are transfer/mount metrics, not production browser paint timings.
- Chromium synthetic group fixture: prepend and offscreen height-change anchor movement 0px, distant jump/reply preview, focus retention and search passed. No real encrypted attachment download or assistive-technology session was substituted for this fixture.

## External and physical acceptance

**OPEN — real Sentry symbolication:** no available upload credentials/org/project connection. A controlled error in each exact distributed build must resolve to its source file and line. Build logic is tested; real integration is not accepted. #198 remains draft.

**OPEN — physical Android/iPhone:** user confirmed no devices currently available. Microphone, camera, screen sharing, E2EE, background/foreground, network changes and reconnect remain pending. #194 remains draft. Emulators/Simulator do not replace this acceptance.

**Email deployment requirement:** stop every old delivery worker before migration 050. Previously attempted legacy jobs are quarantined for review. Do not restart old workers against prepared pending jobs during rollback. Detailed migration and rollback instructions are in the email PR/document.

The dedicated PostgreSQL race step passed in outbox run 41095020956. This validates the outbox branch against real isolated PostgreSQL; the new email implementation has separate PostgreSQL integration coverage and existing race shard coverage. A combined remote race run is not claimed.

Local integrated source commit: `2effa52075e280af336432758250b2e9ecc3a2a7` (before this evidence-only commit). Remote main was rechecked as unchanged after validation.

Final CI-only follow-up: mobile/artifact installs disable npm lifecycle scripts and invoke locked local CLI files instead of allowing npx to resolve packages. Sonar's duplication finding was the intentionally identical SQLite/PostgreSQL migration pair. Only legacy migration 147 is excluded from copy/paste metrics; both migrations remain in issue analysis, and dependency vulnerability gates are unchanged. This narrow scope is documented in PR #196.

CI evidence before that follow-up: Server CI passed on #192 (41085477547), #193 (41086385480), #194 (41093809559), #196 (41094404385), #197 (41091206483), #198 (41092994603), and #199 (41093564640). On 2026-10-31 (Europe/Istanbul), follow-up runs 41098581354/mobile, 41098596637/email, 41098564451/Sentry, 41098581331/native builds and 41098564593/desktop artifacts were individually rechecked and all completed successfully at their final PR heads.

The isolated PostgreSQL cluster and browser fixture server were shut down after validation. Final attachment wake ordering test passed: no wake before preparation, one wake after completion.

## Final checkpoint — rechecked 2026-10-31

- All eight implementation branches have a successful Server CI run. The last outbox run 41095020956 completed successfully, including PostgreSQL race testing.
- SonarCloud quality gates passed on the final heads of all eight PRs, including follow-up heads mobile `aaaaa90f`, email `2fd1efde`, and Sentry `11e58df4`.
- Final-head native builds (41098581331) and Windows/Linux desktop artifact builds (41098564593) passed after the install-policy changes.
- The general Server CI matrices for all three CI-only follow-up commits (41098581354, 41098596637, 41098564451) completed successfully. No CI completion remains pending.
- Physical-device and actual Sentry symbolication acceptance remain open as described above. PRs #194 and #198 stay draft. Nothing was deployed or merged.

GitHub check-runs and commit statuses were queried at each current PR head, not at an older successful commit. All 239 check-runs report success; there are no pending/failed checks or additional commit statuses. All eight PRs are open, unmerged and mergeable without conflicts (`mergeable_state=clean`). No code fix was needed during this follow-up.

| PR | Verified head | Successful checks | Review state |
|---|---|---:|---|
| #192 | fdaf757aeeb8c2d90775096333d25a55e2cc9868 | 29/29 | Ready for review |
| #193 | f47148e963f94446d137e87f1592044630232baa | 32/32 | Ready for review |
| #194 | aaaaa90fd963ae8939deb4a1d39db91a19b5d410 | 31/31 | Draft: physical devices unavailable |
| #195 | 177bc53cbd475dac865e86d025a2d7743ddd1d6e | 29/29 | Ready for review |
| #196 | 2fd1efde861bfbebd04a7774aa7d493346db197a | 29/29 | Ready for review |
| #197 | df7e0c542249467d7d3c0d77c0730a6d8a017433 | 29/29 | Ready for review |
| #198 | 11e58df432ebdd69733f0b1faf08f1f6fde79f7d | 31/31 | Draft: actual Sentry symbolication unverified |
| #199 | 332a41f734858640c89e6aa8695b04ef2735a3a8 | 29/29 | Ready for review |
