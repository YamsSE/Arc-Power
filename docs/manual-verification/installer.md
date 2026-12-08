# Manual verification: Arc Power installer and uninstaller

This is the human gate for the standard per-machine setup (`build/setup.nsi`,
compiled by `scripts/build-nsis-setup.mjs`). The setup compiles in packaging.
One interactive install/uninstall cycle has run on the dev machine against a
pre-final artifact (`dist/installer-live/`, not in git); that is diagnosis, not gate
evidence, so this checklist is still how the current source gets its first
recorded pass. It is also the evidence artifact for the installer closeout:
every row is filled by a person inside a disposable elevated VM, and the
collected JSON is committed beside this file.

Read-only facts are collected by
[`installer-evidence.ps1`](./installer-evidence.ps1). It never launches the
installer, never launches the uninstaller, and cannot write machine state. The
human actions, in order, are the rows below.

**Approved phasing.** This pass covers install, reinstall, silent `/S /D=`
update, data preservation, interactive/silent/in-place uninstall, refusals and
the opt-in cleanup. The live update round trip (INS-09) is blocked until signing
(INS-08) exists; `ARC_POWER_SIGN` plumbing is not implemented yet. Sections 13
and 14 are recorded as blocked, not skipped quietly.

## Session

| Field | Value |
| --- | --- |
| Date and time (start/end, timezone) | |
| Operator | |
| VM name / host hypervisor | |
| `Manufacturer` | |
| `Model` | |
| `HypervisorPresent` (from verifier JSON) | |
| Windows build (from verifier JSON) | |
| Installer path + sha256 | |
| Portable path + sha256 | |
| Arc Power host version | expected `1.4.0` |
| Install dir used | expected `C:\Program Files\Arc Power` |

Every observation belongs to one session. If the VM is reverted, start a new
session: a JSON record whose `capturedAt` predates the action it claims to
prove is not evidence.

## Artifact provenance

The current artifact is
`dist/arcpower-1.4.0-native-20261208-art/Arc-Power_Installer.exe`
(47,074,325 bytes, sha256
`19b42c6d74ced3fea3b4aa4c817e9fe6490f407f5e19c8f78a0081a82967a310`). It was
compiled from the current `build/setup.nsi` and the regenerated per-DPI art
with `makensis /V2 /WX` (exit 0, no warnings) over the same
`dist/arcpower-1.4.0-native-20261207-gate/win-unpacked` payload, so it carries
both the setup edits this checklist depends on (checked recursive cache and
profile walk, app-answered cleanup decision, bounded cleanup restore) and the
DPI art fix. Its payload `CHANGELOG.md` is byte-identical to the repository copy
(39,681 bytes, sha256
`d1ee2695404a9ea43ef0bc44a9c9816eb943d8bfc742365fdfcb6e9c712b9168`), because the
payload did not change. That is the provenance this pass records in the session
header. The 2026-12-07 dev-machine cycle behind the evidence folder ran the
earlier gate binary, so it is diagnostic for the setup logic only; it proves
nothing about the DPI art.

Three earlier binaries are **superseded - do not use**:

- `dist/arcpower-1.4.0-native-20261207-gate/Arc-Power_Installer.exe`
  (46,402,224 bytes, sha256
  `ccf056509ee79b4ec50a9d3f424858e757faa7088cab05909cf8d7aa3ae3ae5d`). It
  carries the setup logic this checklist depends on and is the binary the
  2026-12-07 evidence folder ran, but it predates the DPI art fix: that level
  table derived the 120/144/192 sizes from a ratio instead of consulting the
  dialog manager, so its header and sidebar are the wrong size at every
  scaling above 100% (the 150% header is 17 px shorter than the control and the
  200% header 25 px wider, which cropped the accent strip). Keep it only for
  historical comparisons.
- `dist/_superseded/arcpower-1.4.0-native-20261207-final/Arc-Power_Installer.exe`
  (46,378,078 bytes, sha256
  `54f9cf22d9ad5e4beffccfa228e0a083565119320d3711062ecaaa5468175001`). It has the
  setup code this checklist depends on, but its release notes are stale: it was
  built before the last three `CHANGELOG.md` corrections (the internal-path
  citation, the antecedent scope, and the code-signing status), and its payload
  `CHANGELOG.md` still carries the old text (39,507 bytes, sha256
  `1652aa9c0ee70c01ce15567dfa3cb318bd33977f7c7a170c82f8e877561ae55b`). The size
  and hash are recorded here only so an operator can recognise the file and set
  it aside.
- `dist/_superseded/nsis-setup/Arc-Power_Installer.exe` (46,323,598 bytes, sha256
  `3e37a20c429f859efb5409962aee34bda9f69d0bc8fc64b60e470acf31aee934`). It
  predates those edits; its hash staying the same while the source changed proves
  one thing only: the file was not overwritten. It is **not** evidence that the
  current source reproduces that binary.

## How this gate is enforced

The pass runs only in a **disposable elevated VM** that can be reverted to a
snapshot, and only a person launches the installer or the uninstaller there.
Nothing in `test/`, `scripts/`, `build/`, `mock/` or `.opencode/` may invoke
`Arc-Power_Installer.exe`, `uninstall.exe` or any other operation that installs
or removes software, and no automation requests elevation. The verifier is
read-only: it reads registry values, directory facts, shortcut targets and
hashes, and writes one JSON document of its own. The dev host is never a target:
it is a working machine whose install state, stale registrations and app data
change during development, so nothing observed there proves anything about the
setup.

Two framing corrections matter for reading the results, because earlier research
had them wrong:

1. **`_?=` is NSIS in-place uninstaller mode, not a repair verb.** The setup
   writes `NoModify=1` and `NoRepair=1` (`build/setup.nsi:608-609`), so Apps &
   features offers no Modify and no Repair action. `uninstall.exe _?=<dir>` runs
   the uninstaller from its own folder without a temp copy; it is the mode
   section 8 exercises. There is no repair path to test, and the path a user
   actually has after a failed install is **reinstall over the existing
   install** (section 3), which the setup supports by reusing `InstallLocation`.
2. **`%APPDATA%\ArcPowerTauriCache` is WebView2 user data, not a cache.** It is
   the Tauri/WebView2 data directory
   (`builder.data_directory(...ArcPowerTauriCache)` at `src-tauri/src/main.rs:5294`
   and `:6174`), and it holds durable renderer settings that live in
   `localStorage`: the hidden-tabs key
   `arcpower.hiddenTabs.v1` (`src/renderer/pure/hidden-tabs.ts`). Purging it
   loses the user's layout. The approved rule (D-4) is that it is removed on
   uninstall **only** under the opt-in "Also remove my settings and profiles"
   switch and **never** at install. That switch does not remove it yet: INS-05
   is not implemented, so today the folder always survives both install and
   uninstall. Section 10 records the residue; it must not be read as a pass for
   removal that was never implemented.

