# ADR-0035: Project-centered conversations and native agent adapters

Status: accepted (2026-11-18; priority re-baselined 2026-11-21; native-executor direction clarified 2026-11-23)
Deciders: Product owner and HiMind architecture

## Context

HiMind Agent is the project and workspace substrate for capabilities, MCP,
Skills, scheduled missions, and cross-executor orchestration. ChatGPT and Claude
are the user's primary daily conversation clients. DSH, Codex, Claude Code, and OpenCode
are executors that HiMind may discover, manage, call, or coordinate. A scheduled
mission must remain useful when the user is away from the computer: it needs a
durable request identity, isolated workspace, real execution, persisted events,
checks, checkpoint, diff/artifact links, and notification with recovery after
failure or restart.

The active implementation contract is the long task
`20261119-conversation-mission-dsh-maturity`. The original HiMind-Agent
extension build-animation pilot remains a tracked recovery case. The first
native-development milestone is a fresh natural scheduled success, which may
use an independently authorized small project; the original pilot is not its
sole gate. Source, fixtures, isolated installations, and production runs are
separate evidence tiers; none may stand in for a production occurrence.

The ordinary conversation surface remains important, but it is a later closeout
after the autonomous collaboration path is reliable. The accepted v0.3 preview
and specification define the remaining UI work. HiMind should not become a
copy of ChatGPT, Claude, or T3 Code.

## Decision

1. **Make autonomous collaboration reliability P0.** Complete and verify the
   vertical path `schedule trigger -> project/workspace resolution -> isolated
   worktree and lease -> actual executor -> durable events and replay -> tests
   -> checkpoint -> diff/artifacts -> notification`. Persist intent before
   dispatch, reconcile uncertain receipts by stable request/occurrence ID,
   scope stop to the current turn, and fail closed when evidence is missing.
   Pause, resume, retry, approval, pending questions, human takeover, and
   restart recovery must preserve the original request and must not repeat a
   send or workspace mutation without proof it is safe.
2. **Keep product and executor identities separate.** A project, workspace,
   scheduled occurrence, Mission, managed conversation, provider/profile,
   native session, native turn, request, Attempt, and LocalRun are related but
   non-interchangeable records. A provider declares its verified streaming,
   tools, attachments, models, permissions, approvals, questions, queue/steer,
   stop, resume, edit/fork, and rewind capabilities. Enable only operations
   backed by a real adapter. Distinguish native session resume from a bounded
   history/file-reference handoff and from creating a new session; a handoff
   does not transfer hidden reasoning, tool state, or unsupported attachments.
3. **Connect ChatGPT and Claude through a capability bridge.** They remain the
   preferred everyday conversation clients. HiMind is the primary Mission workbench
   under [ADR-0037](0037-himind-primary-mission-workbench.md).
   Project/workspace context, Skills, MCP, files, tasks, checkpoints, diffs,
   tests, artifacts, and result backlinks may be projected to those clients.
   Native opening and bounded handoff are supported where proven. The bridge
   must report the actual executor state and must never describe a partial
   handoff as full hidden-context migration.
4. **Retire the HiMind-built-in DSH conversation entry, retain the official
   DSH execution adapter.** New product navigation and new-session paths must
   not create the retired embedded DSH conversation. Keep provider/ACP
   integration, external-program discovery and version probing, native session
   binding, project/Skills/MCP projection, events, approvals, stop, resume, and
   result backlinks. Existing history may remain readable for compatibility.
   This retirement does not remove the official DSH installation or its managed
   execution capability.
5. **Keep recovery and authorization in the existing host layers.** Extend the
   request-receipt, event-checkpoint, Mission, workspace-grant, approval, and
   audit stores instead of introducing a second scheduler/session lifecycle.
   Keep provider completion distinct from host finalization while checks,
   checkpoint, artifact publication, or notification are pending. Unknown
   events and uncertain acknowledgements remain diagnosable and require
   reconciliation; do not claim exactly-once native execution where the
   protocol cannot prove it. Show actual file changes, verification outcomes,
   and artifact links. Conversation rewind and file rollback are separate
   operations with independent scope and capability checks.
6. **Finish the conversation UI as P2 closeout.** Use the accepted v0.3
   specification and preview to repair final-candidate, installed-build, and
   production evidence gaps: conversation-first hierarchy, readable history,
   stable composer, mature activity/error states, and truthful executor
   settings. Do not expand this phase into a full ChatGPT, Claude, or T3 clone,
   and do not reintroduce the retired DSH entry.
