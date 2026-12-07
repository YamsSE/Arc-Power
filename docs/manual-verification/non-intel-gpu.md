# Manual verification: non-Intel GPU telemetry (RX 9070 XT)

One sitting on the reference machine:

- CPU: Ryzen 7 7800X3D (`~MHz` around 4200).
- GPU: Radeon RX 9070 XT, `PCI\VEN_1002&DEV_7550&SUBSYS_88111EAE`.
  Subsystem split: device `0x8811`, vendor `0x1EAE` (XFX).
- iGPU: `DEV_164E` (Raphael). Its row must not present shared memory as
  dedicated VRAM.

**Read-only pass.** Do not run the fan probe, voltage offset, clock, power or
any other hardware write. The pass reads PnP/PDH/WMI and the app's own
telemetry; the only live tests this pass runs are the two `#[ignore]`
read-only tests in step 2 (one CPU, one GPU statistics). Before launching,
turn **Start at boot** off under Profiles (or clear its profile) so app
startup cannot apply a tuning profile.

Acceptance criteria used by the checklist:

- **AC1** - AMD clocks and temperature are real ADL readings; utilization is
  the Windows D3DKMT/PDH device-wide reading, with ADL only as fallback.
- **AC2** - the OS-only row resolves a utilization LUID and Board partner.
- **AC3** - used VRAM is present and agrees with Task Manager.
- **AC4** - CPU GHz is plausible through the non-MSR chain.
- **AC5** - honest absence: no fabricated zero, no invented AMD power, no
  percent mislabelled as RPM.

## 0. Pre-flight (read-only)

From the repository root, in a normal PowerShell:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File ./docs/manual-verification/non-intel-gpu-preflight.ps1
```

The script only reads PNP ids, the registry `~MHz`, one PDH counter and the
presence of `atiadlxx.dll`. Record its output. In particular:

| Check | Expected | Record |
| --- | --- | --- |
| Display PNP ids | RX 9070 XT shows `...DEV_7550&SUBSYS_88111EAE...`; iGPU shows `DEV_164E` | yes/no |
| `~MHz` | a plausible base clock (about 4200) | value |
| `\Processor Information(_Total)\% Processor Performance` | may succeed, or fail with `c0000bc4`; either is valid input | value **or** error |
| `%SystemRoot%\System32\atiadlxx.dll` | present with the installed AMD driver | yes/no |

Do not treat a `c0000bc4` failure as a GPU fault. It is why the VRAM source
does not use PDH and why the CPU chain has non-PDH fallbacks.

## 1. Build and run

One-time prep (skip anything already installed): `npm install` at the
repository root (the dev host still launches the headless Electron broker
executable) and `npm ci --prefix src-tauri/frontend-deps`. Node and npm must
be on PATH; `scripts/run-tauri.ps1` and `scripts/cargo-test.ps1` resolve the
fixed `..\rust-tools` toolchain themselves (`-RustTools` overrides).

```powershell
npm install
npm ci --prefix src-tauri/frontend-deps
```

Then, from the repository root:

```powershell
powershell -File ./scripts/run-tauri.ps1
```

If script execution is blocked, add `-NoProfile -ExecutionPolicy Bypass`
(per-process, no machine change). The host console stays attached, so its log
lines are visible there. Open
**Dashboard** and **Monitoring** and select the RX 9070 XT row (not the iGPU).

## 2. Rust live checks (read-only, ignored by default)

Run each command separately from the repository root. They enumerate DXGI
adapters and read kernel statistics / power information. Neither writes to the
GPU.

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -Command "& ./scripts/cargo-test.ps1 -CargoArgs @('--lib','d3dkmt_segment_bytes_live','--','--ignored','--nocapture')"
powershell -NoProfile -ExecutionPolicy Bypass -Command "& ./scripts/cargo-test.ps1 -CargoArgs @('--lib','cpu_power_info_live','--','--ignored','--nocapture')"
```

A correct `d3dkmt_segment_bytes_live` transcript has one header for the
discrete adapter (the iGPU also gets one), one line per segment, and a summed
resident total:

```
adapter luid=0x00000000:0x0000adfb vendor=0x1002 device=0x7550
  segment 0: commitLimit=... committed=... resident=... aperture=0 properties=0x... local=true
  segment 1: commitLimit=... committed=... resident=... aperture=0 properties=0x... local=true
  ...
  summed local resident bytes = Some(1234567890)
```

The iGPU adapter (`vendor=0x1002 device=0x164e`) may print segments with
`local=false` or `summed local resident bytes = None`; that is correct for a
UMA adapter. The discrete row's `Some(...)` total is the value AC3 cross-checks.

A correct `cpu_power_info_live` transcript prints one `ProcessorMhz` row per
logical CPU and passes:

```
[
    ProcessorMhz {
        number: 0,
        current_mhz: 4200,
        max_mhz: 4200,
    },
    ...
]
test backend::cpu_power_info::tests::cpu_power_info_live ... ok
```

Record `current_mhz` / `max_mhz`; a constant nominal is expected (see 3.4).

## 3. Expected UI

### 3.1 Dashboard

| Row / tile | Expected |
| --- | --- |
| Board partner | exactly `XFX` (no model in parentheses) |
| Clocks | non-zero core and memory MHz, for example `2200 MHz Core / 1250 MHz Memory` |
| VRAM | the card's total (about 16 GB), not `-` |
| GPU pulse | utilization, temperature and VRAM populate; Power may be `-` |

### 3.2 Monitoring GPU panel

