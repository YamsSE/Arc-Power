//! Build-time authority for the NSIS uninstall keep-list.
//!
//! Installation and removal belong to the standard NSIS setup
//! (`build/setup.nsi`), which copies the payload and writes
//! `$INSTDIR\uninstall.exe` itself. The Rust install/update entry points were
//! removed with that ownership change. This module is retained because
//! `scripts/build-nsis-setup.mjs` reads the policy constants below and the
//! policy unit tests still pin that contract; no runtime code calls it.

// The NSIS build reads the keep-list from this module's source file through
// `scripts/build-nsis-setup.mjs`; the pure policy tests pin that contract.
// It no longer has an executor here, so silence the module-level dead-code
// lint rather than deleting the authority the setup generates from.
#[allow(dead_code)]
#[path = "native_uninstall_policy.rs"]
mod native_uninstall_policy;

