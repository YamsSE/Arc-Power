# Arc Power orchestration workflow

This is the human-readable overview for contributors. The authoritative model
and reasoning assignments live in `.opencode/opencode.json`; this summary must
match it and never contradict it. Maintainers: change `opencode.json` first,
then update this file.

Use this workflow for Arc Power tasks unless the user specifies otherwise.

- Planning and orchestration roles use OpenScale DeepSeek V4.1 Flash at High reasoning (`openscale/deepseek/deepseek-v4.1-flash#high`): `lead`, `scoper`, `researcher`, and `specifier`.
- Implementation role `developer` uses OpenScale DeepSeek V4.1 Flash at Max reasoning (`openscale/deepseek/deepseek-v4.1-flash#max`).
- Implementation and fixing roles use OpenScale DeepSeek V4.1 Flash at High reasoning (`openscale/deepseek/deepseek-v4.1-flash#high`): `designer`, `debugger`, `evaluator`, and `evolver`.
- Review roles use OpenScale DeepSeek V4.1 Flash at Max reasoning (`openscale/deepseek/deepseek-v4.1-flash#max`): `reviewer`, `review_api`, `review_coordinator`, `review_quality`, `review_security`, and `review_tests`.
- Always use OpenScale DeepSeek V4.1 Flash for all roles; never use other free-tier models.
- The coordinating session (`lead`) delegates planning, implementation, fixes, and review to those roles when the available agent tools support them. If the current coordinating model cannot be changed, disclose that and use the delegated orchestration model for orchestration work.
- Assign nonoverlapping file ownership when agents work in parallel. Review changes and integrate findings before reporting completion.
- Follow the user's instructions and the repository's `AGENTS.md`, including hardware safety and Git workflow requirements.
