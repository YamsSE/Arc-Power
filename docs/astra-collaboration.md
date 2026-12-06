> Not an OpenCode instruction file. Local Codex collaboration overlay, kept for reference.

# Astra collaboration instructions

These instructions are a local Codex collaboration overlay for this co-working
folder. Keep the shared `AGENTS.md` and `.opencode/opencode.json` unchanged;
OpenCode may use its own subscription-backed agents and model assignments.

## Model roles

- Orchestrator: GPT-6.1-Terra, medium reasoning. Own task selection, migration
  scope, and integration review.
- Implementer, fixer, and reviewer: GPT-6-Luna. Use the highest reasoning
  setting available on the selected host. If Luna `xhigh` is unavailable, use
  `max` and record that limitation.
- Distinguish the delegated engineering-helper role from the Rust registry
  `runas` OS helper. The latter is a fixed entry/action registry path behind
  an authenticated pipe; neither helper role grants permission for unrelated
  elevation or live hardware actions.

## Migration guardrails

- Continue the Tauri 2 / WebView2 migration while retaining the Electron
  compatibility broker where the migration contract still depends on it.
- Prefer one complete, low-risk bridge slice at a time. Preserve the public
  `window.arcPower` bridge, channel counts, role checks, tagged wire semantics,
  mock behavior, and existing Electron behavior.
- Registry apply planning and execution/result reporting are native in
  normal non-mock Tauri runs. Unelevated Tauri uses the strict Rust `runas`
  helper over a one-use authenticated pipe; mock and standalone Electron stay
  compatibility paths. Keep the helper process fence and no-fallback behavior
  intact, and describe this path as source-reviewed until its UAC lifecycle is
  runtime-verified.
- Do not edit shared OpenCode configuration or replace the project's shared
  `AGENTS.md` with these Codex-specific preferences.
- Do not run live IGCL/Sysman/GPU probes. Live fan probes, voltage writes,
  limiter changes, stress runs, or other hardware mutations require the
  approvals specified in `AGENTS.md`.
- Keep runtime and acceptance claims precise: source changes, mock/seam
  evidence, packaged checks, and live desktop/hardware verification are
  different evidence levels.
- Work on a dedicated feature branch when this folder is a Git checkout. If
  Git metadata is missing, do not initialize a repository or claim a branch was
  created.
