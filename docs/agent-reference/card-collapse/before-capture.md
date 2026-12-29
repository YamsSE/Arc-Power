# Collapsible cards — baseline expanded screenshot capture

**Evidence label:** renderer preview (fixture backend, software raster) — not native-host proof

**Captured:** 2026-12-17T08:54:17Z – 2026-12-17T08:54:25Z (baseline expanded run)
**State:** expanded only. Pre-change collapsed state is **N/A**: the current renderer has no collapsed card header/DOM, so no collapsed baseline was fabricated.

---

## Method and isolation

- **Real renderer source:** `src/renderer/index.html`, `src/renderer/theme-bootstrap.js`, `src/renderer/styles.css`, `src/renderer/app.ts` (and its imported renderer modules), plus the real `src/preload.cjs`.
- **Build:** esbuild bundles `src-tauri/tests/renderer-preview/preview-entry.mjs` (preload first, then app) into one same-origin external script `renderer/out/app.js` in a fresh temp stage. `electron` is aliased to `preview-electron-shim.mjs`, which exposes the same `contextBridge`/`ipcRenderer` surface used by the real preload; every preload invoke is routed to an in-page fixture backend built from existing repository mock fixtures plus preview-only JSON. Unknown channels fail closed and abort the run.
- **CSP preserved:** the staged `index.html` keeps the repository CSP meta tag unchanged (`default-src 'self'; script-src 'self'; ...`). No inline scripts are added; the staged bundle is same-origin external. The capture driver verifies the CSP, script/link same-origin paths, and staged assets before launching a browser.
- **Browser isolation:** the driver locates the newest installed Microsoft Edge `msedge.exe` under the static Program Files roots (selected `C:\Program Files (x86)\Microsoft\EdgeCore\159.0.4402.55\msedge.exe`), launches it with `--headless --disable-gpu`, a unique temporary `--user-data-dir`, backgrounding-off flags (so `document.visibilityState === 'visible'`), and `--remote-debugging-port=0`. It reads the ephemeral port from that temp profile's `DevToolsActivePort`, connects over CDP, and tears down only its own Edge child/server/temp directories.
- **Serving/CDP:** a loopback-only HTTP server bound to `127.0.0.1:0` serves only the staged preview. No fixed CDP port, no external network, no user Edge profile.
- **Safety:** no `arc-power-tauri.exe`, native mock host, WebView2 host/window, existing Arc Power/WebView2 process inspection, GPU/Sysman/IGCL probes, `%APPDATA%\ArcPower`, or real WebView2 cache/user data was started, connected to, inspected, or modified. The worktree was not staged, committed, reset, cleaned, or reverted; no production UI files were edited.

