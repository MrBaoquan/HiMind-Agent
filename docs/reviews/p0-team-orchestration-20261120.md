# P0 Team Board: Scheduled Mission Reliability

Task contract: `.himind/long-tasks/20261119-conversation-mission-dsh-maturity/`
Code baseline: `28538607975e71401ff3ea3d41c3f756009e1e1f`
Pilot: `schedule-extension-build-animation`, workspace `wsp-1795004413519-9b6b1566`, project `prj-1795004413519-8af5cde8`.

The current recovery batch began with 255 porcelain paths, including untracked files, and no staged changes. The raw baseline is `E:/HiMindAgentBuilds/shared-v1/evidence/p0-completion-recovery-20261121/git-status-before.txt`; do not compare default directory-collapsed status counts with `--untracked-files=all`. Preserve existing changes. The integration owner is the root agent. Shared Rust contracts remain single-writer; independent audits are read-only.

## Board

| ID | State | Owner | Scope | Acceptance | Merge gate |
| --- | --- | --- | --- | --- | --- |
| P0-A | Done | `/root` (integrator) | Reconcile prior source audits with current `src/scheduler/**`, `src/app/mission_dispatch.rs`, run ledger and evidence index | Separate source/fixture/isolated/production evidence; identify remaining result and recovery gaps | Integrator diff review completed; audit evidence still cannot substitute for pilot production proof |
| P0-B | Review | `/root` | Atomic completion preparation; checkpoint/result recovery; durable notification dispatch claim and exact JSON CAS | r2 targeted tests and bins check pass with stable inputs; production still open | Independent source/evidence review, current candidate and installation gates before production proof |
| P0-C | Running | `/root/adr35_alignment` | Read-only independent r2 source and evidence review | Audit deferred completion, repair provenance, cross-lease recovery, notification uncertainty, helper processes and unique test counts | No source edits/builds; handoff names residual blockers and evidence tier |
| P0-D | Review | `/root/executor_boundary_audit` | DSH, Codex and Claude Code evidence boundary audit | `executor-evidence-boundaries-20261121.md` records real support without extrapolation | 37 link targets checked; historical production does not close this pilot |
| P0-E | Running | `/root/contract_priority_audit` | Read-only reconcile the existing pilot occurrence and Mission; prepare its exact review contents | Existing r060 Mission `mission_1795144311112_4505af49` is planned; never trigger or create a duplicate | User approves the exact Mission before execution or write access; current source must pass production admission |
| P0-F | Running | `/root/executor_boundary_audit` | Read-only current candidate and caller-admission review | Identify necessary current checks and provable reuse from exact inputs | No source edits/builds; integrator alone executes any build |
| P1-A | Backlog | Unassigned | Client handoff contract: native resume vs bounded history/file handoff vs new session | Correct capability and result backlinks from source/runtime facts | API/UI tests and provider boundary review |
| P1-B | Backlog | Unassigned | Retire built-in DSH product entry while keeping official DSH adapter | No bundled conversation entry; managed provider remains supported with old history readable | Retirement browser check plus ACP/provider regression |
| P2-A | Backlog | `/root` | v0.3 final-candidate and installed UI gaps only | Isolated evidence remains separate; AiEntry, production Diff and Artifact backlink are not overstated | Relevant production evidence exists before marking complete |

## Shared Rules

- Use one writer for `src/scheduler/**`, `src/app/mission_dispatch.rs`, `src/mission/**`, and shared runtime/result contracts until an isolated checkout is built from the exact reviewed source state.
- No card may infer production behavior from source, fixture, prior screenshots, or a historical installation receipt. Record the evidence tier for each claim.
- Preserve failed and indeterminate request receipts. Reconcile by stable request/occurrence ID before considering any retry.
- The pilot remains `human_confirm`. Global approval settings do not replace task-level approval; creating a reviewable Mission is allowed, executing its plan is not.
- A card moves to Review only with its handoff and focused verification. Shared code moves to Merged only after integrator diff review, affected tests, and evidence-path review.

## Baseline And Validation

The source baseline is `28538607975e71401ff3ea3d41c3f756009e1e1f`. Earlier failures remain historical evidence. The current batch freezes completion preparation in the final verification transaction, publishes that exact preparation after lease revalidation, recovers missing terminal publication without invoking the executor again, and records notification dispatch claims before external delivery. A lost external notification receipt stays uncertain and is not automatically resent; this does not claim exactly-once external delivery.

r2 finished at 2026-11-21 06:53:45 +08:00: completion 2, checkpoint 7, host admission 3, dispatch 32, Mission store 121 and scheduler 45 passed. There are 210 passing executions / 208 unique passing tests because the two completion tests also occur in the store filter. Two helper entries are ignored (`host_check_interruption_worker`, `preapproval_worker`); their parent tests use child processes. `cargo check --locked --bins` passed. The nine recorded source/lock inputs match current hashes. Raw result: `E:/HiMindAgentBuilds/shared-v1/evidence/p0-completion-recovery-20261121/runs/r2/result.json`. This is source/fixture evidence, `production_e2e=false`, `deployable=false`.

r1's seven dispatch failures are retained. `python` resolved to a Windows Store placeholder (exit 9009); r2 supplied bundled Python 3.12.14 only in the test process PATH. No business gate or global environment was relaxed.

Next: integrate the independent reviews, prepare a current candidate through the repository gates, and reconcile the existing r060 planned Mission. Do not create another pilot, invoke a real executor or modify the pilot workspace before task-level `human_confirm`. Any production switch still requires a safe window and the existing installation/rollback gates. No current-source production proof is claimed.
