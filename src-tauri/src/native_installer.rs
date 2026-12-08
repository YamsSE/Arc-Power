//! Authority for the NSIS uninstall keep-list and cleanup decision.
//!
//! Installation and removal belong to the standard NSIS setup
//! (`build/setup.nsi`), which copies the payload and writes
//! `$INSTDIR\uninstall.exe` itself. The Rust install/update entry points were
//! removed with that ownership change. This module is retained because
//! `scripts/build-nsis-setup.mjs` reads the policy constants below, the policy
//! unit tests pin that contract, and the uninstaller now asks the installed app
//! for the cleanup decision through `--plan-profile-cleanup`
//! (`native_uninstall_policy_cli`). The policy therefore has exactly one
//! implementation.

// The NSIS build reads the keep-list from this module's source file through
// `scripts/build-nsis-setup.mjs`; the pure policy tests and the headless
// cleanup query pin the rest of that contract. Items the query does not need
// are still reachable from the tests, so silence the module-level dead-code
// lint rather than deleting the authority the setup generates from.
#[allow(dead_code)]
#[path = "native_uninstall_policy.rs"]
pub(crate) mod native_uninstall_policy;
