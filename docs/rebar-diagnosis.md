# ReBAR detection diagnosis

## Current model (v1.4): the OS-assigned BAR is primary

A functioning Resizable BAR is a PCI memory BAR whose size equals (or is a
large fraction of) the card's VRAM. The OS resource map therefore contains
direct evidence of ReBAR: the largest memory range the OS assigned to the
display adapter. The synthetic verdict is three-state:

- **on** — an assigned memory BAR at/above **2 GiB** was observed (or the
  DirectX full-VRAM probe proved a CPU-visible full VRAM window).
- **off** — the evidence agrees that the large window is absent: ConfigMgr's
  own resource map read a small range, **or** a plausible WMI range is small
  **and** the driver explicitly reports `supported=1, enabled=0` **and** the
  D3D12 probe is not positive.
- **unknown** — nothing could be read, the identity was ambiguous, or the
  observations conflict. `rebarActive` is `null`, never `false`.

A small BAR from **WMI alone is never "off"**. The WMI fallback is a string
identity join between two CIM classes; live on the owner's B580 (ReBAR
genuinely on) it returned `20971520` (20 MiB) while ConfigMgr returned the
real 16 GiB window, so it carries no verdict of its own.

### Sources, in order

1. **ConfigMgr allocated resources (native/Tauri).**
   `native_sysinfo.rs::config_manager_max_bar_bytes` locates the exact
   SetupAPI device-instance ID (`CM_Locate_DevNodeW`), opens its
   `ALLOC_LOG_CONF` with `CM_Get_First_Log_Conf`, and walks
   `CM_Get_Next_Res_Des(ResType_All)` + `CM_Get_Res_Des_Data`. The
   `MEM_DES`/`MEM_LARGE_DES` header returns the allocated base/end, so the
   largest range is read directly. This is the OS's own resource map, is
   available unelevated, and spawns no child process. It does not depend on
   the IGCL device-row join, so a missing/mismatched SetupAPI BDF no longer
   erases a real large-BAR assignment.