| Tile | Expected |
| --- | --- |
| Util | the Windows D3DKMT/PDH percentage (ADL fallback), not `-`; moves under 3D load |
| Core clock / Memory clock | non-zero MHz |
| Temperature | plausible (roughly 30-80 C at idle/light load) |
| Power | W if LHM (AMD) or NVML (NVIDIA) supplies one; otherwise `-`; a source-reported 0 is not filtered |
| Fan 1 | RPM, or `-` when ADL returned a non-RPM speed type |

### 3.3 Monitoring GPU memory panel

- **VRAM in use** is non-empty and the unit is `GB` (not `GB shared`).
- Open Task Manager -> Performance -> GPU and compare **Dedicated GPU memory**
  with the tile in a quiet window. They should agree within normal sampling
  jitter (about 0.2 GB); the B580 comparison matched within 256 KiB (0.006%).
- **VramTemp** may be `-`; RX 9000 has no sensor wired through OD5 here.

### 3.4 CPU panel

**Core Frequency** should read a plausible GHz (about 4.2 for a 7800X3D). A
constant nominal value is expected without PawnIO: the fallback source is
`NtPowerInformation(ProcessorInformation)`, a throttle-scaled nominal clock,
not an instantaneous measurement. The host log records which source won; with
a working MSR driver the value would move under load. If the log says
`pdh-estimate`, the number is base x percent, not a measured clock; record a
value above the rated boost as a PDH estimate artifact, not an AMD-lane fault.

## 4. Host log lines to capture

Copy these from the console that ran `run-tauri.ps1`:

- `[gpu] SUBSYS_88111EAE -> id=0x8811, vendor=0x1eae` - proves the OS row
  parsed the subsystem pair behind Board partner `XFX`.
- `[telemetry] cpu_freq_source=power-information (device=...)` - proves the
  non-PDH fallback. `lhm-msr` or `pdh-estimate` are also acceptable; record
  which one appeared.
- `ADL activity read failed on adapter N (status -8)` and the matching
  `temperature` / `fan` lines. Any of these indicates OD5 did not serve that
  channel. Their absence on a working card is a pass, not a missing log.

If the console scrolls, capture with:

```powershell
powershell -File ./scripts/run-tauri.ps1 2>&1 | Tee-Object -FilePath "$env:TEMP\arcpower-nonintel.log"
```

## 5. Failure triage

| Symptom | Likely cause | Capture / next check |
| --- | --- | --- |
| Util stays `-` although the card runs 3D work | both sources absent: no OS LUID/node/engine reading and no vendor `utilPct` | `dxdiag /t "$env:TEMP\dxdiag.txt"` and read `Vendor ID` / `Device ID` / `SubSys ID`; record any `ADL activity read failed` line |
| VRAM in use is `-` on the discrete row | `SegmentProperties` unpopulated (WDDM below 2.9), no LOCAL segment, or the selected row is the iGPU | Check the live test's `properties=...` and `local=` columns; confirm the Dashboard selector is the 0x7550 row |
| VRAM agrees on the discrete row but the iGPU also shows a value | an LHM shared-memory sensor, not the D3DKMT dedicated total (a UMA adapter has no LOCAL segment) | Select the RX 9070 XT; do not read the iGPU value as dedicated VRAM |
| Clocks/temperature remain `-` | ADL is unavailable or OD5 is unsupported | Confirm `atiadlxx.dll`; if present, record the `ADL ... read failed ... status` lines (`-8` = `ADL_ERR_NOT_SUPPORTED`, the ADLX gate) |
| `ADL` never initialises | DLL absent or a core ADL symbol is missing | Degrades silently: confirm it is the AMD driver's `System32\atiadlxx.dll` and reinstall the driver package. No missing-symbol log exists; after a successful load only per-channel `ADL {label} read failed` lines appear. |
| Fan 1 shows `-` | OD5 returned a percent speed type, or fan read is unsupported | Expected by design: only RPM is published, never a percent relabelled as RPM |
| CPU GHz is constant but plausible | no PawnIO/MSR driver; power-information fallback is nominal | `cpu_freq_source=power-information` is the proof; this is not a failure for AC4 |
| Power tile is `-` | OD5 contributes no power field; absent unless LHM reports one | Do not treat as failure; a source-reported 0 is not filtered, but ADL never invents a wattage |

## 6. Pass/fail checklist

Pass requires all five rows. Record the evidence path/value next to each.

| AC | Check | Pass condition | Evidence |
| --- | --- | --- | --- |
| AC1 | ADL clocks/temp + Windows Util | Clocks non-zero; temperature plausible; Windows Util moves under load | Monitoring tiles + absence of `ADL ... read failed` lines |
| AC2 | Identity | Board partner reads `XFX`; `[gpu] SUBSYS_88111EAE -> id=0x8811, vendor=0x1eae` present; Util is non-null | Dashboard + host log |
| AC3 | Used VRAM | VRAM in use is `GB` and matches Task Manager Dedicated GPU memory within jitter; the iGPU is not presented as dedicated VRAM | Monitoring vs Task Manager + live segment total |
| AC4 | CPU frequency | Core Frequency is plausible GHz and `cpu_freq_source` is logged | Monitoring + host log |
| AC5 | Honest absence | No fabricated 0/0.0; AMD power only from LHM (else `-`); fan only RPM (else `-`) | Tiles + log lines |

Overall: **PASS** when AC1-AC5 all pass; otherwise record the failing AC, the
triage row, and the captured transcript. Do not "fix" a failure by enabling a
hardware write.
