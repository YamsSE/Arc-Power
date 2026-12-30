pub mod services;
pub mod advanced_overlay;
pub mod apply_lock;
pub mod apply_transaction;
pub mod session_provenance;
pub mod serial_apply;
pub mod stability_sysman;
pub mod clipboard;
pub mod capture_targets;
pub mod diagnostics;
pub mod boot_diagnostics;
pub mod dialogs;
pub mod credentials;
pub mod gpu_devices;
pub mod device_selection;
pub mod gpu_capabilities;
pub mod monitor_log;
pub mod session_inputs;
pub mod wire;
pub mod migrations;
pub mod device_limits;
pub mod apply_gates;
#[allow(dead_code)] // Pure profile-plan helpers remain useful to the later native orchestration cutover.
pub(crate) mod profile_apply_preflight;
pub mod host_apply;
pub mod gpu_apply;
pub(crate) mod gpu_apply_identity;
#[allow(dead_code)] // Private, mock-only identity diagnostic; no product call site.
pub(crate) mod legacy_identity;
pub mod fan_apply;
pub mod graphics;
pub mod display;
pub mod display_lock;
pub(crate) mod display_apply;
#[allow(dead_code)] // Staged color transaction; not yet routed.
pub(crate) mod display_color_apply;
pub(crate) mod display_global_vrr_apply;
pub(crate) mod display_global_vrr_registry;
#[allow(dead_code)] // Staged scaling transaction; not yet routed.
pub(crate) mod display_scaling_apply;
#[allow(dead_code)] // Staged wire-format transaction; not yet routed.
pub(crate) mod display_wire_format_apply;
pub(crate) mod display_retro_scaling_apply;
#[allow(dead_code)] // Private per-output Arc Sync profile transaction; not yet routed.
pub(crate) mod display_arc_sync_apply;
pub(crate) mod display_igcl_dll;
pub(crate) mod display_color_capabilities;
pub(crate) mod display_color_projection;
pub mod display_scaling_state;
pub mod display_color_state;
#[allow(dead_code)] // Private modeset transaction remains staged until conditional-write ownership is proven.
pub mod windows_display_modes;
pub mod shared_memory_override;
pub mod lock_apply;
pub mod legacy_igcl;
pub mod launch_redirect;
pub mod lhm_bridge;
pub mod pawnio;
pub mod cpu_frequency;
pub mod cpu_power_info;
pub mod d3dkmt_util;
pub mod adapter_luid;
pub mod os_gpu_inventory;
pub mod pdh_gpu_engine;
pub mod gpu_memory;
pub mod vendor_telemetry;
pub mod sysman_power;
#[allow(dead_code)] // Private, explicitly invoked capability seam; not routed in phase 1.
pub(crate) mod sysman_power_capability;
pub mod sysman_voltage;
pub mod sysman;
pub(crate) mod pci_state_query;
pub mod vf_apply;
pub mod vf_curve;
pub mod window_state;
pub mod update_release;
pub mod memory;
pub mod mock;
pub mod native_sysinfo;
pub mod store_file;
pub mod igcl_read_only;
pub mod profile_store;
pub mod profile_write;
pub mod profile_transfer;
pub(crate) mod profile_transfer_channels;
#[allow(dead_code)] // Native helpers used by profile transfer file channels.
pub(crate) mod profile_transfer_files;
pub mod settings;
pub mod settings_write;
pub mod settings_store;
pub mod settings_patch;
pub mod arc_sleep_policy;
pub mod arc_sleep_limiter;
pub mod arc_sleep_controller;
pub mod arc_sleep_system;
pub mod native_store;
pub mod sidecar_file;
pub mod session_open;
pub mod driver_package;
pub mod game_profile_contract;
pub mod recording_contract;
pub mod gpu_units;
pub mod game_candidate;
pub mod game_scan;
pub mod process_scan;
pub(crate) mod game_session_tracker;
pub mod game_session_store;
pub mod game_session_hub;
pub mod game_profile_apply;
pub mod game_profile_capabilities;
pub mod game_settings;
pub mod collation;
pub mod overlay_layout;
pub mod overlay_layout_channels;
// Auto-OC planning layer: pure and fixture-tested; the live sweep is
// hard-gated off until the hardware approval run in docs/auto-oc-b-series.md.
#[allow(dead_code)]
pub mod auto_oc;
pub mod auto_oc_journal;
// Property-driven stock witness for automatic recovery (P1: witness + evidence).
pub mod tuning_recovery;
// Session last-known-good store: the tuple a passing validation run proved, so
// a later failed run reverts to it instead of throwing the tuning away.
pub mod tuning_lkg;
// Host-coordinated Auto Tuning recovery transaction: one admission, one lock
// order, one stock proof, one exact journal record.
pub mod recovery_transaction;
// Host-owned tuning checkpoint authority: complete native tuple reads, write
// coordination, durable evidence and restore eligibility (VRAM-recovery P2).
pub mod tuning_checkpoint;
// Runner leases, liveness challenges and native takeover: stale-run fencing,
// bounded drain and per-axis restore verification (VRAM-recovery P3).
pub mod tuning_takeover;
pub mod recording_wire;
pub mod recording_paths;
pub mod recording_playback;
pub mod recording_apm;
pub mod recording_ffmpeg;
pub mod recording_engine;
pub mod recording_screenshot;
pub mod recording_editor;
pub mod recording_hotkeys;
pub mod recording_hub;
pub mod postprocess_sharpening;
pub mod fps_presentmon;
pub mod fps_provider;
pub mod rtss_osd;
pub mod rtss_startup;
pub mod rtss_profile;
pub mod startup;
pub mod stability_contract;
pub mod stability_store;
pub mod stability_runtime;
pub mod stability_whea;
pub mod stability_workload;
// Reboot-aware TDR policy assessment: pure, fixture-tested, and read once at
// launch. No run gate consumes it yet.
pub mod tdr_policy;
pub mod platform_context;
pub mod game_profile_store;
pub mod recording_store;
pub mod store_context;
pub mod native_system;
pub mod rgb_vendor;
pub mod intel_le_rgb;
pub mod rgb_profile_store;
pub mod driver_monitor;
pub mod registry_catalog;
pub mod intel_driver_catalog;
pub mod intel_driver_download;
pub mod obs_stream;
pub mod domain_store;
pub mod igcl_raw;
pub mod igcl_runtime;
pub mod gpu_telemetry;
pub mod fan_resume_store;
pub mod fan_resume;

#[cfg(test)]
mod profile_apply_parity_tests;
