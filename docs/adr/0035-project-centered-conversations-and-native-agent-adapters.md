# ADR-0035: Project-centered conversations and native agent adapters

Status: accepted (2026-11-18; implementation and acceptance tracked separately)
Deciders: Product owner and HiMind architecture

## Context

The product owner has made mature conversation UX and integration with DSH,
Codex and Claude the first implementation priority. HiMind already has project
registration, managed-session identities, request receipts, native turn identity,
LocalRun records and real DSH/Codex foundation acceptance. That foundation is not
yet a mature daily conversation client: the workspace view is basic, tool and
human-interaction events are incomplete, and managed Codex is text-only.

T3 Code demonstrates a useful implementation reference: streaming rich messages,
native provider adapters, tool/approval/question activity, drafts, thread controls,
recovery, changes and verification results. HiMind should match those familiar
interactions while retaining its project, capability and application ownership.
This decision accepts that direction; it does not claim those features have
shipped or that every provider supports every operation.

## Decision

1. **Make the shared conversation experience the first priority.** Deliver a
   mature common conversation surface and real DSH, Codex and Claude Code
   adapters before deep media-session integration. Claude means Claude Code's
   native agent runtime in this initial scope. Additional clients use the same
   adapter boundary after these three pass acceptance. Existing A19 evidence is
   a foundation; A17/A18/A20 and other unfinished work remain open.
2. **Keep the experience project-centered.** A conversation belongs to a
   workspace/project and an explicitly chosen executor. Show its actual executor,
   model and access mode; keep creation defaults distinct from the active
   conversation's settings. Preserve HiMind's Chinese desktop language, semantic
   tokens and restrained visual style, with sufficient transcript reading space
   and a stable composer instead of nested management cards.
3. **Share interaction and state across entry points.** Reuse transcript,
   composer, activity rendering, drafts, selection and recovery logic between
   the main AI and workspace views. Render Markdown, code with copy controls,
   incremental text, tools, approvals, questions and linked artifacts. Maintain
   per-conversation drafts, reading positions and bounded history rendering.
   Add search, rename, pin and archive without silently deleting native history.
   Preserve the DSH runtime and existing skills, experts, Office and application
   capabilities; retire a legacy surface only after its needed capability parity
   has been demonstrated.
4. **Adapt real native agents.** Reuse DSH's existing runtime and evolve the
   owned Codex app-server adapter beyond text-only suggestions. Probe Claude
   Code's installed version and supported public SDK/protocol, including ACP
   where suitable, before selecting its control transport. Keep authentication
   owned by the client/provider and use approved credential boundaries. History
   discovery, client configuration registration and controllable native sessions
   are different capabilities. Do not simulate control by editing private client
   databases or interpreting imported transcripts as live sessions.
5. **Keep identity and capability semantics explicit.** Project, managed
   conversation, provider/profile, native thread, native turn, request, Attempt
   and LocalRun identities are related records, not interchangeable IDs. An
   adapter declares and version-checks its actual streaming, tools, attachments,
   models, permissions, approvals, questions, queue/steer, stop, resume, edit/fork
   and rewind capabilities. Enable only operations with a verified implementation.
   Distinguish native resume from a portable handoff containing bounded,
   attributable history and references. A handoff cannot promise hidden
   reasoning, tool state or attachments that the transport does not transfer.
6. **Normalize events without flattening agent behavior.** Common conversation
   events retain provider and source identities, ordering and tool/human-request
   correlation. Separate transient display deltas from durable final state and
   reconcile final messages without duplication. Persist pending human actions;
   route responses to the correct session and turn. Keep provider execution
   completion distinct from host finalization when reconciliation or artifact
   publication is still pending. Unknown events remain diagnosable rather than
   silently marking an unsupported native action successful.
7. **Make submission and recovery trustworthy.** Extend the existing request
   receipt and event-checkpoint substrate instead of creating a second session
   store or scheduler. Persist intent before dispatch, reconcile uncertain
   acknowledgements and protect against duplicate sends. Never automatically
   replay an indeterminate prompt without evidence it was not accepted. Scope
   cancellation to its native turn; do not let a delayed stop cancel a newer
   turn. Reconcile disconnects, host restarts and lost native processes, and show
   uncertainty or required recovery explicitly. Do not claim exactly-once native
   execution where a provider protocol cannot prove it.
8. **Preserve authorization and real results.** Reuse the host capability,
   approval, workspace grant and audit boundaries. Native tools must expose the
   real access mode and human actions rather than bypassing permission checks.
   Show actual file changes/diffs, verification outcomes and artifact links where
   available. Conversation rewind and file rollback are separate operations;
   check scope, shared work and native capability before offering either. Never
   imply that external side effects are undone by rewinding a conversation.
9. **Keep domain state and long-running ownership in their existing layers.**
   Ordinary questions remain conversations. Explicit multi-step work may link an
   existing host-owned Mission/Task/Workflow under ADR-0028/0032, not an automatic
   Mission for every prompt. Domain tools own their documents, assets, selections,
   versions and Timeline. A later media assistant proposes reviewable changes
   against those versions with preview/apply/undo and result links; it does not
   introduce another media engine. Reusable methods require explicit save and
   fresh grants on reuse. The Mission coordination dock remains governed by
   ADR-0032 rather than forcing every workbench into a full-page chat layout.
10. **Use T3 Code as a behavioral and architectural reference.** Reference its
    provider contracts, event projection, recovery and coding-result flows.
    Implement within HiMind's Rust/Tauri/React and Capability Gateway services;
    do not embed an independent Effect/server/session lifecycle. Start from the
    reviewed release v0.1.10 and main commit
    `8cf97b5f06f30a872ce30ab8a888f2ff012365a2`; re-check version-sensitive behavior
    before reuse. If source is reused, retain the applicable license notices.
    Full T3 worktree/PR automation, remote multi-device delivery and all-provider
    parity are later scope, not prerequisites hidden inside this first task.

## Acceptance and rollout

Track implementation in the workspace long task
`20261118-agent-conversation-maturity`. Establish a current source/runtime baseline
and capability matrix first, then deliver shared UX and the three native adapters
through testable vertical slices. Each milestone gets a subsequent evidence
review. A missing login or unsupported provider operation remains visible in the
matrix and cannot be counted as a passing live integration.

Run the repository's affected static and integration gates, then build the actual
changed product before real production-interface acceptance. Cover entry points,
normal interaction, empty/error states, long histories and recovery. Reuse the
existing production instance and official verified-manifest deployment path;
preserve user data and configuration. Do not start another Agent, restart merely
to obtain debugging access, or substitute fixtures for real native-agent proof.
Record process/port/build identity and leave the accepted instance running.
When DOM geometry is unavailable, record it as unverified rather than infer it
from screenshots. The existing validation policy governs evidence reuse.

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
