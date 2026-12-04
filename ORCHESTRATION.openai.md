# Arc Power orchestration workflow — OpenAI provider

> **Conditional activation.** This OpenAI mapping applies **only when an OpenAI
> model is selected as the active model** (for example in `.opencode/opencode.json`
> or the session's selected model). When the active model is not an OpenAI model
> — e.g. the current OpenCode Go setup — the mapping in `ORCHESTRATION.md` applies
> instead.

> **Reference/prepared alternative, not the active configuration.** The active
> project config is `.opencode/opencode.json` and it currently targets OpenCode
> Go, so the models below are **not** what this repository runs today. Switching
> providers is done by changing `.opencode/opencode.json` to the OpenAI IDs —
> editing this document does nothing on its own, and this file is not a switch.

The configured provider's models are authoritative in `.opencode/opencode.json`.
This summary must match that file; if they disagree, the config wins.

Use this workflow for Arc Power tasks unless the user specifies otherwise.

The table below is the OpenAI-provider mapping. It applies **only when an OpenAI
model is the active model**; otherwise `ORCHESTRATION.md` governs.

| Role | Model |
| --- | --- |
| Planning/orchestration (`lead`, `scoper`, `researcher`, `specifier`) | `openai/gpt-6.1-terra#medium` |
| Implementation/fixing (`developer`, `designer`, `debugger`, `evaluator`, `evolver`) | `openai/gpt-6.1-terra#low` |
| Review (`reviewer`, `review_api`, `review_coordinator`, `review_quality`, `review_security`, `review_tests`) | `openai/gpt-6.1-terra#high` |
| Review escalation (only when needed) | `openai/gpt-6.1-terra#xhigh` or `openai/gpt-6.1-terra#max` |

- When latency matters more than depth, `openai/gpt-6.1-terra-fast` is the
  alternative to `openai/gpt-6.1-terra`; keep the same per-role reasoning levels.
- The coordinating session (`lead`) delegates planning, implementation, fixes,
  and review to those roles when the available agent tools support them. If the
  current coordinating model cannot be changed, disclose that and use the
  delegated orchestration model for orchestration work.
- Assign nonoverlapping file ownership when agents work in parallel. Review
  changes and integrate findings before reporting completion.
- Follow the user's instructions and the repository's `AGENTS.md`, including
  hardware safety and Git workflow requirements.
