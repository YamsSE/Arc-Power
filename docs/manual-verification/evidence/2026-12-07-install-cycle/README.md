# Installer cycle evidence - 2026-12-07 (dev machine)

Captures from one interactive install/uninstall cycle run on 2026-12-07 on the
development desktop, **not** in a VM: the session reported `hypervisorPresent`
false and `virtualMachineHints` empty. The artifact under test was

- `dist/arcpower-1.4.0-native-20261207-gate/Arc-Power_Installer.exe`
- 46,402,224 bytes
- sha256 `ccf056509ee79b4ec50a9d3f424858e757faa7088cab05909cf8d7aa3ae3ae5d`

## This is diagnostic evidence, not the release gate

The cycle found no product defect, and every cleanup behaviour under test was
observed, with the two fixture and pre-existing-state caveats recorded in
`REPORT.md`. It is still diagnosis, not gate evidence. The gate is the pass
defined in [`../../installer.md`](../../installer.md): a person runs the full
checklist inside a disposable elevated VM that can be reverted, and that
recorded pass is what ships. Nothing here substitutes for it or shortens it.

## Scrubbing

These files were copied from the git-ignored
`dist/installer-live/gate-20261207-230252/` directory with the personal
identifiers replaced: the machine name became `<machine>`, and user-profile
paths became `C:\Users\<user>\...`, which covers the Windows account name.

The publisher string is not scrubbed. It reads `Arc Power ~ Yams` here, as it
does in `build/setup.nsi` and `src-tauri/tauri.conf.json`: it is the product brand and
is already public in the repository source, so masking it would cost
faithfulness without gaining privacy.

Hashes, byte counts, file counts, registry value names and values, timestamps
and pass/fail results are otherwise unmodified, and the JSON was not
reformatted. The unscrubbed originals - and the profile and cache archives,
which are deliberately not committed - remain in `dist/installer-live/` on the
machine that ran the cycle.

## Contents

| File | What it proves |
| --- | --- |
| `REPORT.md` | The cycle report: 11 checks with expected/observed/result, the two caveats, the data note, and the launch confirmation. |
| `pre-20261207-230303.json` | Pre-install baseline: no install tree, no HKLM/HKCU registration, no shortcuts or tasks, `%APPDATA%\ArcPower` at 60 files / 3,290,001 B, the artifact's hash and PE metadata, and `hypervisorPresent` false. |
| `installed-20261207-232556.json` | Post-install capture: 10 HKLM uninstall values including `DisplayVersion` 1.4.0 and the publisher, the executable's `CompanyName`, the planted HKCU legacy registration, Start Menu and Public Desktop shortcuts, and the cache sentinel gone. |
| `uninstalled-20261207-233015.json` | Post-uninstall capture: install tree, HKLM key, HKCU key, shortcuts and scheduled tasks gone; the profile reduced to the three keep-list entries. |
| `fixtures-planted.json` | The fixtures planted before install and their counts: cache sentinel (97 -> 98 files), the cache junction and its target marker, `logs\archive\note.txt`, and the HKCU legacy registration values. |
| `final-state.json` | State after evidence capture: the emptied cache directory removed, no Arc Power process, no tasks, and profile children equal to the keep list. |
| `drive-install.log` | Installer driver log: per-page control inventory, the clicks that advanced the wizard, the declared space required, and the exit. |
| `drive-uninstall.log` | Uninstaller driver log: page sequence, the cleanup checkbox reading 0 then 1 after the click, and the wizard closing. |
| `drive-uninstall.json` | The same uninstall run as structured page, message-box and checkbox state, with empty GUI-launch lists. |

Not copied: `backup\` (real profile and cache data), the `diagnostics\` driver
scripts, and the ad-hoc `*.ps1` scripts, none of which carry review value
beyond the logs above.

## Data and restore note

The uninstall was ticked for cleanup, so it applied the documented policy and
removed the real dev profile outside the keep list. A full pre-cycle backup was
taken first and used to restore the profile afterwards: 60 files / 3,290,001 B
were put back (`settings.json`, `game-profiles.json`, `game-sessions.json`,
`stability.json`, `profiles.json`, `recording-thumbnails\` and the top-level
`*.log` files), while `recording.json` stayed byte-identical at sha256
`190a474357d59dd7ef32436f013faeb75371647837a477966afb87fb66b4d35e`, and
`runtime-version.json` and `TuningQuarantine\` were left in place. The cache
was not restored; the application regenerates it.

`logs\` held no user data: `logs\archive\note.txt` was the planted recursive-walk
fixture.

`%APPDATA%\ArcPowerTauriCache` (382 files, 38,833,952 B) was outside the purge
and untouched, so this evidence says nothing about WebView2 data handling.