The setup purges one real cache: `%APPDATA%\ArcPowerCache`. It is disposable
and is not the WebView2 data directory. Both purges (install and uninstall) call
the same checked walk, `build/setup.nsi:350-477`: the shared bodies
`ARC_POWER_PURGE_TREE_IMPL` and `ARC_POWER_PURGE_USER_CACHE_IMPL` plus the
`arcPowerPurgeUserCache` and `un.arcPowerPurgeUserCache` entry points (NSIS
refuses a plain function call from the Uninstall section), invoked at `:487` and
`:905`. It switches to
`SetShellVarContext current` for the deletion and restores `all` immediately.
That switch is the fix for a real defect: under the all-users context `$APPDATA`
is `C:\ProgramData` (the NSIS documentation, §4.2.3), so the purge silently
removed nothing while the user's cache survived.

The purge is a checked recursive walk, not `RMDir /r`: the path is
user-controlled and the setup runs as administrator, so a junction planted at any
depth would redirect a recursive delete to an arbitrary target. Every entry is
tested with `GetFileAttributesW & 0x400` before it is deleted or descended into,
the depth is capped at 32, a reparse point at the cache root skips the whole
purge, and the root is removed only when the walk left it empty (Known limits 3;
the residual time-of-check/time-of-use window is stated there too).
`%APPDATA%\ArcPowerTauriCache` is outside both purges. The uninstaller's "current
user" is the **elevating** account (see Known limits 5), so a standard user who
authenticates UAC with another administrator's credentials does not get their own
cache cleaned.

## Snapshots and the reset command

Revert the VM between destructive sections rather than improvising repairs.
Three states are enough:

- **S0 clean** - no Arc Power install, no registration, no profile.
- **R1 installed** - the reset command below, from an elevated prompt:

  ```powershell
  & "<artifact dir>\Arc-Power_Installer.exe" /S /DESKTOPSHORTCUT /D=C:\Program Files\Arc Power
  ```

  `/D=` is last and unquoted; NSIS takes the rest of the command line as the
  directory, spaces included. `/DESKTOPSHORTCUT` makes the silent install create
  the desktop shortcut the uninstall sections assert on. This command is also
  the first half of the auto-update path, so every run exercises it.
- **S1 data** - R1 plus the profile and renderer settings described in section 5.

`R1` must exit 0 and print nothing. It is a setup run, so it is launched by the
operator, never by a script.

## Running the verifier

