# Uninstall worker lifecycle (not implemented)

The NSIS source beside this document is a **fail-closed scaffold**, not a
removal worker. It does not create a protected record, start a recovery worker,
wait for a parent, remove anything, or change registration. Its preliminary
path and process-image string checks are not sufficient authority to delete.
The native uninstall guard must remain enabled.

## Required protocol before enabling

1. The installed process obtains explicit user confirmation for the exact
   target. Read the existing HKCU Arc Power registration in the installing
   user's hive and bind its `InstallLocation` to the actual running image,
   using open handles and file identities, not only normalized path strings.
   Reject ambiguous registration, roots, Windows/system paths, reparse points,
   and overlap with protected profile, recording, and other user-data roots.
   The executable must be validated now, not on a retry after it may be gone.
2. Create a fixed external recovery location, verify its owner and effective
   ACL and every ancestor without following reparse points, and stage and
   verify the actual worker image there. A pathname, user-writable temporary
   file, hash in a user-writable record, or a PID alone is not authentication.
   Use create-new semantics and retain open handles where appropriate. A
   complete Windows implementation and threat review are prerequisites.
3. Durably write a versioned retry record there, including confirmed target,
   volume/file identity, installing user and registration identity, verified
   worker identity, and transaction state. Flush and re-open/verify it before
   proceeding. Record integrity and authorization must survive a crash and
   cannot depend on the executable remaining in the install directory.
4. Install and verify a recovery registration pointing to the protected worker
   and record **before** deleting anything. Preserve enough original metadata
   to recover if this transition fails. Never remove an unrelated or changed
   registration. The worker must verify the record and current registration
   on every retry and fail closed on missing, malformed, changed, or ambiguous
   identity. A retry uses the durable record, not the deleted app executable.
5. Pass a verified inheritable waitable process handle and an authenticated,
   worker-bound ready/commit handshake. The app must not exit merely on a
   marker file or an unauthenticated PID. If handoff fails or is uncommitted,
   no deletion is allowed. After commit, the worker waits a bounded time for
   the original parent handle; a timeout retains recovery registration and
   reports failure. A retry does not require the original parent to exist.
6. Revalidate the confirmed target and protected data boundaries immediately
   before removal. Use a deletion implementation with reviewed reparse-point
   and traversal semantics; if confinement cannot be established, refuse.
   Partial deletion must durably remain retryable, including if the app image
   was already removed. A missing target may only count as removed after an
   independently trustworthy absence check; errors are not absence.
7. Only after verified target removal, re-check that the registration still
   belongs to this transaction and then remove it. Verify that removal too.
   On any error retain the recovery registration and protected record and
   report incomplete removal. If registry removal succeeds but verification is
   inconclusive, do not claim completion; define and test recovery for that
   crash window before shipping.

The worker and record are intentionally retained outside the target on success
as well as failure unless a separately designed, verified cleanup mechanism is
available. Report their exact location and that they remain; do not claim NSIS
`_?=` self-deletes the worker. Profiles and recordings outside the chosen
installation are never selected for deletion. Concurrent external writers and
path replacement introduce races; the implementation must either demonstrate
adequate confinement with held handles/OS semantics or fail closed. This plan
does not claim protection against an attacker with equivalent administrator
authority or atomic exclusion of other privileged writers.

## Required validation and integration

Keep production disabled until fake-seam tests cover each failed stage,
partial removal after the executable disappears, retry, crash windows,
registration replacement, inaccessible targets, reparse points, data-root
overlap, process-handle lifetime, and external artifact reporting. Add reviewed
Windows disposable-fixture tests for ACLs, real file identities and wait/handshake
semantics, then separately approved end-to-end installer/uninstaller tests.
Integrate with `native_worker_stage.rs`, the Windows adapter, native uninstall
handoff and UI only after those gates. Compilation and source assertions alone
prove neither runtime behavior nor filesystem safety.
