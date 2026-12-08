# Manual verification: start-up and boot apply (Windows logon)

**This procedure is the only way to close the four remaining start-up rows.**
No test, fixture or code review can close the four rows. Three of them end at
Windows Task Scheduler firing `ArcPowerStartup` with a highest-available run
level at logon, and at the process it starts being elevated; the fourth,
`elevation`, ends the other way round, at a packaged launch that is **not**
elevated. **The run is owner-approved and manual.** It reboots the machine by
hand and contains **no scripted reboot**, **no `schtasks /create`** and **no
`/delete`** anywhere except the single documented manual fallback in section 9,
quoted as text. It performs **no GPU probe** - no voltage, fan, clock or power
write - and applies only the profile the operator enables in the UI.

The four rows this procedure closes:

| Row | What it proves |
| --- | --- |
| `installed-logon` | the installed edition's task starts Arc Power elevated at logon and applies one active profile |
| `portable-logon` | the portable wrapper's task names the wrapper, refuses disposable folders, and survives deletion and relocation |
| `skip-legible` | a disabled or empty boot apply is a recorded skip, and the card never claims administrator rights |
| `elevation` | a packaged unelevated launch reports `owner: "none"` and the card names administrator rights |

Record the output of every command next to its step. Copy each
`BootApplyDiagnostics.json` capture to a scratch path **before relaunching Arc
Power**: each launch replaces the file, so a capture taken after a restart
proves nothing about the earlier logon.

## 0. Scope and machine

