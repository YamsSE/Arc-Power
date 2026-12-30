# Sharpening pacing and RTSS follow-up

> **Update (2026-12-30):** The preferred-provider transition noted below is now
> implemented natively in the Rust Arc Sleep controller. An IGCL-owned cap
> migrates to RTSS only after the throttled (5 s) availability probe and a
> verified IGCL baseline restore; RTSS loss while an RTSS journal is active
> reports `recovery-pending` with `journalProtected: true` and
> `protectedLimiter` naming RTSS, while a base-only RTSS cap falls back to
> IGCL. The snapshot also carries `limiterRoute`, `idleEnabled`,
> `adaptiveEnabled`, `baseCapEnabled` and `limiterPaused`; mock runs return a
> native disabled-shape snapshot and unelevated runs return
> `elevation-required` (no Electron controller fallback). The October UI/live
> evidence below remains historical for the 2026-10-20 build; **RTSS · Paused**
> remains the paused UI label.

## Implemented changes

- RTSS profile enumeration always supplies a writable buffer, starting at 4096 bytes and growing up to 1 MiB. It no longer makes a null-pointer size query. The installed RTSS DLL crashed the isolated profile worker with `0xC0000005` once an application profile existed; the same operation succeeds with the bounded buffer. Profile enumeration is also used by limiter cleanup, so this affects more than sharpening setup. Superseded 2026-12-30 for the native host: RTSS 7.3.5 `EnumProfiles` truncates its 64-bit `FindFirstFile` handle to 32 bits and still crashes in-process even with a bounded buffer; see **RTSS EnumProfiles host crash** below.
- Arc Sleep probes RTSS availability independently of a protected IGCL recovery journal. The UI distinguishes **RTSS · Paused** from **Unavailable**, shows the recovery reason, and does not instruct users to enable Load Adaptive when it is already enabled.
- Explicit Base FPS Apply can re-arm an external-change journal on its verified original provider. Apply and rollback stay on that provider. Automatic polling does not clear the external-change protection. A later preferred-provider transition uses normal recovery. Explicit Off on one provider preserves an outside-owned cap on another provider; the effective-cap tile reports that actual cap.
- Before launching sharpening, Arc Power ensures a dedicated `ArcPower.ScreenSharpen.exe` RTSS profile has `FramerateLimit=0`. This prevents a global RTSS cap from pacing the helper independently of a game's profile. The check is repeated at most once per five seconds while sharpening runs, to handle RTSS starting later. It never saves the global profile or changes RTSS limiter flags. New helper profiles inherit the other global properties, remain installed intentionally, and affect only this helper basename. Existing helper profiles with a nonzero or unreadable cap are preserved and reported as a conflict.
- Sharpening output uses a two-buffer DirectComposition `FLIP_SEQUENTIAL` swap chain with a waitable latency object and a maximum frame latency of one. The previous output path used a legacy blit swap chain. Desktop Duplication capture, the shader's RGB calculation, game recognition, monitor routing, and per-game overrides are retained. The shader explicitly outputs opaque alpha for the premultiplied composition surface.
- A ready presentation slot is retained through capture timeouts and pointer-only frames, then consumed by a successful Present. Teardown detaches composition content and closes the waitable handle. A window closing or losing focus during initialization is no longer reported as evidence that its monitor lacks an Intel output.
- Advanced Overlay → Global Graphics includes **Arc Image Sharpening**, using the same global setting as the Graphics page. Strength is an integer 0–100% slider. Apply/Saved/error feedback and runtime errors are visible; saving a configuration is not treated as proof that a foreground game is actively sharpened.

## Live evidence

Host: Intel Arc B580, driver `32.0.101.9150`, one 1920×1080 output at 180 Hz, RTSS `7.3.5.28314`. These results do not reproduce the original reporter's driver 9030 environment.

### Independent RTSS cap

Temporary diagnostic profiles isolated the helper's cap while the animated fixture remained near 140 FPS. Both conditions used application detection level 1:

| Helper cap | Helper successful presents over approximately 12.6 s | Mean CPU time inside Present |
| --- | ---: | ---: |
| 60 FPS | 754 | 11.758 ms |
| Unlimited | 2257 | 0.538 ms |

The global RTSS profile remained unchanged and all temporary diagnostic profiles were removed. This establishes a separate RTSS pacing problem; it does not explain the entire reported symptom. The user subsequently confirmed that sharpening still felt bad after changing global RTSS to unlimited.

The production profile RPC then passed two consecutive compatibility checks with an existing helper profile. The global limiter state remained `{ limit: 0, denominator: 1, limiterEnabled: true }`, and the global profile file's SHA-256 remained unchanged. The bounded native enumeration returned 27 bytes containing `ArcPower.ScreenSharpen.exe`.

### Capture freshness

A second fixture encoded each source-frame number into pixels. Three diagnostic helpers read a tiny raw-source strip through a three-slot staging ring using nonblocking Map; none of that readback code is shipped. Each 14-second run retained the foreground for 100% of its rendered frames.

| Capture/output diagnostic | Fixture submission FPS | Distinct captured source FPS | Repeated source samples |
| --- | ---: | ---: | ---: |
| 1.2.4 baseline DDA + legacy output | 139.855 | 139.904 | 22.20% |
| DDA + DirectComposition output | 139.865 | 140.003 | 22.21% |
| Experimental window capture + DirectComposition | 139.867 | 140.046 | 0% |

All helpers and fixtures exited successfully. There were no nonbinary tags or busy nonblocking maps. The diagnostic label `legacy-1.2.3` is incorrect: that helper was generated from the local **1.2.4 baseline**. The DDA repeats are consistent with approximately 180 acquisitions per second from a source changing at 140 FPS. This test does not support a materially stale raw-capture stream in that scenario.

Window capture remains an unshipped experiment. Its initial Windows session was limited to roughly 60 updates per second; setting the supported `MinUpdateInterval` property to zero removed that throttle. Its fresh-source rate did not establish a latency improvement over DDA, and it was deliberately limited to monitor-sized borderless windows.

### Presentation and UI

The on-screen functional matrix covered sharpening Off, baseline output, instrumented new output, and the production new output at 60/140 FPS in windowed and borderless fixtures. One instrumented windowed run lost sustained activity and is not accepted as pacing evidence. A user-coordinated repeat produced about 1896 successful helper presents in windowed mode and 1899 in borderless mode over approximately 10.6 seconds of active capture. Diagnostic frame statistics advanced; the largest difference between latest submitted and reported displayed present IDs was two. That difference is not a direct measurement of queue depth or physical latency.

Separate Chromium UI checks cover paused/unavailable RTSS labels and the enabled Load Adaptive guidance. The Advanced Overlay checks cover saved percentage, 0/100 endpoints, shared global API writes, success and runtime-conflict feedback, rejected saves retaining a draft, reopening, and detached-card asynchronous results.

## Acceptance limits

The fixture is lightweight and does not represent a demanding game at high GPU load. Captured source FPS, helper submission cadence, and CPU time in Present do not measure physical input-to-photon latency. Sustained PresentMon display rows were unavailable in several overlay conditions; that is an unresolved tracing limitation, not evidence of low displayed latency. The new presentation path still needs the user's same-game sharpening On/Off comparison before the reported bad feel can be called resolved.

The existing RTSS test `RTSS recovery can retain the enabled Graphics cap for a later owned cleanup` previously called explicit global Off while expecting restoration of an older 40/3 cap. That obsolete assertion failed on the unchanged baseline too. The test now exercises the ownership-specific restore API and verifies the retained underlay. Production explicit Off semantics were preserved.

## User recording and production safety gate — 20 October 2026

The user marked the first half of `Arc Recording 491.mp4` as 100% sharpening and the second half as 0%, then pointed out that the game's frame-time graph is erratic while sharpening is on. Numeric graph values were not extracted from the video. The service code confirms that 0% sends `SET 0 0`; the helper then hides its overlay and tears down the duplication device. This is an active-overlay-versus-inactive comparison, not only a shader-strength comparison.