From the repository root in the VM, for each phase:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\docs\manual-verification\installer-evidence.ps1 -Phase pre -InstallerPath "<artifact dir>\Arc-Power_Installer.exe"
powershell -NoProfile -ExecutionPolicy Bypass -File .\docs\manual-verification\installer-evidence.ps1 -Phase installed -InstallerPath "<artifact dir>\Arc-Power_Installer.exe" -ExpectVersion 1.4.0
powershell -NoProfile -ExecutionPolicy Bypass -File .\docs\manual-verification\installer-evidence.ps1 -Phase legacy -InstallerPath "<artifact dir>\Arc-Power_Installer.exe"
powershell -NoProfile -ExecutionPolicy Bypass -File .\docs\manual-verification\installer-evidence.ps1 -Phase uninstalled -InstallerPath "<artifact dir>\Arc-Power_Installer.exe"
```

Each run prints a markdown table and writes
`docs\manual-verification\evidence\<phase>-<yyyyMMdd-HHmmss>.json` (pass
`-OutDir` to write elsewhere). Exit code 0 means the collection succeeded - it
does not mean the install passed; judge from the fields. A non-zero exit means
the phase name was rejected or the output document could not be written, and the
error text says which.

The collector's read-only property is checkable, not asserted:

```powershell
Select-String -Path .\docs\manual-verification\installer-evidence.ps1 -Pattern 'Set-ItemProperty|New-ItemProperty|Remove-ItemProperty|Set-Item|New-Item|Remove-Item|reg add|reg delete|schtasks /Create|schtasks /Delete|Set-Acl|Start-Process|Invoke-Expression'
```

No match is expected. `Get-*`, `Test-Path`, `Get-FileHash`, registry value reads
and `Get-ScheduledTask` are the whole command surface; the only write is the
evidence document, through `System.IO`.

## 0. Pre-flight

Start from **S0**. The verifier's first run is the baseline every later phase is
compared against.

| Step | Command or action | Expected | Observed | Evidence (file/JSON field/screenshot) | Pass/Fail |
| --- | --- | --- | --- | --- | --- |
| 0.1 | Create/restore the VM snapshot for S0; confirm the VM is disposable and this is not the dev host | `computerName` differs from the dev host | | verifier `computerName` | |
| 0.2 | Run `-Phase pre` with `-InstallerPath` | exit 0; JSON written | | `pre-*.json` path | |
| 0.3 | Read `expectedCleanState` from the JSON | `installDirAbsent`, `hklmUninstallAbsent`, `hkcuLegacyAbsent`, `startMenuShortcutAbsent`, `desktopShortcutAbsent`, `scheduledTasksAbsent` all `true` | | `checks.expectedCleanState.*` | |
| 0.4 | `Test-Path "$env:ProgramFiles\Arc Power"`; `reg query "HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Arc Power"`; `reg query "HKCU\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Arc Power"` | folder absent; both queries report "unable to find" | | command transcripts | |
| 0.5 | Record the account and token: `whoami`, `whoami /groups \| findstr /i "S-1-16-12288"` | the operator is a local administrator in the elevated token (`isElevated=true`) | | `isElevated`, `userName` | |
| 0.6 | `Get-FileHash -Algorithm SHA256 "<installer>"` and `"<portable>"` | match the sha256 values in the session header | | hash outputs | |
| 0.7 | Record `%APPDATA%\ArcPower`, `%APPDATA%\ArcPowerCache`, `%APPDATA%\ArcPowerTauriCache` presence first; they are absent on a clean profile (present-but-empty is acceptable if the VM image already ran Arc Power; record it). Then plant the install-purge sentinel: `New-Item -ItemType Directory -Force "$env:APPDATA\ArcPowerCache" \| Out-Null; Set-Content "$env:APPDATA\ArcPowerCache\sentinel.txt" "pre-install"` | the recording above is taken before the command; the command then creates `%APPDATA%\ArcPowerCache\sentinel.txt`, which is the only evidence for 2.10 because an absent folder proves nothing if it never held a file | | `appData.*`; `Test-Path "$env:APPDATA\ArcPowerCache\sentinel.txt"` true | |
| 0.8 | Record Defender/AV status and whether real-time scanning is on | record only; do not disable security software | | screenshot / `Get-MpComputerStatus` | |
| 0.9 | Confirm `hypervisorPresent` and the Windows build | `hypervisorPresent` `true` on a Hyper-V/VMware/VirtualBox guest and `virtualMachineHints` non-empty | | `hypervisorPresent`, `virtualMachineHints`, `windowsBuild` | |
| 0.10 | Confirm no Arc Power process is running (`tasklist \| findstr /i "Arc Power"`) | no match | | tasklist output | |

## 1. Interactive install

| Step | Command or action | Expected | Observed | Evidence (file/JSON field/screenshot) | Pass/Fail |
| --- | --- | --- | --- | --- | --- |
| 1.1 | Launch the installer from Explorer (double-click). Never from a script | UAC prompt; after Yes, the native light welcome page "Welcome to Arc Power": white page body, black Segoe UI text, the retained dark brand sidebar image on the left, themed (not classic beige/grey) Next and Cancel buttons | | screenshot of welcome page; UAC prompt | |
| 1.2 | Welcome page: Next | native directory page, prefilled `C:\Program Files\Arc Power`; the retained dark brand header image and a themed (not classic) Browse button | | screenshot | |
| 1.3 | Directory page: leave the default, Next | overclocking risk notice page with an unticked, themed checkbox | | screenshot | |
| 1.4 | Risk page: press Next **without** ticking | message "You must acknowledge the overclocking risk notice before you can install Arc Power."; the page stays | | screenshot; no files written yet | |
| 1.5 | Tick "I understand and accept the overclocking risk", Next | install progress with a native themed progress bar, no error dialog | | screenshot of the progress page | |
| 1.6 | Finish page | native finish page; "Create a desktop shortcut" and "Launch now" are themed checkboxes, both checked; the primary button reads "Finish" | | screenshot | |
| 1.7 | Click Finish with both checked | Arc Power launches; nothing else appears | | screenshot / process list | |
| 1.8 | In the app: hide the **Profiles** sidebar tab; then close the app | the tab disappears and the choice persists | | screenshot of the sidebar; later sections read it back from `%APPDATA%\ArcPowerTauriCache` | |
| 1.9 | Run `-Phase installed -ExpectVersion 1.4.0` | exit 0; `expectVersionMatched=true` | | `installed-*.json` | |
| 1.10 | Display scaling: set the VM to **150%** (Settings -> Display -> Scale), sign out and back in so the wizard picks it up, then repeat welcome -> finish (double-click the installer again; a reinstall over the existing install is the supported path in section 3) and the uninstaller pages in 6.1-6.3 | every label fully visible: no clipped or overlapping text at 150%; the header band and the sidebar bitmap are pixel-sharp, not resampled: at 150% the setup must load its 250 × 109 header and 273 × 603 sidebar variants, so edges and lettering have no nearest-neighbour stepping (a resampled blit, a white band beside the art, or a clipped/missing accent strip fails this row; 150% is the derived row, so check the gradient strip at the art's right edge specifically); buttons, checkboxes and the progress bar stay natively themed (not classic beige/grey); nothing runs off-screen. Then inspect the installed `uninstall.exe` manifest resource (for example `mt.exe -inputresource:"C:\Program Files\Arc Power\uninstall.exe;#1" -out:uninstall.manifest`) and record whether it carries `dpiAware`: `ManifestDPIAware true` is set for the setup (`build/setup.nsi:28`), so inheritance into the uninstaller is plausible but unproven. Set scaling back to 100% and re-run `-Phase installed` so section 2 starts from the post-reinstall state | | screenshots of each page at 150%; manifest output for `uninstall.exe` | |

**High-DPI art (row 1.10).** The installer embeds one header/sidebar pair per
standard Windows scaling: 96, 120, 144, 168 and 192 DPI (100/125/150/175/200%),
plus two navy bleed pixels on the right and bottom of each. The pixel sizes
come from the dialog manager, not from a ratio. The setup's own IDD_INST
template (331 × 222 dialog units, `SetFont "Segoe UI" 9`, control 1046 at
100 × 35 and the sidebar static at 109 × 193) is loaded, its font point size is
rewritten to the pixel height the target DPI produces, and the dialog is created
hidden in a per-monitor-v2-aware process; the control rects are then read with
`GetClientRect`/`MapDialogRect`. 96 DPI reproduces 175 × 66 / 191 × 362 exactly,
which is the calibration; 120, 168 and 192 measured 200 × 88 / 218 × 483,
300 × 131 / 327 × 724 and 325 × 140 / 354 × 772. The 144 DPI row
(250 × 109 / 273 × 603) is **derived, not measured**: a 96 DPI host cannot ask
a dialog template for an 18 px font (13 pt builds 17 px, 14 pt builds 19 px) and
`WM_SETFONT` does not move a dialog's dialog-unit base, so that row comes from
the same rule after the rule reproduced all 15 measurable point sizes. Level
table and method live in `scripts/build-installer-art.mjs`.

The selection takes the largest level the system DPI has already reached, so
each standard scaling fits exactly. Three limits are accepted; judge them, do
not report them as new defects:

- **Above 200%** the 200% art is used, which leaves a page-coloured band to the
  right of the header and below the sidebar.
- **A custom scaling between two levels** (for example 110%) uses the level
  below it and shows the same, smaller band. The alternative is the next size
  up, which crops the accent strip off the art's right edge; a band is the
  better artifact.
- **A failed DPI probe** leaves MUI's frozen 150 × 57 / 164 × 314 pair in place.
  That pair is smaller than the control at 96 DPI and above - 25 × 9 and
  27 × 48 px short already at 100% scaling - so the same band appears at every
  accepted scaling. A probe below 96 DPI takes this path too: below 96 the
  level-1 art would be larger than the control, so the control would crop the
  accent strip, and Windows offers no scaling below 100%. It is the fail-closed
  path: no stretched blit, but not a filled control either.

**Progress bar and "Show details" (rows 1.5, 1.10).** The criteria stay as
written: both controls are drawn by comctl32 v6 under the active visual style.
"Show details" has no NSIS theming lever - it is the instfiles page's built-in
`PUSHBUTTON` (control 1027), for which MUI2 only fetches a handle. The only
option is `ShowInstDetails nevershow`, which hides the button entirely and with
it the per-file log; do not add it just to make the page look uniform.

## 2. HKLM, hash and shortcut inspection

This is the per-machine contract: one HKLM registration, one install tree, one
Start Menu shortcut, an opt-in desktop shortcut.

| Step | Command or action | Expected | Observed | Evidence (file/JSON field/screenshot) | Pass/Fail |
| --- | --- | --- | --- | --- | --- |
| 2.1 | `reg query "HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Arc Power"` | exactly ten values: `DisplayName`, `DisplayVersion`, `Publisher`, `InstallLocation`, `DisplayIcon`, `UninstallString`, `QuietUninstallString`, `NoModify`, `NoRepair`, `EstimatedSize` | | verifier `hklmUninstallKey.values` (name, kind, value) | |
| 2.2 | Read the values | `DisplayName` `Arc Power`; `DisplayVersion` `1.4.0`; `Publisher` `Arc Power ~ Yams`; `InstallLocation` `C:\Program Files\Arc Power`; `DisplayIcon` `"C:\Program Files\Arc Power\Arc Power.exe"`; `UninstallString` `"C:\Program Files\Arc Power\uninstall.exe"`; `QuietUninstallString` the same plus ` /S` | | JSON as above | |
| 2.3 | Check `NoModify`/`NoRepair` kinds and data | both `REG_DWORD`, both `0x1` | | `checks.registration.noModify/noRepair` | |
| 2.4 | Apps & features -> find Arc Power | one entry, publisher Arc Power ~ Yams, version 1.4.0, size non-zero; **no** Modify and **no** Repair action (Uninstall only) | | screenshot of the Apps & features entry and its menu | |
| 2.5 | `EstimatedSize` | `REG_DWORD`, approximate KB of the install tree (within about 10% of `installTree.directory.bytes / 1024`) | | JSON `EstimatedSize`, `installTree.directory.bytes` | |
| 2.6 | Hash the installed executable | equals `installTree.exe.sha256`; compare it with the payload `Arc Power.exe` hash | | `installTree.exe.sha256` | |
| 2.7 | `Test-Path` the install tree | `Arc Power.exe`, `uninstall.exe`, `resources\` (148 files), `CHANGELOG.md` present; `compatibility-backend\` absent (native-only payload) | | `installTree.*`, `checks.installedTree.*` | |
| 2.8 | Inspect both shortcuts | `C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Arc Power.lnk` and `C:\Users\Public\Desktop\Arc Power.lnk` exist and target `C:\Program Files\Arc Power\Arc Power.exe` | | `shortcuts.*.targetPath` | |
| 2.9 | Confirm the stale HKCU registration is gone | `hkcuLegacyPresent=false` | | `checks.legacyRegistration.hkcuPresent` | |
| 2.10 | Confirm the disposable cache was purged and the WebView2 data directory was not | the `%APPDATA%\ArcPowerCache\sentinel.txt` planted in 0.7 is gone and its folder is absent (install purge, `build/setup.nsi:487`); `%APPDATA%\ArcPowerTauriCache` exists (created by the app in 1.7) and is not emptied by the installer | | `Test-Path "$env:APPDATA\ArcPowerCache\sentinel.txt"` false and `appData.disposableCache.exists` false; `appData.webviewUserData.fileCount` | |
| 2.11 | Open the installed `Arc Power.exe` -> Properties -> Details | **Company name** is `Arc Power ~ Yams` and a **Copyright** line exists (not blank, not `R.ID`); this is the field the rebrand complaint was about, so `ProductName` alone is not enough | | `installTree.exe.companyName`, `installTree.exe.legalCopyright` | |

## 3. Reinstall over an existing install

The supported recovery path, because there is no Repair action (see the framing
corrections). `_?=` is not involved here.

| Step | Command or action | Expected | Observed | Evidence (file/JSON field/screenshot) | Pass/Fail |
| --- | --- | --- | --- | --- | --- |
| 3.1 | Record the current state: `-Phase installed` again, and note `appData.webviewUserData.fileCount/bytes` | JSON saved as the "before" record | | two `installed-*.json` files, before and after | |
| 3.2 | Double-click the installer again | welcome page; directory page prefilled with the **existing** `InstallLocation` (`build/setup.nsi:333-347`) | | screenshot | |
| 3.3 | Tick the risk notice; on the finish page **untick** "Create a desktop shortcut"; Finish | install completes without error dialogs | | screenshot | |
| 3.4 | Check the desktop shortcut | `C:\Users\Public\Desktop\Arc Power.lnk` is gone (finish-page unchecked path, `build/setup.nsi:308-319`) | | `Test-Path`; `checks.shortcuts.publicDesktop=false` | |
| 3.5 | Check the Start Menu shortcut | still present (always recreated) | | `checks.shortcuts.startMenu=true` | |
| 3.6 | Launch Arc Power from the Start Menu | Profiles is still hidden - the reinstall did not purge renderer state | | screenshot; `%APPDATA%\ArcPowerTauriCache` still populated | |
| 3.7 | `reg query` the uninstall key and count entries in Apps & features | still one entry, still ten values, `DisplayVersion` unchanged | | `-Phase installed` JSON; screenshot | |
| 3.8 | Compare the before/after JSON | no duplicate registration, no duplicated shortcuts; `hklm.valueCount` stays 10 | | the two JSON files | |
| 3.9 | Restore the desktop shortcut for the following sections | run R1 (silent, `/DESKTOPSHORTCUT`) or tick the box on a third interactive run | | `-Phase installed` shows `publicDesktop=true` | |

## 4. Silent upgrade with `/S /D=`

Run this from **S0**, not from a machine that still has the section 1-3 install:
two parallel installs share one HKLM registration, so mixing them would make the
uninstall sections ambiguous.

| Step | Command or action | Expected | Observed | Evidence (file/JSON field/screenshot) | Pass/Fail |
| --- | --- | --- | --- | --- | --- |
| 4.1 | Revert to S0; `-Phase pre` | clean-state checks all `true` | | `pre-*.json` | |
| 4.2 | Elevated: `& "<artifact>" /S /D=D:\ArcPowerLab`, `/D=` last and unquoted | no UI at all, no pages (silent skips the risk page and defaults it to acknowledged), exit code 0 within about 60 s | | `$LASTEXITCODE`; no window | |
| 4.3 | `-Phase installed -ExpectVersion 1.4.0` | `installDir` facts point at `D:\ArcPowerLab`; `expectVersionMatched=true` | | JSON | |
| 4.4 | `reg query` the uninstall key | `InstallLocation` is `D:\ArcPowerLab`; the ten values are otherwise identical | | JSON `hklmUninstallKey` | |
| 4.5 | Check shortcuts | Start Menu shortcut targets `D:\ArcPowerLab\Arc Power.exe`; **no** desktop shortcut (silent without `/DESKTOPSHORTCUT`, `build/setup.nsi:534-550`) | | `checks.shortcuts.*` | |
| 4.6 | Elevated: `& "<artifact>" /S /DESKTOPSHORTCUT /D=D:\ArcPowerLab` | exit 0; the desktop shortcut appears this time (explicit switch) | | `Test-Path`; screenshot | |
| 4.7 | Delete the desktop shortcut by hand, then run the same `/S /D=` command **without** `/DESKTOPSHORTCUT` | shortcut stays absent - a silent update never resurrects a shortcut the user deleted | | two `-Phase installed` snapshots | |
| 4.8 | Elevated: `& "D:\ArcPowerLab\uninstall.exe" /S` | exit 0; registration, folder and shortcuts gone; profile untouched | | `-Phase uninstalled` | |
| 4.9 | If step 4.8 leaves anything behind, capture it | record the exact leftovers; do not repair by hand | | `checks.absence.*`, `%TEMP%` listing | |

## 5. Data preservation

| Step | Command or action | Expected | Observed | Evidence (file/JSON field/screenshot) | Pass/Fail |
| --- | --- | --- | --- | --- | --- |
| 5.1 | From R1, create the profile: `%APPDATA%\ArcPower\settings.json`, a `logs\` folder with one file, `recording.json` pointing at `D:\Clips` (outside the profile), `runtime-version.json`, a `TuningQuarantine\` folder, and a junk file `scratch.tmp` | all created | | directory listing | |
| 5.2 | Put a sentinel file in the disposable cache: `%APPDATA%\ArcPowerCache\sentinel.txt` | created; this is the proof for 5.7, since an empty folder cannot show whether the purge ran | | directory listing | |
| 5.3 | Apply a renderer setting: hide the Profiles sidebar tab | the tab disappears | | screenshot | |
| 5.4 | Note `appData.webviewUserData.*` with `-Phase installed` | baseline recorded (file count and bytes) | | `installed-*.json` | |
| 5.5 | Run R1 (`/S /DESKTOPSHORTCUT /D=C:\Program Files\Arc Power`) | exit 0 | | `$LASTEXITCODE` | |
| 5.6 | Recheck the profile | every file from 5.1 still present with the same content; `recording.json` unmodified | | file listing + hashes | |
| 5.7 | Recheck the disposable cache | `%APPDATA%\ArcPowerCache` and the 5.2 sentinel are gone (install purge, `build/setup.nsi:487`). A surviving sentinel means the purge ran in the all-users context and did nothing: record it as a failure, not a pass | | `Test-Path "$env:APPDATA\ArcPowerCache\sentinel.txt"` false; `appData.disposableCache.exists=false` | |
| 5.8 | Recheck the WebView2 data directory | still present; the app still opens with Profiles hidden | | `appData.webviewUserData.*`; screenshot | |

## 6. Interactive uninstall

Start from R1 with the section 5 data in place.

| Step | Command or action | Expected | Observed | Evidence (file/JSON field/screenshot) | Pass/Fail |
| --- | --- | --- | --- | --- | --- |
| 6.1 | Apps & features -> Arc Power -> Uninstall, confirm the UAC prompt | uninstaller welcome page in the native light look - white page body, black Segoe UI text, the retained dark brand sidebar, themed (not classic beige/grey) Next and Cancel buttons | | screenshot | |
| 6.2 | Welcome -> Next | options page, same native light/themed look (white body, black text, themed checkbox); "Also remove my settings and profiles" **unticked**; the page body reads "Arc Power will be removed from this computer. Your settings and profiles are kept unless you choose to remove them below." and the page does **not** name the keep-list - that claim is checked in section 10, not here | | screenshot | |
| 6.3 | Before clicking Uninstall, plant the uninstall-purge sentinel again: `New-Item -ItemType Directory -Force "$env:APPDATA\ArcPowerCache" \| Out-Null; Set-Content "$env:APPDATA\ArcPowerCache\sentinel.txt" "pre-uninstall"`. Leave the box unticked, click Uninstall | native themed progress page, then a native light finish page (themed button, no classic controls); no error dialog | | screenshot; `Test-Path` before the click | |
| 6.4 | Close the uninstaller, wait ~20 s, then run `-Phase uninstalled` | exit 0; every `absence.*` flag `true` except any recorded leftovers | | `uninstalled-*.json` | |
| 6.5 | `Test-Path "$env:ProgramFiles\Arc Power"`; `reg query HKLM...\Arc Power`; check Start Menu and Public Desktop | folder absent; key absent; both shortcuts absent | | JSON `absence.*` | |
| 6.6 | Check `%TEMP%` | no `ArcPower-uninstall-cleanup.cmd` left behind | | `tempLeftovers.cleanupCommand.exists=false` | |
| 6.7 | Check `%APPDATA%\ArcPower` | still present; all section 5 files and folders still there (the opt-in was unticked) | | `appData.profile.*` | |
| 6.8 | Check the disposable cache | `%APPDATA%\ArcPowerCache` is gone, sentinel included (uninstall purge, `build/setup.nsi:905`); this purge is unconditional, unlike the opt-in profile cleanup. A surviving sentinel means the purge ran in the all-users context | | `Test-Path "$env:APPDATA\ArcPowerCache\sentinel.txt"` false; `appData.disposableCache.exists=false` | |
| 6.9 | Check `%APPDATA%\ArcPowerTauriCache` | still present, still large; this is the known residue, not a failure of this row | | `appData.webviewUserDataFileCount`, `...ResidueBytes` | |
| 6.10 | Confirm the app data survives a reinstall: run R1 again and launch the app | Profiles is still hidden | | screenshot; `-Phase installed` | |

## 7. Silent uninstall

| Step | Command or action | Expected | Observed | Evidence (file/JSON field/screenshot) | Pass/Fail |
| --- | --- | --- | --- | --- | --- |
| 7.1 | From R1 (with section 5 data), elevated: `& "C:\Program Files\Arc Power\uninstall.exe" /S` | no UI, exit 0 within about 60 s | | `$LASTEXITCODE`; no window | |
| 7.2 | `-Phase uninstalled` | all `absence.*` flags `true` | | JSON | |
| 7.3 | Check the profile | untouched: silent mode cannot opt into removal (`$removeUserData` defaults to 0 in `un.onInit`, `build/setup.nsi:662` and there is no switch for it) | | `appData.profile.fileCount/bytes`, `keepListPresent` | |
| 7.4 | Check for a reboot prompt or pending reboot flag | none unless a file was locked; if `SetRebootFlag` fired, record it and note which file was locked | | screenshot / `uninstalled-*.json` leftovers | |
| 7.5 | Repeat the run when the app is open | the uninstaller terminates `Arc Power.exe` first (`build/setup.nsi:715-726`) and still completes | | screenshot of the app closing; JSON | |

## 8. In-place uninstall with `_?=`

`_?=` is NSIS in-place mode: the uninstaller runs from the install folder, so it
cannot delete itself and hands that job to a detached helper
(`build/setup.nsi:936-965`). It is not a repair flag.

| Step | Command or action | Expected | Observed | Evidence (file/JSON field/screenshot) | Pass/Fail |
| --- | --- | --- | --- | --- | --- |
| 8.1 | From R1, elevated: `& "C:\Program Files\Arc Power\uninstall.exe" _?=C:\Program Files\Arc Power` | welcome page, options page, progress, finish - the same pages as section 6 | | screenshots | |
| 8.2 | Untick data removal, uninstall | exit 0 | | `$LASTEXITCODE` | |
| 8.3 | Watch the install folder for ~30 s | `uninstall.exe` and the folder disappear via the detached helper (bounded retry, up to about 20 s) | | directory listing before/after; `%TEMP%` shows no leftover `.cmd` | |
| 8.4 | `-Phase uninstalled` | `absence.*` all `true`; `tempCleanupCmdAbsent=true` | | JSON | |
| 8.5 | Repeat with a quoted path: `_?="C:\Program Files\Arc Power"` | same result (the setup strips the optional leading quote, `build/setup.nsi:671-697`) | | JSON | |
| 8.6 | Confirm no reboot was requested | no `SetRebootFlag` message | | screenshot | |

## 9. Refusals

Each row must leave the machine unchanged unless stated. Run `-Phase installed`
(or `pre`) before and after to prove nothing moved.

| Step | Command or action | Expected | Observed | Evidence (file/JSON field/screenshot) | Pass/Fail |
| --- | --- | --- | --- | --- | --- |
| 9.1 | As a standard user (not an administrator), double-click the installer and **cancel** the UAC prompt | nothing runs, nothing is installed; no HKLM key, no folder | | screenshot; `-Phase pre` unchanged | |
| 9.2 | As the same standard user, run `C:\Program Files\Arc Power\uninstall.exe` and cancel UAC | nothing is removed; the install is intact | | `-Phase installed` unchanged | |
| 9.3 | Inspect the uninstaller's own administrator check (`UserInfo::GetAccountType`, `build/setup.nsi:664-669`) | source-inspected defence in depth: the `requireAdministrator` manifest elevates before `un.onInit` runs, so the message is not reachable through normal launching. Record as source-checked, not as a runtime pass | | source quote | |
| 9.4 | Elevated: `& "<artifact>" /S /D=C:\` | message "Choose an installation folder other than a drive root."; nothing installed (`build/setup.nsi:340-346`); note whether the box appears in silent mode | | screenshot; `-Phase pre` still clean | |
| 9.5 | Repeat on another drive root if the VM has a second volume (`/D=D:\`) | same refusal | | JSON | |
| 9.6 | Copy `uninstall.exe` alone to `C:\Temp\arcpower-lab\uninstall.exe`; run `& "C:\Temp\arcpower-lab\uninstall.exe" _?=C:\Temp\arcpower-lab` | the image check passes because the running executable is in that folder (`build/setup.nsi:699-709`); this is not the refusal path. Record what happened; the reachable refusal is 9.7 | | screenshot; folder state | |
| 9.7 | From R1, elevated: `& "C:\Program Files\Arc Power\uninstall.exe" _?=C:\Temp\arcpower-lab` | message "The _?= uninstall folder does not match the Arc Power installation folder."; nothing is deleted (`build/setup.nsi:671-697`) | | screenshot; `-Phase installed` unchanged | |
| 9.8 | Repeat 9.7 with `/S` added | same refusal; record the exit code and that the install is intact | | `$LASTEXITCODE`; `-Phase installed` | |
| 9.9 | State the missing-image branch honestly | With `_?=` the running executable is always in `$INSTDIR`, so the "does not appear to be installed" branch cannot be produced by a file copy. If the operator finds a way to reach it, record the method; otherwise mark it source-verified only | | source quote `build/setup.nsi:699-709` | |

## 10. Opt-in cleanup and the keep-list

The only path that removes profile children, and it is fail-closed by
construction: it may over-keep. It never deletes a reparse point it can see, but
it can still over-delete in two ways, both in Known limits 3: the
time-of-check/time-of-use race, where a link swapped in after the attribute check
is followed; and the content race, where a `recording.json` rewritten after the
app's `--plan-profile-cleanup` decision no longer re-triggers the inside-profile
refusal, so a folder the new value names inside the profile is still removed. The
decision is not made by the script any more. With the box ticked, the uninstaller
runs the installed app

```text
"<install dir>\Arc Power.exe" --plan-profile-cleanup "%APPDATA%\ArcPower"
```

and deletes only on the whole token `DELETE` with exit 0
(`build/setup.nsi:753-784`; the app prints the token with no trailing newline,
and `StrCmp` is case-insensitive, so the comparison covers the whole token but
not its case). `KEEP`, empty or unexpected output, a non-zero exit,
a missing image, an nsExec `error` or the 20 s timeout all leave the profile
untouched and, in interactive mode, show the "kept your settings" notice. The
policy behind that token is `plan_profile_cleanup` in
`src-tauri/src/native_uninstall_policy.rs`, so JSON handling (malformed
documents, `\uXXXX` escapes), 8.3 aliases, forward slashes and relative paths are
decided there instead of by a substring scan; rows 10.4-10.9 exercise those
cases, and the app's own Rust tests pin them as well.

The files are then removed by one checked recursive walk
(`build/setup.nsi:395-448`) that reads `GetFileAttributesW & 0x400` for every
entry at every depth, stops at depth 32, and skips rather than follows a reparse
point; the profile root is never removed. Two cases are stricter than the walk
because they would redirect it: a reparse point at the profile root itself, and
an unprotected direct child that is a reparse point. The first is refused before
the app is asked (`build/setup.nsi:763-767`) and the second is refused by the
Rust policy; a protected child such as `TuningQuarantine` is kept before its
kind is considered, so a link there does not refuse the cleanup. In both refusal
cases the cleanup keeps everything (rows 10.10 and 10.13). The residual
time-of-check/time-of-use window is stated in Known limits 3.

| Step | Command or action | Expected | Observed | Evidence (file/JSON field/screenshot) | Pass/Fail |
| --- | --- | --- | --- | --- | --- |
| 10.1 | From R1, build the profile: `settings.json`, `logs\archive\note.txt` (nested, so the walk itself must recurse), `scratch.tmp`, `recording.json` (`location` = `D:\Clips`), `runtime-version.json`, `TuningQuarantine\marker` | all present | | directory listing | |
| 10.2 | Apps & features -> Uninstall -> tick "Also remove my settings and profiles" -> Uninstall | uninstall completes | | screenshot of the ticked box | |
| 10.3 | Check the profile | `settings.json`, `logs\` (including `archive\note.txt`) and `scratch.tmp` removed; `recording.json`, `runtime-version.json`, `TuningQuarantine\` kept; `%APPDATA%\ArcPower` itself still exists | | `checks.appData.keepListPresent`, `profileChildren` | |
| 10.4 | Case B: set `recording.json` `location` to `%APPDATA%\ArcPower\clips` (inside the profile), reinstall R1, tick the opt-in, uninstall | kept, and the notice reads "Arc Power kept your settings and profiles because removal could not be confirmed as safe. Nothing was removed. If your recordings folder is inside the Arc Power settings folder, move it somewhere else, then run the uninstaller again." (`build/setup.nsi:815`); everything kept | | screenshot; JSON `profileChildren` | |
| 10.5 | Case C: truncate `recording.json` so it is malformed JSON, then repeat with the opt-in | kept with the same notice: the app cannot parse the document, so the policy reports `KEEP`. The old raw-text check that needed the in-profile path inside the truncated file is gone; a malformed index is enough to refuse | | screenshot; JSON | |
| 10.6 | Case D: lock `recording.json` (open it in a tool that holds an exclusive handle) and repeat with the opt-in | kept **and the notice is shown** in interactive mode: the app cannot read the file, so it answers `KEEP` (exit 0) with a stderr note. A silent run keeps without any UI | | screenshot; JSON | |
| 10.7 | Case E: write the in-profile location with forward slashes (`C:/Users/.../AppData/Roaming/ArcPower/clips`) and repeat | refused and everything kept: the app compares path components, and `/` separates them exactly like `\`, so the value is inside the profile | | screenshot; JSON | |
| 10.8 | Case F: 8.3 alias. Take the short names (`dir /x "%APPDATA%"`), then set the in-profile location to that short spelling (for example `C:\Users\YAMS~1\AppData\Roaming\ARCPOW~1\clips`); repeat with the opt-in | refused and everything kept: a component containing `~` is never accepted as proof of an outside folder, so it counts as inside | | screenshot; JSON | |
| 10.9 | Case G: relative path. Set the location to `clips` (or the drive-relative `C:clips`); repeat with the opt-in | refused and everything kept: the value must be a plain absolute path before the cleanup may delete | | screenshot; JSON | |
| 10.10 | Junction at the top level: create `%APPDATA%\ArcPower\link` as a junction to `C:\Temp\outside` (`mklink /J`), repeat with the opt-in | the **whole** cleanup is refused: the policy refuses a plan whose unprotected direct child is a reparse point, so nothing is deleted and the notice appears; `C:\Temp\outside` and its files survive. Expect nothing removed from row 10.1 either | | `dir` of both folders; JSON `profileChildren` | |
| 10.11 | Confirm the profile root and the WebView2 data directory | root `%APPDATA%\ArcPower` never removed; `%APPDATA%\ArcPowerTauriCache` still untouched (D-4 removal is not implemented) | | `appData.profile.exists`, `webviewUserDataExists` | |
| 10.12 | Junction one level deeper: `settings.json` present as usual, and `%APPDATA%\ArcPower\crashes\link` as a junction to `C:\Temp\outside`; repeat with the opt-in | the cleanup proceeds for the other children (`settings.json` goes), the junction and its target survive, and `crashes\` stays behind because the walk left it non-empty (`build/setup.nsi:414-436`). This is the depth the old code could not check | | `dir` of both folders | |
| 10.13 | Junction at the profile root: move `%APPDATA%\ArcPower` aside, `mklink /J "%APPDATA%\ArcPower" C:\Temp\outside` (with an `outside\settings.json` planted), tick the opt-in, uninstall | the whole cleanup is refused before the app is even asked (`build/setup.nsi:763-767`), the notice appears, and nothing inside `C:\Temp\outside` is touched. Restore the real folder afterwards | | `dir` of both folders; screenshot | |

## 11. Legacy HKCU registration

The fixture is the registration left behind by the retired PowerShell
uninstaller. Reproduce it deliberately in the VM; do not depend on the dev host
still carrying it (it carried this shape when Phase A captured it, and the key
must never be deleted by this pass). Observed shape:

- `InstallLocation = \\?\C:\Program Files\Arc Power`
- `UninstallString` / `QuietUninstallString` =
  `"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe" -NoLogo -NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -File "C:\Users\<user>\AppData\Local\Temp\arc-power-uninstall-13392-<digits>.ps1" -Retry`
- `DisplayName = Arc Power`, `DisplayVersion = 1.4.0`, `Publisher = R.ID`,
  `NoModify = 1`, `NoRepair = 1`

The commands below are **operator-only**, typed in the disposable VM. They are
never placed in `test/`, `scripts/`, `build/` or `.opencode/`, and the verifier
cannot write a registry value.

| Step | Command or action | Expected | Observed | Evidence (file/JSON field/screenshot) | Pass/Fail |
| --- | --- | --- | --- | --- | --- |
| 11.1 | From R1, plant the fixture in the elevating account's HKCU: `reg add "HKCU\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Arc Power" /v InstallLocation /t REG_SZ /d "\\?\C:\Program Files\Arc Power" /f` and the other seven values from the shape above | key present; Apps & features now shows a second (stale) Arc Power entry | | screenshot | |
| 11.2 | `-Phase legacy` | `hkcuPresent=true`, `installLocationRaw` keeps the `\\?\` prefix, `matchesInstallDir=true`, `willBeRemovedBySetup=true`, `uninstallStringShape=legacy-powershell-retry` | | `legacy-*.json` | |
| 11.3 | Run the installer interactively (same folder), tick the risk notice, Finish | finish page shows "An older Arc Power uninstall registration was removed. Its files outside this installation folder were left in place and can be deleted manually." (`build/setup.nsi:278-281`) | | screenshot | |
| 11.4 | `-Phase legacy` again, and `reg query` the HKCU key | `checks.legacyRegistration.hkcuPresent=false`: the removal actually happened; only the HKLM registration remains | | `checks.legacyRegistration.hkcuPresent`; screenshot | |
| 11.5 | Confirm the install tree was not treated as disposable | `C:\Program Files\Arc Power\Arc Power.exe` still present with the same hash | | `-Phase installed` `installTree.exeSha256` | |
| 11.6 | Negative case: plant a key whose `InstallLocation` is `C:\Elsewhere\Arc Power` and create a sentinel file there; run the installer | the key is **kept** (unknown folder is not ours to delete) and the sentinel survives | | `-Phase legacy` still `hkcuPresent=true` | |
| 11.7 | Trailing-separator spelling: plant `InstallLocation = \\?\C:\Program Files\Arc Power\`; reinstall | removed (normalizer strips the prefix and the trailing separator) | | `legacy.installLocationNormalized` | |
| 11.8 | Per-user spelling: in the elevated shell, expand `%LOCALAPPDATA%` and plant the literal path, `InstallLocation = C:\Users\<elevating user>\AppData\Local\Programs\Arc Power` (quote it for `reg add`); reinstall | removed (the 1.4.0 per-user folder is an accepted spelling; the comparison runs in current-user `$LOCALAPPDATA` context, `build/setup.nsi:575-586`, with the per-user spelling pushed at `:581`) and no file under `%LOCALAPPDATA%\Programs` is deleted. Before this fix the comparison ran under `SetShellVarContext all`, where `$LOCALAPPDATA` is not the user profile, so this row could not pass | | `checks.legacyRegistration.matchesLegacyPerUser=true`; folder listing | |
| 11.9 | Elevation/HKCU mismatch (optional, needs a second admin account): as a standard user, authenticate UAC with **another** administrator, install | that administrator's HKCU is the one the installer can see; the standard user's fixture key remains. Record this as the accepted tradeoff, not a failure | | `-Phase legacy` run under both accounts | |

## 12. Portable hygiene

The portable entry point is `Arc-Power_Portable.exe` from the same staged
folder. It is an NSIS self-extractor around the native host, not an install.

| Step | Command or action | Expected | Observed | Evidence (file/JSON field/screenshot) | Pass/Fail |
| --- | --- | --- | --- | --- | --- |
| 12.1 | From S0, copy `Arc-Power_Portable.exe` to `D:\Portable\` and double-click it | UAC prompt (the portable manifest requires administrator and declares `ManifestDPIAware true`, matching the setup); then the app starts | | screenshot; `Get-FileHash` matches the session header | |
| 12.2 | `-Phase pre` after the app starts | no install folder, no HKLM uninstall key, no HKCU key, no shortcuts, no scheduled tasks | | `expectedCleanState.*` | |
| 12.3 | Check `%TEMP%` while it runs and after exit | the wrapper extracts to a temp folder and cleans up on exit; record the folder it used and whether anything survives | | temp listing before/after | |
| 12.4 | Check `%APPDATA%\ArcPower` and `%APPDATA%\ArcPowerTauriCache` | the portable run uses the same app-data locations as the installed app (record sizes); nothing is written into the portable folder | | `appData.*`; directory listing of `D:\Portable` | |
| 12.5 | Hide a sidebar tab in the portable run, close it, run the installed app | the same renderer setting appears (shared WebView2 profile) | | screenshots | |
| 12.6 | Close the app and remove the portable folder | no registry, task or shortcut residue remains | | `-Phase pre` | |

## 13. Live update

| Step | Command or action | Expected | Observed | Evidence (file/JSON field/screenshot) | Pass/Fail |
| --- | --- | --- | --- | --- | --- |
| 13.1 | Confirm the update handshake file survives a reinstall (`runtime-version.json` in step 5.1/10.1) | present after reinstall | | `checks.appData.keepListPresent` | |
| 13.2 | Live update round trip (download, stage, hand off, relaunch) | **Not run - blocked (INS-09).** It needs a published release and a signed installer; the `/S /D=` half is covered by section 4 | | n/a | |
| 13.3 | Record the updater's install invocation as it appears in the 1.4.0 source (`Arc-Power_Installer.exe /S /D=<install dir>`, `/D=` last) | matches section 4's command shape | | source quote | |

## 14. Signing

| Step | Command or action | Expected | Observed | Evidence (file/JSON field/screenshot) | Pass/Fail |
| --- | --- | --- | --- | --- | --- |
| 14.1 | `Get-AuthenticodeSignature "<installer>"` | `NotSigned` (no certificate is provisioned yet) | | signature output | |
| 14.2 | `Get-AuthenticodeSignature "C:\Program Files\Arc Power\uninstall.exe"` | `NotSigned` | | signature output | |
| 14.3 | First-run SmartScreen behaviour in the fresh VM | a "Windows protected your PC" prompt is expected for an unsigned installer; record the exact wording and whether "Run anyway" is offered | | screenshot | |
| 14.4 | `ARC_POWER_SIGN` plumbing and the signed round trip | **Not run - blocked (INS-08).** No certificate; do not add one in this pass | | n/a | |

## Known limits

These are accepted tradeoffs. Each is recorded, not fixed, by this pass.

1. **About 39 MiB of WebView2 user data survives a default uninstall.**
   `%APPDATA%\ArcPowerTauriCache` is the WebView2 data directory and holds
   durable renderer settings (see the framing corrections). Today it survives
   install and uninstall alike; the approved D-4 rule is opt-in removal on
   uninstall only (INS-05, not implemented). Measured on the dev box during
   Phase A: 41,350,717 bytes at one sample, then 42,596,194 bytes in 375 files a
   few minutes later - the running app rewrites it, so the VM figure will differ.
   It is not a cache and must not be purged at install.
2. **Elevation/HKCU mismatch.** When a standard user authenticates UAC as a
   different administrator, the installer's HKCU is that administrator's, so the
   standard user's stale registration is left in place. The setup is deliberately
   conservative here (`build/setup.nsi:552-560`): a miss is preferable to
   deleting a stranger's key.
3. **NSIS `RMDir /r` has no reparse-point rejection for the install tree.**
   The Rust cache path rejects reparse points and canonicalizes against a fixed
   root (`src-tauri/src/lifecycle.rs:284-314`); the NSIS uninstaller's
   `RMDir /r "$INSTDIR"` does not, so a junction planted inside the install tree
   would be followed. Accepted because the tree is administrator-owned and the
   uninstaller refuses drive roots, tiny paths and folders with no Arc Power
   image (`build/setup.nsi:699-709`).

   The two deletes that run against a user-owned folder are checked at every
   level instead of trusted. One shared walk
   (`ARC_POWER_PURGE_TREE_IMPL`, `build/setup.nsi:395-448`) reads
   `GetFileAttributesW` for each entry it is about to delete or descend into,
   skips anything whose `0x400` bit is set, and stops at depth 32
   (`ARC_POWER_PURGE_DEPTH_CAP`). The disposable cache runs it from a root that is
   itself tested first (`:452-470`); the opt-in profile cleanup tests the profile
   folder itself (`:763-767`) and then runs the walk for every folder child