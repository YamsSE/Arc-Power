# Boot voltage offset: what to send and what to ask

This note is for the person collecting evidence, not for the engineer reading
the code. When a profile that includes a negative GPU voltage offset is applied
at logon and the card later shows 0 mV, the file below plus five answers tell us
whether the apply ran, what it tried, and where it stopped.

## Attach one file

`%APPDATA%\ArcPower\BootApplyDiagnostics.json`

- Copy the file **before relaunching Arc Power**: every launch replaces it, so a
  capture taken after a restart describes the restart, not the failed logon.
- Attach that single file. No settings file, profile export or application log
  is needed.
- It contains no profile names or IDs, no device identity, no paths, no
  usernames and no credentials.

## Answer these five questions, in this order

| Ask | Rules out |
| --- | --- |
| Is the logon task elevated? (Task Scheduler → the Arc Power start-up task → "Run with highest privileges") | **Start here.** `owner: "none"` or `status: "not-run"` in the file means no apply ran in that session at all. The 0 mV is then not a driver failure, and no voltage evidence explains it. This is the most common false lead. |
| What app version is installed? (Settings ▸ About) | A mismatched build, and a misread of the diagnostics schema - the v3 fields below do not exist in an older payload. |
| Does the profile include a custom VF curve? | The VF silent-skip path (`services.rs:1187-1195`): when the curve owns the offset writes, a profile can end at 0 mV with **no** error recorded. |
| Does the profile include a core-clock offset? | `gpuLock` and combined-offset interactions, where the lock or the offset owns the same tuning surface. |
| What driver version is installed? | Driver-variant correlation: whether the failure follows one driver build. |

## Which field answers what

- `sysmanStage` names the exact call that failed. `set-mode`,
  `set-frequency-target` and `set-voltage-target` are writer stages; `scale`,
  `target` and `frequency` refused before any write (the units could not be
  established, or the voltage/frequency target could not be derived);
  `read-before` failed before the request was derived; `read-after` means the
  post-write read itself failed; only `verify` means the write ran and the
  read-back disagreed with the request.
- `sysmanContext.baseline*` separates "the cold driver reported no baseline"
  (the fields are `null`) from "a baseline was present and different" (numbers).
  That distinguishes a driver that had not initialized from a real value
  mismatch.
- `truncated: true` means the file was trimmed at its 64 KB bound and older
  entries are gone. Ask for a capture from the failing launch itself rather than
  a later one.

The version and elevation answers say whether an apply happened; `sysmanStage`
and `sysmanContext` say where and with what request it stopped; `truncated`
says whether the whole record is present. The full technical description of the
file is in `docs/boot-apply-diagnostics.md`.