Editions under test: the per-machine installer (`Arc-Power_Installer.exe`,
installing `C:\Program Files\Arc Power\Arc Power.exe`) and the portable
`Arc-Power_Portable.exe` self-extractor, run from a fixed folder such as
`D:\Arc Power\`. Run one sitting per edition, plus the two-copy ownership
pass in section 11.

From the folder that holds the shipped artifacts:

| Check | Command | Expected | Record | PASS/FAIL |
| --- | --- | --- | --- | --- |
| Build identity | `Get-Content .\native-distribution.json -Raw` | `compatibilityBackend` reads `none (native-only package)`; record `nativeExecutableSha256`, `portableSha256` and `wrapperTechnology`, plus `installerSha256` only on a `--with-installer` build | text | |
| Installed exe hash | `Get-FileHash 'C:\Program Files\Arc Power\Arc Power.exe' -Algorithm SHA256` | equals `nativeExecutableSha256` | hash | |
| Windows build | `(Get-CimInstance Win32_OperatingSystem).Caption; (Get-CimInstance Win32_OperatingSystem).Version; (Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion').CurrentBuildNumber` | record | text | |
| Account token | `whoami /groups \| findstr /i "S-1-5-32-544"` | the Administrators line is present; if it ends `Group used for deny only` this is a standard-user token, which section 1 needs | line | |
| UAC | `Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System' \| Select-Object EnableLUA, ConsentPromptBehaviorAdmin, PromptOnSecureDesktop` | record | values | |

Record the Windows edition too (`WindowsProductName`): the logon task and the
UAC prompt behave the same on Home and Pro, but a Pro machine with Group Policy
overrides can change the run level silently, and the record has to say which.

## 1. Elevation model

The packaged executables are built with a `requireAdministrator` manifest, so a
packaged launch is elevated or does not start at all. Confirm that on the
shipped file instead of trusting the build log:

```powershell
$mt = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\mt.exe" |
  Sort-Object FullName -Descending | Select-Object -First 1
if ($mt) { Test-Path $mt.FullName -PathType Leaf } else { $false }   # must print True
& $mt.FullName -inputresource:'C:\Program Files\Arc Power\Arc Power.exe;#1' -out:"$env:TEMP\arc-power-manifest.xml"
Select-String -Path "$env:TEMP\arc-power-manifest.xml" -Pattern 'requestedExecutionLevel'
```

The braces in `${env:ProgramFiles(x86)}` are required. Without them PowerShell
expands `$env:ProgramFiles` and then appends the literal `(x86)`, so the search
path becomes `C:\Program Files(x86)\Windows Kits\10\bin\...` and `$mt` comes back
`$null`. `Test-Path $mt.FullName` then **throws** instead of answering, so the
guard prints `$false` and the `mt.exe` line cannot run. That `False` is a FAIL
of the Manifest resource row, not a reason to skip the row, and the `sigcheck`
fallback below still applies when no Windows SDK is installed.

The quotes around `-inputresource` keep PowerShell from reading `;#1` as a
comment. `sigcheck -m 'C:\Program Files\Arc Power\Arc Power.exe'` from
Sysinternals reads the same resource and is the fallback when no Windows SDK is
installed. With neither tool available, record `SDK absent - manifest resource
unverified` and take reachability from `src-tauri\windows-test-manifest.xml`
(attached to release builds by `src-tauri\build.rs`) only as a code reading: the
Manifest resource and Unelevated packaged launch rows then stay unevidenced and
unPASSed. Repeat the check on `Arc-Power_Portable.exe`.

| Check | Expected | Record | PASS/FAIL |
| --- | --- | --- | --- |
| Manifest resource | exactly one `<requestedExecutionLevel level="requireAdministrator" .../>` | level | |
| Unelevated packaged launch | attempt one from a standard-user desktop and record what happens. A UAC prompt that blocks the launch means an unelevated packaged run is **not reachable on this build** | reachable / not reachable | |

**When an unelevated packaged run is not reachable on this build, the
`elevation` card branch is fixture-proven only.** That row then stays
`needs_manual_reboot_verification` with this reason, and no PASS may be written
for it. Do not strip, patch or re-sign the manifest to make the branch
reachable.

## 2. Installed - registration shape

In the installed build, turn **Start with Windows** on in Settings and accept the
prompt. Then, in an elevated PowerShell:

```powershell
schtasks /query /tn ArcPowerStartup /xml
```

The query must exit 0 and print one task document. Task Scheduler may write an
`Enabled` element for the trigger and another inside `Settings`; an absent
element means enabled, and only the one inside `Settings` decides whether the
task runs.

| Check | Expected | Record | PASS/FAIL |
| --- | --- | --- | --- |
| Query | exits 0 and prints the task XML | exit code | |
| `<Command>` | `"C:\Program Files\Arc Power\Arc Power.exe"` | value | |
| `<Arguments>` | empty **or absent** (either one means no arguments) | value | |
| `<Enabled>` in `<Settings>` | `true` or absent (absent means enabled) | value | |
| `<RunLevel>` | `HighestAvailable` | value | |
| Trigger | a `<LogonTrigger>` whose own `<Enabled>` is `true` or absent (absent means enabled) | present | |
| `<UserId>` | names the signed-in account | value | |

## 3. Installed - Run key absence

The packaged editions use the task, never the per-user Run value; only a dev
build writes `ArcPower` there.

```powershell
Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' | Format-List
Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' -Name ArcPower -ErrorAction SilentlyContinue
Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' -Name 'Arc Power' -ErrorAction SilentlyContinue
```

| Check | Expected | Record | PASS/FAIL |
| --- | --- | --- | --- |
| `ArcPower` value | absent (the second command prints nothing) | present / absent | |
| `Arc Power` value | absent (the third command prints nothing) | present / absent | |

## 4. Installed - legacy task absence

```powershell
schtasks /query /tn ArcPowerBootApply
schtasks /query /tn ArcPowerAppOnBoot
schtasks /query /tn ArcPowerApplyOnBoot
```

| Check | Expected | Record | PASS/FAIL |
| --- | --- | --- | --- |
| `ArcPowerBootApply` | exits 1 | exit code | |
| `ArcPowerAppOnBoot` | exits 1 | exit code | |
| `ArcPowerApplyOnBoot` | exits 1 | exit code | |

### 4.1 Upgrade path

On a machine that still carries the old build, record
`schtasks /query /tn ArcPowerBootApply` **before** installing and launching the
new build (exit 0 expected), then launch the new build once and re-query.

| Check | Expected | Record | PASS/FAIL |
| --- | --- | --- | --- |
| Pre-launch query | exits 0 on a machine with the old build | exit code | |
| Post-launch query | exits 1 - the launch-time retirement deleted it | exit code | |
| User-visible noise | no toast, no dialog, no error window | yes/no | |
| `Arc Power` Run value | removed as well | present / absent | |

Retirement needs elevation. If it fails, Settings shows the `legacy-task` hint
instead: "An old Arc Power start-up task (ArcPowerBootApply) could not be removed.
Run Arc Power as administrator once, or delete that task in Task Scheduler."
Record that as FAIL of this row and do not treat the launch as a startup
blocker - the card only hints.

## 5. Installed - logon apply

In Profiles turn **Start at boot** on with exactly one active profile and keep
**Start with Windows** on. The card must read `Applies "<profile>" when Arc
Power starts.` (the `ready` reason) and must not mention administrator rights.
Reboot by hand.

At the logon desktop, **before touching Arc Power**, capture the witness:

```powershell
Copy-Item "$env:APPDATA\ArcPower\BootApplyDiagnostics.json" "$env:TEMP\arc-boot-installed.json"
$d = Get-Content "$env:TEMP\arc-boot-installed.json" -Raw | ConvertFrom-Json
$d | Select-Object schemaVersion, appVersion, buildKind, owner, ownerReason, status, registration, truncated
$d.events | ForEach-Object { $_.phase }
```

| Check | Expected | Record | PASS/FAIL |
| --- | --- | --- | --- |
| `schemaVersion` | `3` | value | |
| `buildKind` | `installed` | value | |
| `owner` | `native` - this process owns the boot apply | value | |
| `ownerReason` | null | value | |
| `status` | terminal: `completed`, `partial`, `failed`, `preflight-blocked`, `store-failure` or `inventory-failure`; never `starting` or `applying` | status | |
| `registration` | `not-observed` - capture never queries Task Scheduler | value | |
| phases | include `startup-entered`, `broker-ready`, `intent-enabled` and a final `report` whose status matches `status`; record the full list | phases | |
| skip event | no `boot-apply-skipped` phase: only a process that owns no apply writes that token, i.e. the unelevated launch of the `elevation` row, never a native run like this one | present / absent | |

Then open Arc Power and confirm the apply it describes: the OC read-back row in
Profiles shows the applied core offset for the "one active profile", and the card
note still names that profile.

| Check | Expected | Record | PASS/FAIL |
| --- | --- | --- | --- |
| Read-back | the OC offset row shows the profile's offset, not `-` | value | |
| Card note | `Applies "<profile>" when Arc Power starts.` | text | |
| No administrator claim | the note does not mention administrator rights | yes/no | |

A reboot that leaves `status: "starting"` or `status: "applying"` is a FAIL for
this row, not an inconclusive run: the coordinator did not reach a terminal
report.

## 6. Installed - skip is legible, not silent

Three observations, each requiring its own capture. Capture
`$env:APPDATA\ArcPower\BootApplyDiagnostics.json` after the launch each case
mandates - case 1 may use a reboot or a relaunch, case 2 needs Start with Windows
on at that launch, and case 3 uses the relaunch - and record `owner`,
`ownerReason`, `status` and the phases exactly as in section 5.

1. **Start with Windows on, Start at boot off.** Expect `owner: "native"`,
   `status: "disabled"`, an `intent-disabled` phase and a `report` event with
   the same status. The Profiles card reads: "Start at boot is off, so no
   profile is applied when Arc Power launches. Start with Windows is a separate
   setting that only launches Arc Power."
2. **Start at boot on with no active profile.** Expect
   `status: "no-active-entries"` and no setters. The card reads: "No active
   profile is selected, so there is nothing to apply when Arc Power launches."
3. **No registration at all.** From the case-2 state, click **Remove start-up
   registration** (section 9.1) - the task still exists at that point, so the
   button is still shown - which saves **both** intents off and deletes the task,
   then relaunch. Expect `status: "disabled"`, an `intent-disabled` phase and the
   **disabled** note of case 1, not the `unregistered` copy: `ocOnBoot` is the
   first intent check in `bootApplyState`, so the card reads "Start at boot is
   off, so no profile is applied when Arc Power launches. Start with Windows is a
   separate setting that only launches Arc Power." Case 2's missing active
   profile would outrank `unregistered` as well.

The `unregistered` copy ("Applies nothing yet: Windows has no working Arc Power
start-up task. Turn on Start with Windows in Settings to create the shared
start-up task.") is a **separate, conditional observation**, never a step of
this row. It needs `ocOnBoot` on, at least one active profile and no
`ArcPowerStartup` task in the same reading, and launch-time reconcile recreates
that task as soon as `ocOnBoot` is on, so that state is only observable
mid-session. Record it, with its own capture, if a run ever shows it; record
`unobserved` if it does not. Nothing this row's PASS depends on comes from it.

| Check | Expected | Record | PASS/FAIL |
| --- | --- | --- | --- |
| Disabled capture | `status: "disabled"` and an `intent-disabled` phase, not a silent empty file | status | |
| No-profile capture | `status: "no-active-entries"` | status | |
| Removal capture | `status: "disabled"` after the section 9.1 action, not `unregistered` | status | |
| Card, disabled | names Start at boot being off | text | |
| Card, no profile | names the missing active profile | text | |
| Card, after removal | the same disabled note, so it still names Start at boot being off | text | |
| Administrator rights | none of the notes above mentions administrator rights, elevation or UAC | yes/no | |

`owner` stays `native` in all three: the process owns the coordinator and is
still elevated. A skip is legible only when the file says which skip it was and
the card agrees with it.

## 7. Portable - registration shape

Copy `Arc-Power_Portable.exe` into a fixed folder such as `D:\Arc Power\`
(not `dist\`, not `%TEMP%`). Launch it from there and turn **Start with
Windows** on.

```powershell
$task = Export-ScheduledTask -TaskName ArcPowerStartup   # managed string, no console decoding
$task.Length -gt 0   # must print True: an empty string would make the next line pass for the wrong reason
$task
$task -match '(?i)%TEMP%|\\Temp\\'   # must print False
Get-ChildItem $env:TEMP -Filter 'ns*.tmp' -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Name
```

Record the task document that `$task` prints for the rows below.
`Export-ScheduledTask` returns a managed string, so nothing is lost to console
decoding, whereas `schtasks /query /xml` may write UTF-16, which reads back
NUL-interleaved and makes the match pass for the wrong reason. It needs the
`ScheduledTasks` module (Windows 8 / Server 2012 and later). If the command is
unavailable, or it throws because there is no `ArcPowerStartup` task, record the
Payload path row as FAIL and stop - do not carry on with an empty `$task`.

Absent optional elements in the exported XML are normal - `<Arguments>` absent
means none, `<Enabled>` absent means enabled.

| Check | Expected | Record | PASS/FAIL |
| --- | --- | --- | --- |
| `<Command>` | the wrapper path, `"D:\Arc Power\Arc-Power_Portable.exe"` | value | |
| Payload path | the length check prints `True` (a task document was read) and the match prints `False`: the whole task document - `<Command>`, `<Arguments>` or `<WorkingDirectory>` - contains no `%TEMP%` and no `\Temp\` segment, so the registration never names the extraction folder | `True` / `False` | |
| `<Arguments>` | empty **or absent** (either one means no arguments) | value | |
| `<Enabled>` in `<Settings>` | `true` or absent (absent means enabled) | value | |
| `<RunLevel>` | `HighestAvailable` | value | |
| Elevation in practice | the launched app is elevated: the `BootApplyDiagnostics.json` its own launch writes reports `owner: "native"` (an unelevated launch writes `owner: "none"`), and the Profiles boot card carries no administrator-rights sentence | yes/no | |

The wrapper unpacks to a fresh `%TEMP%\ns<letter><4 hex digits>.tmp` folder at
every launch: NSIS `my_GetTempFileName` passes the prefix `ns` plus one letter
(`prefix[2]` is `'a' + GetTickCount() % 26`) to `GetTempFileName`, which then
appends four hex digits and `.tmp`, for example `nsa1f3c.tmp`. It deletes that
folder on exit. That folder is disposable, which is exactly why the
registration must name the wrapper. The listing above is a cross-check only: an
empty listing proves nothing, because the folder exists only while the wrapper's
child runs, so the assertion is the `False` in the Payload path row.

## 8. Portable - disposable refusal

Run this on an account with **no** existing `ArcPowerStartup` task, so the
refusal is observable on its own: either use a second account, or remove the
registration from section 7 first with the Settings action (section 9.1). Then
copy the wrapper into `%TEMP%\` and into the build's `dist\` folder, launch
each copy and turn **Start with Windows** on.

```powershell
schtasks /query /tn ArcPowerStartup
```

| Check | Expected | Record | PASS/FAIL |
| --- | --- | --- | --- |
| Copy in `%TEMP%` | the toggle stays off and disabled, with the existing copy: "Arc Power is running from a temporary or build folder, so it cannot register to start with Windows. Move it to a permanent folder, or install Arc Power." | text | |
| Copy in `dist\` | the same refusal and the same copy | text | |
| Query after each refusal | exits 1 - no task was created | exit code | |
| No payload fallback | no task exists after either refusal, so nothing was registered for a `%TEMP%\ns*.tmp` extraction folder either | yes/no | |

If an unrelated copy already owns a registration, the accepted observation is
that it is untouched: record
`(Get-FileHash "$env:TEMP\before.xml").Hash` from a saved query before and
after. An added or re-pointed task is a FAIL.

## 9. Portable - deletion test

### 9.1 Remove start-up registration

With **Start with Windows** on, open Settings. **Remove start-up registration**
is visible only while a shared task exists; click it.

| Check | Expected | Record | PASS/FAIL |
| --- | --- | --- | --- |
| Button visibility | present while the task is registered | visible / not | |
| Toast | `Start-up registration removed` | text | |
| Intents | Start with Windows off **and** Start at boot off after the save | values | |
| Task | `schtasks /query /tn ArcPowerStartup` exits 1 | exit code | |
| Button after | disappears - nothing is registered | visible / not | |

The action saves both startup intents off. Turning the task off alone would not
last: the next launch's reconcile would restore it from the still-persisted
intent.

### 9.2 Delete the folder, then reboot

Delete the portable folder and reboot. Expect no logon error and no Arc Power
process.

| Check | Expected | Record | PASS/FAIL |
| --- | --- | --- | --- |
| Logon | no `0x80070002` at logon. Cross-check Applications and Services Logs > Microsoft > Windows > TaskScheduler > Operational for a `TaskScheduler` error (Events 201/203, Error Value `2147942402`); Windows Logs > System does not record task-launch failures | observed | |
| Task | `schtasks /query /tn ArcPowerStartup` exits 1 | exit code | |
| Process | no Arc Power process at the desktop (`Get-Process -Name 'Arc Power'` is empty) | yes/no | |

### 9.3 Documented limitation - repeat without the action

Register again, delete the folder **without** using the action, and reboot. This
expects the documented orphan failure; it is a FAIL of the known limitation, not
of this fix, and must be recorded separately.

| Check | Expected | Record | PASS/FAIL |
| --- | --- | --- | --- |
| Last result (primary) | `(Get-ScheduledTaskInfo -TaskName ArcPowerStartup).LastTaskResult` is `2147942402` (`0x80070002`) | value | |
| Logon failure (cross-check) | the same failure in Applications and Services Logs > Microsoft > Windows > TaskScheduler > Operational: Events 201/203 with Error Value `2147942402`. Windows Logs > System never records a task-launch failure | observed | |
| Orphan remains | the task still exists and still names the deleted path | present | |

Manual fallback, only when the Settings action cannot run and an orphan has to be
cleared by hand. It is quoted text, not a step of this pass. Run it from an
**elevated** prompt (Run as administrator): the task is registered at `<RunLevel>`
`HighestAvailable`, so a normal shell fails with `Access is denied`. The in-app
**Remove start-up registration** action (section 9.1) has no such problem because
the app already runs elevated.

```text
schtasks /delete /tn ArcPowerStartup /f
```

## 10. Relocation test

Register from `D:\Arc Power\`, then move the folder to `D:\Arc Power 2\`
and reboot. The task still names the old path, so logon start fails.

| Check | Expected | Record | PASS/FAIL |
| --- | --- | --- | --- |
| Logon | task failure, `LastTaskResult` `2147942402` (`0x80070002`) | value | |
| Task before launch | `<Command>` still names `D:\Arc Power\` | value | |

Now launch the moved copy by hand (elevated), then query again.

| Check | Expected | Record | PASS/FAIL |
| --- | --- | --- | --- |
| Task after launch | `<Command>` names `"D:\Arc Power 2\Arc-Power_Portable.exe"` | value | |
| Notice | no repossession notice: a moved copy displaces nobody | present / absent | |
| Next reboot | Arc Power starts at logon from the new path | started / not | |
| Capture | `owner: "native"` and a terminal `status` | values | |

The repair happens at launch because the persisted start-up intent still asks for
it; no manual toggle is needed.

## 11. Ownership notice

There is one `ArcPowerStartup` task per account, so the copy launched most
recently owns it. Install both editions, or copy the portable wrapper twice (A:
`D:\Arc Power\`, B: `D:\Arc Power B\`).

1. Enable Start with Windows from copy A and confirm the task names A.
2. Launch copy B. Settings in B must show: "Another copy of Arc Power owned the
   Windows start-up task. This copy took it over when it launched, because there
   is one Arc Power start-up task per account."
3. Reboot. Copy B starts; copy A does not.

| Check | Expected | Record | PASS/FAIL |
| --- | --- | --- | --- |
| Notice in B | the repossession sentence, rendered as a plain card note - not a warning and not the `legacy-task` hint | text / tone | |
| Task after launch | `<Command>` names copy B | value | |
| Copy A at logon | does not start | yes/no | |
| Copy A on next launch | shows the same notice and takes the task back | text | |

A repair of **our own** registration is not a repossession and must stay silent.
Disable `ArcPowerStartup` in Task Scheduler (Action > Disable - do not delete it)
and launch Arc Power from the same folder.

| Check | Expected | Record | PASS/FAIL |
| --- | --- | --- | --- |
| Task after launch | re-enabled and pointing at this executable | value | |
| Notice | **no** "Another copy of Arc Power owned..." line: a disabled task that names this build is our own broken registration | present / absent | |

## 12. Verdict

Restate each row with the observation that closed it. A row without an executed
observation stays `needs_manual_reboot_verification`; do not turn a fixture or a
code reading into a PASS.

| Row | Sections | PASS condition | Evidence (capture / command output) | Step-1 elevation caveat | PASS/FAIL |
| --- | --- | --- | --- | --- | --- |
| `installed-logon` | 2-5 | task XML matches section 2, no Run value and no legacy task, and the logon capture reports `owner: "native"` with a terminal `status` while the profile's offset is applied | `$env:TEMP\arc-boot-installed.json`; the section 2 XML; the section 4 exit codes | n/a | |
| `portable-logon` | 7-10 | the task names the wrapper and its `<Command>` matches neither `%TEMP%` nor `\Temp\`, refusals leave no task, the removal action clears it, and deletion/relocation behave as recorded | a portable capture taken as in section 5; the section 7 XML; the section 8-10 exit codes | n/a | PASS - sections 7 and the logon apply only; 8-10 not exercised (13.4) |
| `skip-legible` | 6 | `disabled` and `no-active-entries` captures are recorded - including the removal action's `disabled` capture - and their cards name the skip without mentioning administrator rights | `$env:TEMP\arc-boot-disabled.json`, the no-profile capture and the removal capture; the two card screenshots (disabled, no profile) | n/a | |
| `elevation` | 1, plus one unelevated launch | an unelevated packaged run is reachable, its capture reports `owner: "none"` / `ownerReason: "unelevated"`, and the card names administrator rights | the unelevated capture; the Profiles boot card note that names administrator rights | **applies** if that run is not reachable: the row stays `needs_manual_reboot_verification` (fixture-proven only) | |

Overall: **PASS** only when every executed row passes. Record the failing row,
the section, the observed value and the capture path - and never mark a row PASS
from a code reading.

## 13. Executed observations

This section records one sitting that was executed by hand, after a reboot, on
the build the four rows are waiting for. It adds evidence the procedure asks
for, and it closes nothing that was not run: a row without an observation
recorded below keeps whatever status it already had, and no PASS here comes
from a fixture, a code reading or a review.

### 13.1 Machine and build

| Item | Observed |
| --- | --- |
| Date | 2026-12-08, logon at 04:14 local time |
| Machine | Windows 11 IoT Enterprise, build 26300 (26H2); account `desktop-6ck5asu\yams`, an administrator account |
| Edition | portable, wrapper at `C:\Users\Yams\Downloads\Arc-Power_Portable.exe` |
| Build | commit `746551d` (`fix(boot-apply): read the persisted ocOnBoot intent from decoded settings`) |
| Host executable | `Arc Power.exe`, SHA-256 `B3E0FF68C667B9AB9A10419C88166F597CFCE294AEF75B1EB5362BDAD2E52458` |
| Wrapper | `Arc-Power_Portable.exe`, SHA-256 `82B5C56239B7C5408FDA908DFA3AA2CE238748A878852263533E9FC169BFC37C` |
| Capture | `%APPDATA%\ArcPower\BootApplyDiagnostics.json`, last written 04:14:15 |

### 13.2 Task shape the portable wrapper registered

`schtasks /query /tn ArcPowerStartup /xml` returned one task document; a
read-only re-query while this record was written returned the same document.

| Check | Observed | Verdict |
| --- | --- | --- |
| `<Command>` | `"C:\Users\Yams\Downloads\Arc-Power_Portable.exe"` - the wrapper itself, not an extraction folder | PASS |
| Payload path | no `%TEMP%` and no `\Temp\` segment anywhere in the document: it carries no `<Arguments>` and no `<WorkingDirectory>` either | PASS |
| `<Arguments>` | absent | PASS |
| `<Enabled>` | absent inside `<Settings>` and absent on the logon trigger; absent means enabled | PASS |
| `<RunLevel>` | `HighestAvailable` | PASS |
| Trigger | one `<LogonTrigger>`, with no `<Enabled>` child | PASS |
| `<UserId>` | `S-1-5-21-3784800082-4250537198-3738741313-1000`, the signed-in account | PASS |
| Run key | `HKCU:\Software\Microsoft\Windows\CurrentVersion\Run` holds neither `ArcPower` nor `Arc Power` | PASS |
| Legacy task | `schtasks /query /tn ArcPowerBootApply` exits 1: there is no legacy task on this machine to retire | not applicable |

The wrapper sits in `%USERPROFILE%\Downloads` - not `%TEMP%` and not the
build's `dist\` - so the disposable-folder refusal of section 8 does not apply
to this copy, and nothing in the registration names an `ns*.tmp` folder.

### 13.3 The logon apply itself

`LastTaskResult` read `267009` (`0x41301`, still running) while the app was up:
that code is "not finished", never "failed". The capture:

| Field | Value |
| --- | --- |
| `schemaVersion` | `3` |
| `appVersion` | `1.4.0` |
| `buildKind` | `portable` |
| `owner` | `native` |
| `ownerReason` | null |
| `status` | `completed` |
| `registration` | `not-observed` |
| `entryCount` on the terminal report | `1` |
| `truncated` / `eventsDropped` | `false` / `0` |

Phase chain, in order, with the status each `report` event carried:

```text
startup-entered -> report(starting) -> broker-ready -> intent-enabled
-> active-targets-found -> targets-ready -> preflight-started
-> report(applying) -> report(applying) -> execution-result(ok: true)
-> report(applying) -> report(completed)
```

No `boot-apply-skipped` phase appears and `intent-enabled` does: the process
owned the apply, and it read the persisted `ocOnBoot` intent as enabled.

Control summaries, one entry, every control `ok: true` with `errorCode: null`
and `stage: null`:

| Control | ok | errorCode | stage |
| --- | --- | --- | --- |
| `powerLimitW` | true | null | null |
| `tempLimitC` | true | null | null |
| `vramFreqOffsetGts` | true | null | null |
| `gpuFreqOffsetMhz` | true | null | null |
| `gpuVoltOffsetV` | true | null | null |
| `fanMode` | true | null | null |

### 13.4 What this run closes, and what it does not

| Row | Observation | Outcome |
| --- | --- | --- |
| `portable-logon` | the task names the wrapper (13.2), and at logon that wrapper started elevated and applied the one active profile: `owner: "native"`, terminal `status: "completed"`, one entry, six `ok` controls (13.3) | **PASS** for sections 7 and the logon apply. Sections 8 (disposable refusal), 9.1 (removal action), 9.2 and 9.3 (deletion) and 10 (relocation) were not exercised in this sitting and are not covered by it |
| `elevation` | the launch that owned the apply was elevated, so its capture reads `owner: "native"` - the branch section 7 records as "Elevation in practice" | **not closed.** Section 1 reserves this row's PASS for an *unelevated* packaged launch that writes `owner: "none"`, and states that when an unelevated packaged run is not reachable the row stays `needs_manual_reboot_verification` and no PASS may be written for it. No unelevated launch was attempted in this sitting |
| `installed-logon` | not exercised: this machine ran the portable edition and holds no installation | no outcome recorded here |
| `skip-legible` | not exercised: no disabled and no no-active-profile capture was taken in this sitting | no outcome recorded here |

The registration shape, the Run-key absence and the schema-3 capture are
recorded as PASS in 13.2 and 13.3. They are the checks the rows above build
on, not the rows themselves, so they move no row by their own weight.

### 13.5 Why this run is a change and not a repeat

Before `746551d` this machine recorded `intent-disabled` with `entryCount: 0`
reproducibly across two reboots while `settings.json` held `ocOnBoot: true`:
the native boot coordinator read the wire-tagged envelope instead of the
decoded document, so `settings.get("ocOnBoot")` was always `None` and every
native boot apply reported `Disabled`. The observation above is post-fix, and
the `intent-enabled` phase in 13.3 is the phase those earlier runs never
reached.