A B580 stress-fixture comparison used a borderless 1920×1080 D3D11 window at 140 FPS with a 2,048-iteration pixel-shader workload. Windows GPU-engine counters showed about 78% average 3D utilization in the no-helper run and 86.45% in the helper run; the helper itself averaged 0.73%. Fixture p95 frame intervals were 7.44 ms without the helper and 7.50 ms with it; p99 was 7.68 ms and 7.77 ms, respectively. Each run had one late deadline. This controlled fixture did not reproduce the user's reported game regression, and its D3D11 timing does not establish what Expedition 33's DX12 swapchain or DWM present mode does.

The code path still captures the composed monitor image and presents an opaque DirectComposition surface over the foreground game. That second presentation can change the game's composition, VRR, and frame-pacing path; this is the leading architectural explanation, but was not confirmed with PresentMon `PresentMode` rows. An elevated ETW capture attempt was rejected by execution policy, so no such live-game trace was collected. The user recording remains the strongest evidence that the current implementation is not acceptable for their game.

Production now gates off the capture-overlay provider. Global and per-game preferences remain stored, but sharpening is reported unavailable, cannot be newly enabled, and the helper is never launched. This is a safety stop rather than a claim that sharpening itself has been fixed. The current Intel driver does not expose the native sharpening feature, and this app's no-game-folder-change constraint leaves no safe in-game replacement in the current implementation.

## RTSS EnumProfiles host crash — 2026-12-30

All seven host crash dumps faulted inside the RTSS 7.3.5 `RTSSHooks64.dll` export `EnumProfiles`: the export truncates a 64-bit `FindFirstFile` handle to 32 bits (`mov r15d, eax` at RVA `+0x80a93`), then calls `FindNextFileW` into `RtlEnterCriticalSection` and faults with `0xC0000005`. Trigger: RTSS running with at least one `<RTSS root>\Profiles\*.cfg` file. The native host's helper launch guard called `api.profiles()` (which reached `EnumProfiles` in-process) before every sharpening helper spawn; the bounded buffer used by the isolated JS worker does not avoid the handle truncation.

Fix (native host): remove the `EnumProfiles` symbol lookup and call entirely. `rtss_profile.rs` now enumerates `<RTSS root>\Profiles\*.cfg` on disk for `Api::profiles()`, returning lowercase `.cfg` file stems and mirroring the RTSS built-ins that `EnumProfiles` skips (`SaveMedia.cfg`, `QSV.cfg`, `VCE.cfg`, `NVENC.cfg`, `VCEAMF.cfg`). A missing `Profiles` directory is an empty inventory; any other read error returns `None` so callers keep failing closed. The existing-profile sharpening compatibility branch now also reloads the global profile before returning, matching the create branch and the JS `finally` cursor reset.

Constraint: never call RTSS `EnumProfiles` in-process; enumerate `Profiles\*.cfg` on disk instead.

Follow-up: the host still loads `RTSSHooks64.dll` in-process for the remaining profile/limiter exports. The Electron JS path ran profile operations in an isolated worker; `docs/rust-backend-migration.md:307` requires porting or preserving that failure isolation, so moving the remaining RTSSHooks calls into a separate native worker mode is a separate follow-up, not part of this fix.

## References

- [Microsoft: composition swap-chain requirements](https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_2/nf-dxgi1_2-idxgifactory2-createswapchainforcomposition)
- [Microsoft: reducing latency with a waitable swap chain](https://learn.microsoft.com/en-us/windows/uwp/gaming/reduce-latency-with-dxgi-1-3-swap-chains)
- [Microsoft: frame-statistics limits](https://learn.microsoft.com/en-us/windows/win32/api/dxgi/nf-dxgi-idxgiswapchain-getframestatistics)
- [Microsoft: graphics-capture update interval](https://learn.microsoft.com/en-us/uwp/api/windows.graphics.capture.graphicscapturesession.minupdateinterval)
- Installed RTSS SDK: `SDK/Samples/SharedMemory/RTSSSharedMemorySample/RTSSProfileInterface.h` and `.cpp`.