### Exact capture command

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -Command ". .opencode/scripts/toolchain-env.ps1; node src-tauri/tests/renderer-preview/capture.mjs --allow-headless-edge --mode baseline --state expanded --widths 1280,760 --themes classic --out docs/agent-reference/card-collapse/screenshots"
```

(The recorded run redirected stdout to a temporary evidence JSON outside the repo; the PNGs and hash manifest below are the retained artifacts.)

---

## Browser and rendering metadata

- **Browser:** Microsoft Edge **159.0.4402.55** (`Edg/159.0.4402.55`; executable `C:\Program Files (x86)\Microsoft\EdgeCore\159.0.4402.55\msedge.exe`)
- **Chromium major:** 159 (same Chromium major family as the installed WebView2 runtime; UA-reduced)
- **User-Agent:** `Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) HeadlessChrome/159.0.0.0 Safari/537.36 Edg/159.0.0.0`
- **Mode:** `--headless --disable-gpu` (software raster); launch flags included `--user-data-dir=<unique-temp-profile>`, `--remote-debugging-port=0`, `--disable-backgrounding-occluded-windows`, `--disable-renderer-backgrounding`, `--disable-background-timer-throttling`, `--disable-background-networking`, `--disable-component-update`, `--remote-allow-origins=*`
- **Fixture mode:** preview fixture backend (Arc B580 golden mock fixtures + preview-only additions), featureset `b580`
- **Viewport:** exact CSS viewport widths **1280px** and **760px**; DPR **1**; base viewport height 900px. Viewport height was expanded per page/card so the full target card could be clipped without inner-scroll clipping; the actual viewport height and PNG pixel size are recorded per capture below.
- **Theme:** `classic` (default; `DEFAULT_THEME`). Only the default theme was captured in this baseline.
- **Visibility:** `document.visibilityState === 'visible'` asserted before every capture.
- **Errors:** page exceptions 0; console errors 0; browser log errors 0; fixture unknown channels 0.
- **Staged bundle:** 2,052,274 bytes, same-origin external `renderer/out/app.js`; CSP verified unchanged.

### Fixture sources

Actual repository fixtures reused (read-only):

| Fixture | SHA-256 |
|---|---|
| `src-tauri/src/backend/fixtures/mock-golden/b580/health.json` | `8c703018ad755180f52dc8eca3515473ea9be2635aba731e0f0419c7a3ed28c1` |
| `src-tauri/src/backend/fixtures/mock-golden/b580/list-devices.json` | `34d896c03183abc2c3c1ac5e95519c6ffee5f5ed9aa2323261ac6cb97e769a4f` |
| `src-tauri/src/backend/fixtures/mock-golden/b580/device-get.json` | `c576ea8f5129e0effe24b67a6a2aad4065a26e888397c8b9f1549836fbeaaf97` |
| `src-tauri/src/backend/fixtures/mock-golden/b580/get-capabilities.json` | `d2f0e5299dba599a2c494d39856a5afd832f7f0fe5e158ed7bda3d4463393b1c` |
| `src-tauri/src/backend/fixtures/mock-golden/b580/get-current-settings.json` | `9697d54ea1c8e1806d9400dfaaa78f6f356cf87293eac8bdf9b9275ab676db6f` |
| `src-tauri/src/backend/fixtures/mock-golden/b580/mock-list-featuresets.json` | `6249132f9f6a2b17cb14b6ef5e92764a9590cce1ee39bd319530bfdf2eedca16` |
| `src-tauri/src/backend/fixtures/mock-golden/b580/profiles-list.json` | `8246d8e9f714673ca03ef9f0ee6ca21c104320d5d8a7db2054dd25a84592dfc0` |
| `src-tauri/src/backend/fixtures/mock-golden/b580/graphics-get.json` | `16c84a6af33143fc450ed598bbd81070b19c7bf672097ced4b2bc2426ffe7b3e` |
| `src-tauri/src/backend/fixtures/mock-golden/b580/display-get.json` | `828a42734590c3b1562d7d0fb1defd305170d7871ac2ba83e6bb8929675a5116` |
| `src-tauri/src/backend/fixtures/mock-golden/b580/telemetry-latest.json` | `e9fd03827caa8290f6e8dfa21423f98a0010bc8da4c3b87734725ebb7caf6924` |
| `src-tauri/src/backend/fixtures/mock-golden/b580/oc-mode-get.json` | `fd085af7843ce61eb53fd03628be81f3f4f4da6bc606bae430ab057dbd6d0296` |
| `src-tauri/src/backend/fixtures/mock-golden/b580/registry-catalog.json` | `880fce12e4e1084454da841c3188fb0ef4134228676e3df1d2258f9416437c12` |
| `src-tauri/src/backend/fixtures/mock-golden/b580/sysinfo-get.json` | `b8a330d8993546ebed10ed05fdd7cc4b74f85d1dac83be225a57347036a1f336` |
| `src-tauri/tests/renderer-preview/preview-data.json` | `80e061bef7bdc173d70e06009ea47e3c3dd7a22e59b1a37d55fa471dec07cff9` |

Preview-only additions in `preview-data.json` (documented fixture approximations, not native-host readings):

- two sample tuning profiles bound to the B580 device key (`Balanced Daily` active, `Max Performance`), so the Profiles card renders rows/chips/Active badge rather than an empty state;
- three sample installed-game catalog entries (+ one enabled game settings record) so Installed Games renders cards;
- Arc Sleep snapshot `status: ready`, `activeLimiter: igcl`, base cap 60 FPS; the Base FPS Cap panel reads the golden `graphics-get` response;
- Graphics postprocess states: screen sharpening off/50%, ASR off, hotkey `Alt+F10`, capture/ASR not paused, runtime ready;
- startup-get / app version / build kind / driver monitor / RGB unavailable / update-check unavailable / recording idle / empty stability reports / FPS poll null / profile settings and game-catalog reads;
- `get-capabilities` is the golden b580 response with `waiverAccepted: true` patched to match the golden `profiles-list` persisted acceptance and avoid the boot waiver modal; `lastSeenChangelogVersion: "1.4.2"` avoids the first-launch changelog modal; `telemetry-latest` keeps the golden sample but replaces the golden placeholder `t`/`sessionGeneration` with a numeric timestamp and generation `1`.

No production UI/preload/fixture files were modified by this harness.

---

## Per-row baseline artifacts, selectors, and checks

Every row was captured at 1280px and 760px under the `classic` theme, expanded state. **Capture status: 11/11 rows captured at both widths (22/22 PNGs); not_feasible: none.**

### 1. Monitoring – Stability test card
- **Selector:** `section.stability-lab-panel[data-stability-lab]` (matches; DOM title text is `Stability test`)
- **Artifacts:** [before-01-...-1280.png](screenshots/before-01-monitoring-stability-expanded-classic-1280.png) · [before-01-...-760.png](screenshots/before-01-monitoring-stability-expanded-classic-760.png)
- **Checks (passed):** card frame sized; heading visible; status badge `Ready` present; start/cancel controls present; parameters/counters present
- **Collapse id / key (future):** `monitoringStability` / `arcpower.monitoring.stabilityCollapsed.v1`

### 2. Monitoring – Metrics outer card
- **Selector:** `section.telemetry-metrics-card`
- **Artifacts:** [before-02-...-1280.png](screenshots/before-02-monitoring-metrics-expanded-classic-1280.png) · [before-02-...-760.png](screenshots/before-02-monitoring-metrics-expanded-classic-760.png)
- **Checks (passed):** card frame sized; heading visible; GPU count badge present; metric panels present; metric values present
- **Collapse id / key (future):** `monitoringMetrics` / `arcpower.monitoring.metricsCollapsed.v1`

### 3. Profiles – Start at boot card
- **Selector:** `section.boot-card`
- **Artifacts:** [before-03-...-1280.png](screenshots/before-03-profiles-start-at-boot-expanded-classic-1280.png) · [before-03-...-760.png](screenshots/before-03-profiles-start-at-boot-expanded-classic-760.png)
- **Checks (passed):** card frame sized; heading visible; status badge present; boot toggle present; reason note present
- **Collapse id / key (future):** `profilesStartAtBoot` / `arcpower.profiles.startAtBootCollapsed.v1`

### 4. Profiles – Profiles card
- **Selector:** `section.profile-list-card`
- **Artifacts:** [before-04-...-1280.png](screenshots/before-04-profiles-list-expanded-classic-1280.png) · [before-04-...-760.png](screenshots/before-04-profiles-list-expanded-classic-760.png)
- **Checks (passed):** card frame sized; heading visible; create control present; toolbar controls present; profile rows and GPU/Active badges present
- **Collapse id / key (future):** `profilesList` / `arcpower.profiles.profilesCollapsed.v1`

### 5. Profiles – Installed Games card
- **Selector:** `section.game-catalog-browser` (scenario switches the Profiles view to `Game Profile` first, then waits for game cards)
- **Artifacts:** [before-05-...-1280.png](screenshots/before-05-profiles-installed-games-expanded-classic-1280.png) · [before-05-...-760.png](screenshots/before-05-profiles-installed-games-expanded-classic-760.png)
- **Checks (passed):** card frame sized; heading visible; catalog actions present; installed game cards present
- **Collapse id / key (future):** `profilesInstalledGames` / `arcpower.profiles.installedGamesCollapsed.v1`

### 6. Arc Sleep – Runtime summary card
- **Selector:** `section.arc-sleep-runtime`
- **Artifacts:** [before-06-...-1280.png](screenshots/before-06-arc-sleep-runtime-expanded-classic-1280.png) · [before-06-...-760.png](screenshots/before-06-arc-sleep-runtime-expanded-classic-760.png)
- **Checks (passed):** card frame sized; runtime summary present; limiter value present; status line present; diagnostics line present
- **Collapse id / key (future):** `arcSleepRuntime` / `arcpower.arcsleep.runtimeCollapsed.v1`

### 7. Arc Sleep – Idle Cap panel
- **Selector:** `.arc-sleep-panel` whose `.card-title` is `Idle Cap`
- **Artifacts:** [before-07-...-1280.png](screenshots/before-07-arc-sleep-idle-cap-expanded-classic-1280.png) · [before-07-...-760.png](screenshots/before-07-arc-sleep-idle-cap-expanded-classic-760.png)
- **Checks (passed):** card frame sized; heading visible; toggle present; idle fields present; panel note present
- **Collapse id / key (future):** `arcSleepIdleCap` / `arcpower.arcsleep.idleCapCollapsed.v1`

### 8. Arc Sleep – Load Adaptive panel
- **Selector:** `.arc-sleep-panel` whose `.card-title` is `Load Adaptive`
- **Artifacts:** [before-08-...-1280.png](screenshots/before-08-arc-sleep-load-adaptive-expanded-classic-1280.png) · [before-08-...-760.png](screenshots/before-08-arc-sleep-load-adaptive-expanded-classic-760.png)
- **Checks (passed):** card frame sized; heading visible; toggle present; adaptive fields present; panel note present
- **Collapse id / key (future):** `arcSleepLoadAdaptive` / `arcpower.arcsleep.loadAdaptiveCollapsed.v1`

### 9. Arc Sleep – Base FPS Cap panel
- **Selector:** `section.arc-sleep-base-cap[data-arc-sleep-base-cap]`
- **Artifacts:** [before-09-...-1280.png](screenshots/before-09-arc-sleep-base-fps-cap-expanded-classic-1280.png) · [before-09-...-760.png](screenshots/before-09-arc-sleep-base-fps-cap-expanded-classic-760.png)
- **Checks (passed):** card frame sized; heading visible; base cap toggle present; frame-rate slider present; value chip and status present
- **Collapse id / key (future):** `arcSleepBaseCap` / `arcpower.arcsleep.baseCapCollapsed.v1`

### 10. Graphics – Display Effects / Arc Image Scaling & Sharpening outer card
- **Selector:** `section.postprocess-suite-card`
- **Artifacts:** [before-10-...-1280.png](screenshots/before-10-graphics-display-effects-expanded-classic-1280.png) · [before-10-...-760.png](screenshots/before-10-graphics-display-effects-expanded-classic-760.png)
- **Checks (passed):** card frame sized; eyebrow/title visible; feature panels present (2); feature titles present; Scale window selector (Scale/Stop/status) present
- **Collapse id / key (future):** `graphicsDisplayEffects` / `arcpower.graphics.displayEffectsCollapsed.v1`

### 11. Graphics – inner feature grid + Scale a game window selector (regression detail)
- **Selector:** clip union of `.postprocess-suite-card .postprocess-feature-grid` and `.postprocess-suite-card .postprocess-window-panel` inside the expanded `section.postprocess-suite-card`
- **Artifacts:** [before-11-...-1280.png](screenshots/before-11-graphics-inner-feature-grid-scale-expanded-classic-1280.png) · [before-11-...-760.png](screenshots/before-11-graphics-inner-feature-grid-scale-expanded-classic-760.png)
- **Checks (passed):** regression detail region sized; inner feature panels present (2); inner feature titles present; Scale window selector present; Scale hotkey control present
- **Regression detail — not an 11th collapse control.** This row is an inner-content detail clip for regression review of the expanded Display Effects card; it has no collapse id/localStorage key.

---

## Capture status, gaps, and observations

- **Captured:** 22/22 planned baseline PNGs (11 rows × 1280px and 760px × `classic` theme, expanded).
- **Not feasible:** none. All rows rendered cleanly at both widths; every required selector and check passed; no page exceptions, console errors, browser log errors, or unknown fixture channels occurred.
- **Pre-change collapsed baseline:** N/A — no collapsible header/body exists in the current renderer. Future after-captures can seed/clear the preview-scoped localStorage keys above and/or click the shared toggle template `[aria-controls="<bodyId>"]`; the harness fails closed with a clear error if a collapsed card/toggle/body is absent.
- **Compact-width observation:** at 760px the current renderer's Monitoring workspace keeps the tracking rail, so rows 1–2 clip to a narrow 278px column; the Graphics Display Effects feature headings wrap tightly at 760px. These are current-renderer layout behaviors, not harness clipping failures (full card frames and controls are present and captured).
- **Viewport height:** height was expanded per capture to fit the full card without inner scrolling; viewport widths remain exactly 1280px / 760px and DPR is 1. Each capture's actual viewport height and PNG dimensions are listed in the manifest below.

---

## Artifact hash manifest

| Artifact | Row | Width | Viewport H | PNG px | Bytes | SHA-256 |
|---|---:|---:|---:|---|---:|---|
| [before-01-monitoring-stability-expanded-classic-1280.png](screenshots/before-01-monitoring-stability-expanded-classic-1280.png) | 1 | 1280 | 2937 | 760×272 | 25691 | `2625fb4ede2f84fc13a995e095dbbfb6c861d6f6cc8392cab0ca88ea65dd1d98` |
| [before-01-monitoring-stability-expanded-classic-760.png](screenshots/before-01-monitoring-stability-expanded-classic-760.png) | 1 | 760 | 4011 | 278×387 | 25661 | `c9de099f6db26fa361df6eb7b1c1985c55a9c2f1aa7cc41e53a1d6356d429e5e` |
| [before-02-monitoring-metrics-expanded-classic-1280.png](screenshots/before-02-monitoring-metrics-expanded-classic-1280.png) | 2 | 1280 | 2937 | 760×2136 | 74465 | `7120429a10cb697f7536678b900b896730ec8c3820ee6606c3e835d0e55a1540` |
| [before-02-monitoring-metrics-expanded-classic-760.png](screenshots/before-02-monitoring-metrics-expanded-classic-760.png) | 2 | 760 | 4011 | 278×3034 | 75709 | `5c6e996a5b0e64a1d7f4bc8e84b0b191a4fad484bdb90558e1ff102dc8e3aa7d` |
| [before-03-profiles-start-at-boot-expanded-classic-1280.png](screenshots/before-03-profiles-start-at-boot-expanded-classic-1280.png) | 3 | 1280 | 1032 | 1048×165 | 23170 | `d8a40378070d8e758b47014ad61b6a00d52a78d97cb17b51230bd493d952b230` |
| [before-03-profiles-start-at-boot-expanded-classic-760.png](screenshots/before-03-profiles-start-at-boot-expanded-classic-760.png) | 3 | 760 | 1132 | 540×203 | 22744 | `6a55c4032afd6f773a7b44ed22abf3ea23b20be5cb4ac943914b34c499db4a0f` |
| [before-04-profiles-list-expanded-classic-1280.png](screenshots/before-04-profiles-list-expanded-classic-1280.png) | 4 | 1280 | 1032 | 1048×387 | 85818 | `06a05367a76ecf5d2f60cd86fb001a5fa38922af76eb32ea96442e42ec4454a4` |
| [before-04-profiles-list-expanded-classic-760.png](screenshots/before-04-profiles-list-expanded-classic-760.png) | 4 | 760 | 1132 | 540×434 | 83287 | `084cf510040812efa3f8cc28fcfcd382ccd4ee99450b55cb0a6beef5ff7210a5` |
| [before-05-profiles-installed-games-expanded-classic-1280.png](screenshots/before-05-profiles-installed-games-expanded-classic-1280.png) | 5 | 1280 | 1032 | 1048×327 | 37308 | `3646dda8a6cb034b2a80f9ec1fa43a4f22a4e94e4dbcc2f51534a081fe24006a` |
| [before-05-profiles-installed-games-expanded-classic-760.png](screenshots/before-05-profiles-installed-games-expanded-classic-760.png) | 5 | 760 | 1032 | 540×347 | 35667 | `9f98e9f37c839458af8606829b8da14f4a8d5e14b219952b9a232166a959bdd8` |
| [before-06-arc-sleep-runtime-expanded-classic-1280.png](screenshots/before-06-arc-sleep-runtime-expanded-classic-1280.png) | 6 | 1280 | 1127 | 1048×135 | 12442 | `c96ec166f8f78fccacb0bb918cb8b1f18bfcad1bdc9d2635c19e906cdb92aaf9` |
| [before-06-arc-sleep-runtime-expanded-classic-760.png](screenshots/before-06-arc-sleep-runtime-expanded-classic-760.png) | 6 | 760 | 1501 | 540×135 | 12541 | `f20e4f163c6dc355759d97518a3195efd459c835f4757fdde5ce05b75da4b4fd` |
| [before-07-arc-sleep-idle-cap-expanded-classic-1280.png](screenshots/before-07-arc-sleep-idle-cap-expanded-classic-1280.png) | 7 | 1280 | 1127 | 517×267 | 17803 | `74b1ec14c7e8bf79cb67835c3405d4f8163fbbf421aaaf0a4eccff9088fe5e4b` |
| [before-07-arc-sleep-idle-cap-expanded-classic-760.png](screenshots/before-07-arc-sleep-idle-cap-expanded-classic-760.png) | 7 | 760 | 1501 | 540×228 | 17539 | `2cb1df91ea87c971caad758776fb67a02998d53a9c4108074c1836c612c6a01c` |
| [before-08-arc-sleep-load-adaptive-expanded-classic-1280.png](screenshots/before-08-arc-sleep-load-adaptive-expanded-classic-1280.png) | 8 | 1280 | 1127 | 517×267 | 20043 | `cf9c5e585b14fe0a6e7a1d77950492e0231d455517d9526378b9bf55f91238ed` |
| [before-08-arc-sleep-load-adaptive-expanded-classic-760.png](screenshots/before-08-arc-sleep-load-adaptive-expanded-classic-760.png) | 8 | 760 | 1501 | 540×267 | 20087 | `5c6f9731b15b34f06664df050eeafe45f137444a4ffc90d1d11362a05c3e01e9` |
| [before-09-arc-sleep-base-fps-cap-expanded-classic-1280.png](screenshots/before-09-arc-sleep-base-fps-cap-expanded-classic-1280.png) | 9 | 1280 | 1127 | 1048×254 | 29397 | `8bd76f3370b168417e198ad84ac97c6a97e080f366f105d8fe3b1260bc9fd0d6` |
| [before-09-arc-sleep-base-fps-cap-expanded-classic-760.png](screenshots/before-09-arc-sleep-base-fps-cap-expanded-classic-760.png) | 9 | 760 | 1501 | 540×313 | 30663 | `947c998fe043d2ce2f58f7b718b99d3c1878e74af143ad74db04ccb200360df3` |
| [before-10-graphics-display-effects-expanded-classic-1280.png](screenshots/before-10-graphics-display-effects-expanded-classic-1280.png) | 10 | 1280 | 1905 | 1048×536 | 198214 | `831b427099429419ffa4f0483021c47ef2d33028db63495410bc705a85b92fd6` |
| [before-10-graphics-display-effects-expanded-classic-760.png](screenshots/before-10-graphics-display-effects-expanded-classic-760.png) | 10 | 760 | 2202 | 540×738 | 161683 | `f62ff076835c5b49089c2b4ddc2ac7cfb5afce6e27f4a0ea8123848401282373` |
| [before-11-graphics-inner-feature-grid-scale-expanded-classic-1280.png](screenshots/before-11-graphics-inner-feature-grid-scale-expanded-classic-1280.png) | 11 | 1280 | 1905 | 1014×394 | 144926 | `5b3581035bcc0de54f90178745819e854652040464270bb260f31bc87839087f` |
| [before-11-graphics-inner-feature-grid-scale-expanded-classic-760.png](screenshots/before-11-graphics-inner-feature-grid-scale-expanded-classic-760.png) | 11 | 760 | 2202 | 506×596 | 114579 | `bc6cf3a5aabf613b5f3d98b66a53f1096f8c8b4695fe82b6ad7dc509a2bf3980` |

---

## Confirmation

- No Arc Power native host (`arc-power-tauri.exe`), native mock host, WebView2 host/process/window, GPU/Sysman/IGCL probe, or live hardware probe was launched, connected to, or inspected.
- No `%APPDATA%\ArcPower`, real WebView2 cache/user data, or user Edge profile was read or written. Edge ran headless against a unique temporary profile served only from a loopback `127.0.0.1:0` server, with an ephemeral CDP port from `DevToolsActivePort` and no fixed port; the spawned Edge child, server, and temp directories were cleaned up on exit.
- Write scope: harness files under `src-tauri/tests/renderer-preview/`, this `before-capture.md`, and the 22 `before-*.png` baseline artifacts only. No production renderer/preload/package/Cargo/tauri-dist/scripts/existing-test files were edited and no git staging/commit/reset/clean/format/revert was performed.

---

## Harness validation (run alongside this capture)

- **Unit/safety tests:** `powershell -NoProfile -ExecutionPolicy Bypass -Command ". .opencode/scripts/toolchain-env.ps1; node --test src-tauri/tests/renderer-preview/fixture-backend.test.mjs src-tauri/tests/renderer-preview/safety.test.mjs"` — **14/14 passed**.
- **Opt-in headless capture smoke:** `$env:ARC_PREVIEW_ENABLE_EDGE_CAPTURE='1'; powershell -NoProfile -ExecutionPolicy Bypass -Command ". .opencode/scripts/toolchain-env.ps1; node --test src-tauri/tests/renderer-preview/capture.smoke.test.mjs"` — **1/1 passed** (single-row temp capture; normal `node --test` skips it unless the env flag is set).
- **Typecheck:** `npx tsc --noEmit` is **not applicable** to this harness: its files are ESM `.mjs` under `src-tauri/tests/renderer-preview/`, outside the repository `tsconfig.json` include (`src/renderer/**/*.ts`, `test/**/*.ts`), matching the existing `src-tauri/tests/webview2/*.mjs` convention.
- No app/mock/CDP webview2 suites, full test suite, or GPU probes were run.
