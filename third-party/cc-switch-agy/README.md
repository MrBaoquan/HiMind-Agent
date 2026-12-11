# CC Switch Antigravity reference

Reference: https://github.com/farion1231/cc-switch/tree/v4.0.52

Copyright (c) 2025 Jason Young. MIT license in [MIT-LICENSE.txt](MIT-LICENSE.txt).

Read `src-tauri/src/agy_config.rs`, `live/project/agy.rs`,
`services/provider/agy_direct.rs`, `services/provider/agy_editor.rs`,
`agy_smoke_tests.rs`, `docs/agy-integration-zh.md`, and
`docs/agy-route-stack-design-zh.md` at this tag. Upstream tests were not run.

Adopted rules: treat legacy Gemini authentication variables as potential launch
overrides; only publish an output limit when a positive context limit is at least
twice it; do not claim OpenAI-mode image support without verified byte transport.
The local modules are `src/app/ai_provider_import/antigravity.rs` and
`src/app/inference_gateway.rs`. HiMind retains its own current-user encryption,
transactions, service IDs, allowlists, drift/sync/cancellation and local tokens.

The private `--gemini_dir` launch design and executable detection were reviewed.
They do not authorize bypassing a rejected isolated client launch. Account,
subscription, MCP/Skills, session database and executor integration were excluded.
URL root normalization was already present via the magpie adaptation; no entire
CC Switch service layer is imported.
