# magpie Antigravity adapter attribution

Source: https://github.com/yetone/magpie/tree/531153f25045e445745a3f56ea69efa67ebc7f6c

Copyright (c) 2026 yetone. MIT license in [MIT-LICENSE.txt](MIT-LICENSE.txt).

HiMind ports the configuration ownership/restore rules from
`internal/agent/antigravity.go` and the catalog projection from
`internal/gateway/antigravity_models.go`. Referenced tests:
`antigravity_test.go`, `antigravity_windows_app_test.go`,
`antigravity_agy_held_test.go`, `antigravity_switch_restart_test.go`,
and `wsl_antigravity_test.go`. Their test execution is not claimed.

Local modules: `src/app/ai_provider_import/antigravity.rs` and
`src/app/inference_gateway.rs`.

Differences: reuse HiMind's current-user encrypted restore snapshot,
transaction compensation, binding revisions, service IDs, model allowlists,
sync and drift handling. Only the 2.30+ App file is managed; legacy migration
and WSL writes require separate validation. No account/executor/plugin integration.
Only a local gateway token goes to the client. Unknown catalog metadata is
omitted. Reject catalogs over 32 models rather than silently hiding entries;
reasoning variants are not synthesized. User-added gateway keys survive sync.
The token-scoped `/v1/models` contains both OpenAI `data` and Antigravity `list`
because the existing HTTP boundary intentionally discards query strings.

Required local checks: preserve/restore, idempotence, conflict/drift refusal,
transaction rollback, catalog scope/default order, request model routing,
streaming, and isolated real App selection. Public Enterprise Gateway support
does not make magpie's user-file fields a universal Google configuration API.
