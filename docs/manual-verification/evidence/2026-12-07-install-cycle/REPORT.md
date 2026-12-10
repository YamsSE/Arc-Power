# Installer gate cycle — 2026-12-07 (dev machine, NOT VM evidence)

Artifact: dist\arcpower-1.4.0-native-20261207-gate\Arc-Power_Installer.exe
Size 46,402,224 B; SHA-256 ccf056509ee79b4ec50a9d3f424858e757faa7088cab05909cf8d7aa3ae3ae5d (verified before launch).
Machine: <machine>, ASUS, HypervisorPresent=False, Win 11 build 26300.9457.
Phase captures: pre-20261207-230303.json, installed-20261207-232556.json, uninstalled-20261207-233015.json.
Note: -Phase legacy was not captured while the planted key existed; fixtures-planted.json records
its values and the installer finish page plus checks-installed.json prove its removal.

## Defects found

None in the product. Every cleanup behaviour under test was observed. Two caveats that are
fixtures/pre-existing state, not defects:
- %APPDATA%\ArcPowerCache was not fully removed because the intentionally planted junction
  ("s" -> %TEMP%\ap-junction-target) was skipped by the reparse guard; the root RMDir therefore
  failed and the directory kept only "s". That is the designed outcome (skip, never follow).
  After evidence capture the junction was removed and the empty cache directory deleted.
- A user-desktop shortcut C:\Users\<user>\Desktop\Arc Power.lnk existed before the cycle (pre phase:
  userDesktop=True, target C:\Program Files\Arc Power\Arc Power.exe). It is not created by this
  installer (which writes the Public desktop under "all" context) and was left untouched.

## Checks

| # | Check | Expected | Observed | Result |
| --- | --- | --- | --- | --- |
| 1 | Cache sentinel after install | gone | sentinel.txt absent; only planted junction left | pass |
| 2 | HKLM uninstall key after install | present, Publisher = Arc Power ~ Yams | Publisher = "Arc Power ~ Yams", DisplayVersion 1.4.0, 10 values | pass |
| 3 | Planted HKCU per-user registration | gone | absent; finish page showed "An older Arc Power uninstall registration was removed." | pass |
| 4 | Installed exe Company | Arc Power ~ Yams | CompanyName "Arc Power ~ Yams", ProductName "Arc Power" | pass |
| 5 | Junction target marker after install | present | marker.txt and t\deep.txt present | pass |
| 6 | Uninstall tree / HKLM / HKCU / shortcuts / tasks | all gone | installDirAbsent, hklmAbsent, hkcuAbsent, startMenu+publicDesktop gone, 0 ArcPower* tasks, 0 Run values | pass |
| 7 | %APPDATA%\ArcPower exists | yes | exists | pass |
| 8 | recording.json / runtime-version.json / TuningQuarantine | present | all present; recording.json byte-identical to pre-cycle (SHA-256 190a4743...) | pass |
| 9 | logs\archive\note.txt (recursive walk) | gone | logs tree absent | pass |
| 10 | ArcPowerCache after uninstall | gone | contained only the planted junction; removed after evidence | pass (with fixture caveat) |
| 11 | Arc Power ever launched | never | installer exited 128 ms after Finish; full-cycle watcher saw 0 GUI launches; no process at any checkpoint | pass |

## Data note

The ticked uninstall applies the documented policy: profile children other than the keep-list are
removed. On this dev machine that removed real files (settings.json, game-profiles.json,
game-sessions.json, stability.json, profiles.json, recording-thumbnails/, *.log).
ArcPower\logs\archive\note.txt was not pre-existing user data: it was a planted fixture
(fixtures-planted.json) used to prove the uninstaller's recursive walk recurses into subfolders.
A full pre-cycle backup was taken before the uninstall and used to restore the profile afterwards:
ArcPower-profile.zip, 60 files / 3,290,001 B, zip root "ArcPower". That archive is not committed
here - it stayed in dist\installer-live with the rest of the unscrubbed run data, which is
git-ignored. Restore from there: Expand-Archive <dist\installer-live>\ArcPower-profile.zip
$env:APPDATA -Force

%APPDATA%\ArcPowerTauriCache (382 files, 38,833,952 B) was untouched — it is WebView2 user data,
deliberately outside the purge.
%TEMP%\~nsuA.tmp pre-dates this cycle (created 03:27) and was reused by NSIS; not created here.

## Launch confirmation

Arc Power was never launched. "Launch now" was unticked (BM_GETCHECK read 0) and Finish was
activated by Enter; the installer exited 128 ms later with no Arc Power process ever observed.