7. **Use [T3 Code][t3-provider-reference] as an implementation reference.**
   For Codex, Claude Code, and OpenCode, reuse the design distinctions between
   provider type, configured instance, advertised operations, and operations
   verified for that instance. Map host permission ceilings to each native
   protocol. Bind control requests to the instance, session, and active turn;
   resume from observed checkpoints and surface lost approval callbacks.
   Use each native executor's real tools for scheduled development as well as
   interactive execution; a separate scheduling grant must not silently turn
   Full Access into read-only JSON patch generation and host-applied edits.
   Preserve exact attempt ownership without making per-file patch application
   the general execution model. Distinguish Claude Code from Claude Agent ACP, and prefer OpenCode's ACP
   route where the installed version supports it. T3 is not a
   first-wave client integration or product dependency. Do not embed a second
   server, Effect/session lifecycle, or promise T3's provider parity, remote
   delivery, or PR automation.
   See the [adapter mapping and evidence](../reviews/t3-provider-adapter-reference-20261121.md)
   for the protocol details to reuse and the checks that still gate enablement.
8. **Implement the confirmed native-executor contract.** The
   [2026-11-23 contract](../native-executor-mission-contract.md) supersedes the
   historical restricted scheduled-candidate route as the target for new work.
   Offer explicit native permission modes, including Full Access, and persist
   bounded workspace/schedule authorization without requiring a new per-file
   approval for every generated plan inside that authorization. HiMind owns
   orchestration, leases, durable events, independent verification and delivery;
   executors own native development and test operations. Prove one fresh natural
   scheduled success path first; retain the original r060 recovery as a separate
   reliability case. This decision is not an implementation or acceptance claim.

[t3-provider-reference]: https://github.com/pingdotgg/t3code/tree/d51d8c4766f6c8760d5db9428596b98c4f81eab1

## Acceptance and rollout

Track implementation and evidence in
`C:/Users/mrma6/Documents/HiMindExtensions/.himind/long-tasks/20261119-conversation-mission-dsh-maturity/`.
First prove a fresh natural scheduled occurrence using Codex native Full Access
in an authorized workspace, with reviewable native tool execution, functional
tests, independent review, checkpoint, diff, artifacts, and notification.
Then prove stop, interruption/restart recovery, and retry without duplicate
dispatch, modification, or publication for the same execution contract. P0
requires both the normal-success and reliability evidence; the original r060
pilot remains an honest separate recovery record rather than the sole gate
before normal-success validation. P1 records the ChatGPT/Claude bridge
boundaries and DSH entry retirement; P2 records only the remaining v0.3 UI gaps.

Run the repository's affected static and integration gates before building the
changed product. For production acceptance, verify the actual installed
process, build/runtime identity, executor capability, and occurrence evidence;
do not substitute fixtures, screenshots, source inspection, or historical
install records. Record each result as `source`, `fixture`, `isolated_install`,
`production`, or `human`, and keep missing production or human evidence open.
The repository validation policy governs reuse, build roots, locks, and
deployment. Do not start an unrelated Agent, modify user credentials, or write
the pilot workspace without applicable task or persistent workspace/schedule
authorization.

## Relationship to earlier records

ADR-0027 keeps application capability ownership; ADR-0028 and ADR-0032 retain
Mission/Workflow ownership and incremental coordination. ADR-0033 owns AI client
source configuration lifecycle, which is not native session control. ADR-0016,
ADR-0023 and ADR-0034 retain explicit service/model/protocol routing. This record
adds the shared conversational experience and native-adapter contract without
replacing those services or rewriting their historical acceptance.

## Alternatives considered

- **Only restyle the current transcript.** Rejected because tools, approvals,
  native control and recovery would remain incomplete even with polished text.
- **Keep an embedded client as the sole experience.** Rejected as the final
  architecture because project entry points and conversation semantics would
  remain fragmented. Existing surfaces may remain during capability migration.
- **Fork or embed all of T3 Code.** Rejected because an additional backend,
  persistence model and process lifecycle would duplicate HiMind's foundation.
- **Treat every executor as plain request/response text.** Rejected because this
  hides native tools, human requests, capabilities and uncertain execution state.
- **Turn every conversation into a Mission.** Rejected because ordinary Q&A does
  not require a persistent execution plan or new scheduling authority.

## Consequences

HiMind converges with familiar AI clients in everyday interaction. Its product
emphasis comes from first-class project/domain context, installed capabilities,
reviewable results and explicit method reuse, rather than different chat habits.
T3 Code can also integrate tools and other domains; those labels alone are not a
claim of unique capability. Native protocols and client releases create ongoing
compatibility and regression work. Truthful capability differences, durable
recovery and real three-provider acceptance take priority over a wider selector
with nominal integrations.