2. **WMI allocation join (fallback, and the Electron differential path).**
   `Win32_AllocatedResource` → `Win32_DeviceMemoryAddress` joined by exact
   `PNPDeviceID` (or the controller's `DeviceID`). The largest joined range
   is used. A missing/duplicated controller identity returns unknown.
3. **D3D12 full-VRAM helper (positive only).** A CPU-visible full VRAM heap
   is direct positive evidence and outranks the driver flag.

### Precedence rule

```
ConfigMgr or WMI BAR >= 2 GiB                     -> on      (wins over driver false)
D3D12 full-VRAM probe positive                    -> on      (wins over a small BAR)
ConfigMgr read succeeded, largest range < 2 GiB   -> off     (authoritative resource map)
WMI range in [256 MiB, 2 GiB) + driver == false   -> off     (independent agreement)
WMI range in [256 MiB, 2 GiB) + driver true/null  -> unknown (conflict, never off)
WMI range < 256 MiB                               -> no observation at all
no BAR observed, driver == true                   -> on      (igcl, positive only)
no BAR observed, driver == false                  -> unknown (never off)
no BAR observed, driver unreadable                -> unknown
ambiguous adapter identity                        -> unknown
integrated GPU (no dedicated BAR)                 -> unknown (a small aperture is not "off")
```

**WMI plausibility floor:** a joined WMI range below **256 MiB** (the legacy
BAR ceiling) is treated as *no observation*, not as a small-BAR sighting - it
is far more likely a legacy subrange or a mis-join than a real window. It is
excluded from `rebarBarBytes` too; the raw value still appears as
`wmiBarBytes=` in the diagnostic line.

The IGCL `ctlPciGetProperties` `supported/enabled` bytes are corroboration
only. The field is frequently unpopulated on drivers other than the one
originally verified, so `supported=1, enabled=0` alone can no longer produce
"off"; it only closes an independently observed small WMI range. Everything
else it reports is logged and never decides the pill.

### Threshold

`REBAR_LARGE_BAR_THRESHOLD_BYTES = 2 GiB` (native
`native_sysinfo.rs`, renderer differential `sysinfo.js`).

A legacy non-resizable BAR tops out at 256 MiB; every shipping ReBAR-capable
part (8/12/16 GB) maps a multi-GiB window. 2 GiB separates them with a wide
margin. `VRAM / 2` was rejected because Windows routinely reports the wrong
VRAM (32-bit `AdapterRAM` saturation, missing registry value), and a wrong
VRAM must never move the threshold under a real ReBAR window.

### Diagnostics

Every native sysinfo collection **appends** one line per adapter to
`%APPDATA%\ArcPower\rebar-diagnostic.log`. The previous implementation used
`std::fs::write`, which truncates: on a hybrid iGPU+dGPU machine only the
last adapter's line survived - exactly the machines most likely to be
affected.

The file is append-only and self-bounded:

- one fixed path, because the support bundle (`diagnostics.rs`) tails this
  exact name; one file per adapter instance id would scatter the evidence;
- one session header per process (Unix timestamp + app version), re-emitted
  after a rotation;
- at **256 KiB** the live file is renamed to `rebar-diagnostic.log.1`
  (single backup, so the pair is capped at 2x) and a fresh session starts.

```
=== ReBAR diagnostic session unix=1765021200 app=1.4.0 ===
adapter="Intel(R) Arc(TM) A770 Graphics" pnp=PCI\VEN_8086&DEV_56A0&... verdict=on source=configmgr largestBarBytes=17179869184 configManagerBarBytes=Some(17179869184) wmiBarBytes=None driver=supported=1 enabled=0 d3d12=none
adapter="Intel(R) UHD Graphics 770" pnp=PCI\VEN_8086&DEV_4680&... verdict=unknown source=none largestBarBytes=None configManagerBarBytes=None wmiBarBytes=None driver=... d3d12=none
```

The same information is on `sysinfo.videoControllers[]`:
`rebarActive`, `rebarSource` (`configmgr`/`wmi`/`d3d12`/`igcl`/null),
`rebarBarBytes`, and `rebarDriver` (the raw driver answer or the failure
reason). One field report line now says whether the OS or the driver decided,
what BAR size was seen, and what the driver returned.

### Mock

`RID_MOCK_REBAR_ENABLED` exercises all three states:
`1` (default) → driver on, `0` → driver off, `unknown` → unpopulated
(both flags null, `createDriverReBar` returns null). The Electron
`applyDriverReBar` seam mirrors the native rule: `true` promotes an
uncontradicted unknown row, `false` turns a row off only when
`applyAllocatedBar` attached a plausible small WMI range (kept in-process as a
non-enumerable `_wmiBarBytes`, so it never crosses IPC), and a conflict stays
unknown. Full-VRAM evidence passes `force: true` and wins outright.

## History (superseded)

The earlier pass made `ctlPciGetProperties.resizable_bar_enabled` primary
after live-verifying it on one A770. It reads correctly on that card but is
unpopulated on many others: a driver `false` short-circuited the fallbacks
and hid a genuinely assigned 8/12/16 GiB BAR. The WMI-only pass that preceded
it failed in the opposite direction (small/omitted ranges were treated as
unknown). Both are replaced by the three-state OS-BAR-first rule above.

## Still needs hardware confirmation

Only these points cannot be proved from fixtures/unit tests:

1. `CM_Get_First_Log_Conf(ALLOC_LOG_CONF)` returns a memory log config for
   display adapters under a **non-elevated** token on A-series, B-series, and
   OEM/older Intel drivers. If a driver exposes no allocated log config, the
   WMI fallback still runs; report that adapter's `rebar-diagnostic.log` line.
2. ConfigMgr's `MEM_DES`/`MEM_LARGE_DES` header carries the allocated
   range on cards that expose a large BAR via the "Large Memory Range"
   device-manager view (expected, per the Windows devcon sample).
3. The exact BAR size reported by ConfigMgr versus GPU-Z/IGS on each driver
   family (should be the VRAM size; the threshold tolerates any value
   ≥ 2 GiB).
4. A multi-GPU / hybrid laptop where one adapter is ReBAR-capable and one is
   not: each row must keep its own verdict (identity is per PNP instance),
   and the appended log must show one line per adapter under one session
   header. No machine here has two present display adapters, so the
   multi-adapter append path is proven by fixture tests only.
5. An A-series or OEM-driver machine where ReBAR is genuinely **off**:
   `supported=1, enabled=0` plus a plausible 256 MiB-2 GiB WMI range is the
   only fixture-level path to "off", and no fixture proves a real driver
   reports the small window (rather than a WMI mis-join).

If a field report still shows gray, capture every adapter line from
`rebar-diagnostic.log` plus the GPU-Z/IGS ReBAR badge and the driver version.
