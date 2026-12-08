# Non-Intel GPU telemetry

Status: implemented natively, unit-proven on fixtures, **hardware-unverified
on AMD/NVIDIA** (the dev host has only an Intel Arc B580). Manual pass:
[`manual-verification/non-intel-gpu.md`](manual-verification/non-intel-gpu.md).

## Why this exists

Before this work a non-Intel GPU showed no utilization, temperature or power,
`0 MHz Core`, and `-` for Board partner. Four defects:

- **ADL ABI mismatch.** A fabricated 44-byte `ADLPMActivity` had no leading
  `iSize`, read temperature and power from fields OD5 does not have, and
  treated 10 kHz units as MHz. Every field shifted by one integer: clocks and
  utilization were garbage, temperature read the wrong field, and OD5 has
  **no** power field. Temperature lives in `ADLTemperature`.
- **Null LUID on OS rows.** OS rows had PCI ids but `luid: null`, and the
  D3DKMT/PDH readers need one; the vendor value is only a fallback.
- **No AMD used-VRAM source.** OD5 exposes clocks, activity, temperature and
  fan - not used VRAM. With no LHM sensor the field stayed absent.
- **OS rows dropped SUBSYS.** The inventory did not carry the subsystem
  device/vendor pair, so the Board-partner decode had no input.

## Provider matrix

One row per field. "Native" is `src-tauri/src/backend`; "Electron" is the
compatibility lane in `src/main`.

| Field | Native source | Electron source | Unit | Honest null when |
| --- | --- | --- | --- | --- |
| `gpuUtilPct` / `utilPct` | Windows D3DKMT/PDH device-wide reading: D3DKMT busiest-node delta AND the PDH GPU Engine reading, whichever is higher; ADL `iActivityPercent` survives only when no OS reading exists | same Windows reader; vendor utilization only as fallback | % | no OS reading **and** no vendor utilization; non-finite value |
| `tempC` | ADL OD5 `ADLTemperature` (AMD) / NVML temperature (NVIDIA), else LHM | same ADL/NVML adapter, else LHM | degrees C | ADL: absent/unsupported, status != `ADL_OK`, or outside (0, 150]; NVML: any successful `u32` |
| `powerW` | NVML `nvmlDeviceGetPowerUsage` / 1000 (NVIDIA); LHM power sensor (AMD) | same | W | AMD: OD5 has no power field, so absent unless LHM supplies one; source values are not zero-filtered |
| `gpuClockMhz` | ADL `iEngineClock / 100` (AMD), NVML clock 1 (NVIDIA), else LHM | same | MHz | ADL: absent/implausible (0 or >100000 MHz) or all-calls `ADL_ERR_NOT_SUPPORTED`; NVML: any successful `u32` |
| `memClockMhz` | ADL `iMemoryClock / 100` (AMD), NVML clock 2 (NVIDIA), else LHM | same | MHz | as `gpuClockMhz` |
| `gpuMemUsedBytes` | LHM `GPU Memory Used` if present; a present vendor value wins (NVML `memory.used`; ADL has none); D3DKMT `BytesResident` over MEMORY+LOCAL segments is the adapter-wide fallback | LHM/OS sample; a present vendor value wins; OS `DedicatedUsage` (discrete) or `SharedUsage` (integrated/mobile) is the fallback | bytes | no LUID; no local segment; unpopulated `SegmentProperties`; zero total |
| `cpuFreqMhz` | LHM MSR average -> PDH `% Processor Performance` estimate -> `NtPowerInformation(ProcessorInformation)` -> labelled registry `~MHz` base | LHM MSR average -> PDH estimate (percent x `Win32_Processor.MaxClockSpeed`) | MHz | every source absent or non-positive |

- AMD `powerW` is LHM-sourced only: OD5 has no power field, so ADL
  contributes none. LHM's own value is passed through without a zero filter.
- Native CPU frequency adds the two fallbacks that need no PawnIO driver
  (`NtPowerInformation`, registry base); Electron stops after the PDH
  estimate. `utilPct` and `gpuUtilPct` are aliases of the same reading.

## Used VRAM: one quantity, several spellings

The native value is
`D3DKMT_QUERYSTATISTICS_SEGMENT_INFORMATION.BytesResident` summed over the
adapter's MEMORY segments in the LOCAL group: read-only, **system-wide**
(every process on that adapter), not per-process.

That is the quantity the other lanes mean:

- Task Manager "Dedicated GPU memory" is PDH
  `\GPU Adapter Memory(*)\Dedicated Usage`.
