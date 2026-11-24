# octop-gateway protocol attribution

Upstream: https://github.com/TencentCloud/octop-gateway

Pinned source: `f7b419dc61e62b1387ed8196e94d572097662f75`, package version `1.0.4`.

License: [MIT](MIT-LICENSE.txt), Copyright (c) 2026 Octop.

`src/channels/providers/weixin.rs` adapts protocol knowledge and request/response
shapes from the following upstream Python sources into the Agent's existing
Rust HTTP stack:

- `src/octop_gateway/channels/weixin/api.py`
- `src/octop_gateway/channels/weixin/types.py`
- `src/octop_gateway/channels/weixin/login_qr.py`

HiMind owns the new implementation, error classification, bounded response
reading, host-supplied send identity, endpoint checks and tests. No Python
runtime, upstream channel manager, model harness, session database or scheduler
is embedded. The adapter alone does not establish real-account availability or
enable inbound execution.

Source hashes and the reviewed boundary are recorded in the workspace task's
`evidence/r001-start/octop/source-index.json` and `reuse-review.md`. Include this
license notice when distributing the adapted component; release packaging must
verify its inclusion before the corresponding acceptance gate can close.
