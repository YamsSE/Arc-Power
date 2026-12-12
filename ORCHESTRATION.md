# Arc Power orchestration workflow

This is the human-readable overview for contributors. The authoritative model
and reasoning assignments live in `.opencode/opencode.json`; this summary must
match it and never contradict it. Maintainers: change `opencode.json` first,
then update this file.

Use this workflow for Arc Power tasks unless the user specifies otherwise.

- Planning and orchestration roles use OpenCode Go DeepSeek V4.1 Flash at High reasoning: `lead`, `scoper`, `researcher`, and `specifier`.
- Implementation role `developer` uses OpenCode Muse Ember 1.1 at Max reasoning.
- Implementation and fixing roles use OpenCode Go DeepSeek V4.1 Flash at High reasoning: `designer`, `debugger`, `evaluator`, and `evolver`.
- Review roles use OpenCode Go DeepSeek V4.1 Flash at Max reasoning: `reviewer`, `review_api`, `review_coordinator`, `review_quality`, `review_security`, and `review_tests`. Use OpenCode Go DeepSeek V4 Pro at High reasoning only when a review needs the stronger model.
- Always use OpenCode Go subscription models, except `developer` which uses OpenCode Muse Ember 1.1 at Max reasoning; never use other free-tier models.
- The coordinating session (`lead`) delegates planning, implementation, fixes, and review to those roles when the available agent tools support them. If the current coordinating model cannot be changed, disclose that and use the delegated orchestration model for orchestration work.
- Assign nonoverlapping file ownership when agents work in parallel. Review changes and integrate findings before reporting completion.
- Follow the user's instructions and the repository's `AGENTS.md`, including hardware safety and Git workflow requirements.