- LHM's live sensor is named `GPU Memory Used`; `lhm_bridge.rs` selects it
  by the substrings `gpu memory used`, `memory used` and `vram used`.
- Electron reads `DedicatedUsage` for discrete adapters (integrated/mobile
  prefer `SharedUsage`) (`src/main/sys-stats.js`).

On the B580 dev host, a quiet-window comparison matched PDH Dedicated Usage
and Electron's discrete-adapter `DedicatedUsage` within sampling jitter
(256 KiB, 0.006% in the reviewer's sample); LHM's sensor agreed within 0.07%.
Two other quantities are deliberately **not** used:

- **Commit charge** (`BytesCommitted`) is a different measurement: it read
  35-46% below resident across samples on the same adapter.
- **DXGI** `QueryVideoMemoryInfo().CurrentUsage` is the calling process's
  budget usage, not the adapter's total.

NVML `memory.used` is the NVIDIA analogue; its comparability with the WDDM
dedicated-usage counters is **unverified**. No cross-vendor equality is claimed.

## CPU frequency chain

Precedence, highest first, per lane:

1. LHM MSR core-clock average already in the sample (`lhm-msr`).
2. PDH `% Processor Performance` x registry base / 100 (`pdh-estimate`).
3. `NtPowerInformation(ProcessorInformation)` per logical CPU, busiest
   `CurrentMhz` then `MaxMhz` (`power-information`).
4. Registry `~MHz` (`registry-base`) - a base clock, not a live clock.

The third source is a throttle-scaled nominal frequency, not an instantaneous
clock. A constant nominal GHz is expected without an MSR driver; the source
label is logged so that stays visible. Zero means absence; only when all four
fail is the field omitted, never published as 0 MHz.

## ADL OD5 ABI pin

Checked against the GPUOpen `adl_structures.h` / `adl_defines.h` headers,
not a live AMD driver. Every `iSize` is written before its call; no field is
read unless the call returned `ADL_OK`.

`ADLPMActivity` - 40 bytes, ten `int32` fields:

| Offset | Field | Meaning |
| --- | --- | --- |
| 0 | `iSize` | must be 40 before the call |
| 4 | `iEngineClock` | 10 kHz units; MHz = raw / 100 |
| 8 | `iMemoryClock` | 10 kHz units; MHz = raw / 100 |
| 12 | `iVddc` | mV |
| 16 | `iActivityPercent` | GPU utilization % |
| 20 | `iCurrentPerformanceLevel` | - |
| 24 | `iCurrentBusSpeed` | - |
| 28 | `iCurrentBusLanes` | - |
| 32 | `iMaximumBusLanes` | - |
| 36 | `iReserved` | - |

`ADLTemperature` - 8 bytes: `iSize` at 0 (must be 8), `iTemperature` at 4 in
millidegrees C, so C = raw / 1000.

`ADLFanSpeedValue` - 16 bytes: `iSize` at 0 (must be 16), `iSpeedType` at 4,
`iFanSpeed` at 8, `iFlags` at 12. The request asks for RPM speed type
`ADL_DL_FANCTRL_SPEED_TYPE_RPM = 2`; a returned type other than 2 means the
number is a percent, so `fanRpm` is omitted rather than mislabelled.

`ADL_OK = 0`; `ADL_ERR_NOT_SUPPORTED = -8` (not -2, which is `NOT_INIT`).
Any other status omits the field and logs once per adapter/channel.

## Identity rule

OS-only rows keep `luid`, `osLuid` and `osController.luid` **null**: those
are identity claims. The D3DKMT/PDH key rides separately as `utilizationLuid`.

`utilizationLuid` is assigned only on a unique DXGI match:

- The match is on `(VendorId, DeviceId)` plus the exact subsystem pair when
  both halves are non-zero.
- `DXGI_ADAPTER_DESC1.SubSysId` is split high = subsystem device, low =
  subsystem vendor. `SUBSYS_88111EAE` is therefore device `0x8811`, vendor
  `0x1EAE`; the OS-row log line spells the same split.
- No DXGI candidate, an ambiguous match, or two identical cards resolve to
  `null`. The lane fails closed instead of guessing by adapter ordinal.

`luid_from_target` prefers `luid` and falls back to `utilizationLuid`.

## Intel-runtime gate on a proven non-Intel inventory

`gpu_devices::read_gate(os_display_vendors())` turns the cached SetupAPI
display inventory into one decision: `Allowed` (an Intel adapter is present, or
the inventory cannot prove otherwise), `PerAdapter` (hybrid), or
`NoIntelAdapter` (non-empty and no `0x8086`). The last one must suppress every
Intel runtime initialisation, not just the native read arms:

- `gpu_devices::locate_dll()` returns `None` and the five native read arms
  return synthetic non-Intel documents instead of errors.
- `legacy_igcl::capability()` returns `(false, false)` before it touches the
  filesystem, and its public `locate_dll()` returns `None` (so the legacy apply
  path in `services.rs` inherits the same gate). `Allowed`/`PerAdapter` keep the
  historical locate-then-load behaviour.
- `sysman::SysmanSession::load()` returns `Err` before `ze_loader.dll` is even
  located. It is gated **inside** the module because `main.rs` boot-apply, the
  `health` read arm and the Intel stability lane all call it directly; a hybrid
  box still loads it for the Intel adapter.

Both seams are injectable (`capability_with`, `locate_dll_with` and
`load_with` take the vendor list plus `locate`/`load` closures) so the gate is
unit-proven without SetupAPI or a driver. Empty-inventory fail-open is
deliberate: an enumeration miss must never cost Intel users their tuning.
## Electron/native merge precedence

- **Utilization is OS-first.** Native applies D3DKMT/PDH after the vendor
  merge, so a vendor `utilPct` survives only when no OS reading exists.
  Electron skips the vendor utilization when the OS sample has one.
- **Used VRAM is vendor-first with an OS fallback.** A present vendor
  `gpuMemUsedBytes` wins; D3DKMT (native) or Electron's
  `DedicatedUsage`/`SharedUsage` fills only an absent/null field.
- **A present vendor field OVERWRITES the OS/LHM value.** Native
  `merge_vendor` copies every key it is given; the ADL/NVML `sample()` maps
  insert only fields actually read, so native emptiness is structural, not a
  merge-time filter. Electron starts from the OS sample and assigns each
  non-util vendor key; `mergeSyntheticSample` skips null/absent values inside
  its merge loop. Clocks, temperature, power, fan and used VRAM therefore come
  from the vendor when it has a value; the OS/LHM value survives only when the
  vendor has none or null.
- **Vendor metadata is filtered; device identity is not.**
  `VENDOR_SAMPLE_METADATA_KEYS` is checked inside `mergeSyntheticSample`'s
  merge loop (and again in the fixture adapter's `sample()`), so vendor
  metadata never enters the merged sample. Separately, the native sample
  carries the row's `deviceId`, `deviceKey` and `deviceName`, plus
  `deviceKeys` as a singleton `[deviceKey]` (not the target row's alias
  list), as identity fields.

## Known limits / not verified

- **No AMD/NVIDIA hardware in the dev environment.** All AMD paths are
  unit-proven against the pinned ABI and fixtures; none has run against a live
  `atiadlxx.dll` here. The Intel B580 (0x8086/0xe20b) is the only live GPU.
- **OD5 may be unsupported on RDNA3/RDNA4.** ADL Overdrive5 is the legacy
  path; a card that answers every call with `ADL_ERR_NOT_SUPPORTED` yields an
  empty sample by design. That is the gate for an ADLX adapter.
- **iGPU/UMA adapters have no LOCAL segment**, so the D3DKMT fallback
  contributes no dedicated VRAM. An LHM shared-memory sensor can still appear
  under `gpuMemUsedBytes`; do not read that as dedicated VRAM.
- **`SegmentProperties` needs newer WDDM (2.9+)**; an unpopulated word fails
  closed to `None`.
- **Fixtures, JS tests and local scripts are git-ignored** (`mock/`, `test/`,
  `scripts/`), so a fresh clone cannot run the differential suite or the
  runbook scripts (`cargo-test.ps1`, `run-tauri.ps1`).
- **NVML `memory.used` comparability** with WDDM dedicated usage is
  unverified.

## Deferred

Fixed since the phase review: the null lane no longer publishes vendor GPU
VRAM under `memoryUsedBytes`; `composeNullLaneSample` re-pins the OS value
after the merge (`src/main/ipc-core.js`; P4d).

- DXGI adapter enumeration is duplicated across `adapter_luid.rs`,
  `stability_workload.rs` and Electron's `gpu-workload.js`/`fps-dxgi.js`.
- An ADLX fallback for cards where OD5 returns `ADL_ERR_NOT_SUPPORTED`.
- RX 9000 hero art.
