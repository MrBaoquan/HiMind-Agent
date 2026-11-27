# ADR-0037: HiMind Agent is the primary Mission workbench

Status: accepted (2026-11-23)
Deciders: Product owner and HiMind architecture

## Context

ChatGPT and Claude are the preferred clients for everyday conversations. A Mission
also needs a place to coordinate a running team, handle decisions, inspect real
execution and review what was delivered. The existing HiMind Mission detail already
contains collaboration, delivery and a coordinator conversation. The current P0
proves native scheduled development and recovery using the existing WorkflowRunner.

## Decision

1. **Make the existing HiMind Mission detail the primary collaboration surface.**
   For an active Mission, the coordinator conversation is the primary interaction
   area. Keep the current state and required user actions visible. Plans and their
   revisions, assignments, execution activity, approvals, pending questions and
   results stay available in the same workbench. Put secondary detail in an
   adjacent area or a disclosure as space permits. The Delivery view can take
   priority after completion. Scheduled Missions continue under their durable
   authorization with the workbench closed.
2. **Use a single Mission across entry points.** ChatGPT and Claude may submit a
   goal, follow progress, send authorized instructions or review and take over
   results through the shared capability bridge. A handoff opens the corresponding
   HiMind Mission or result where supported. Desktop and external clients use the
   same Mission identity, canonical plan, events, decisions and published result.
   HiMind core owns authorization, state transitions, leases, recovery and result
   publication. An external client has only the capabilities granted to it and the
   references made available to it. Native session resume, bounded reference handoff
   and new session creation have distinct meanings as defined in [ADR-0035](0035-project-centered-conversations-and-native-agent-adapters.md).
3. **Give each Mission a coordination owner.** The coordinator is a logical role
   that runs on demand. Select its executor or service through the Mission policy,
   independently of worker assignment order. The coordinator uses durable Mission
   state to choose a method, decide whether a team is needed, explain progress and
   propose plan changes. A small Mission may use a single native implementer
   with the verification required by the task. Larger Missions can assign distinct
   deliverables and independent review. Experts supply versioned methods and
   Skills. Execution bindings identify actual executors, models and roles. Native
   delegation stays within the executor's verified capabilities and authority.
   An installed expert pin is required when policy or the selected method calls for
   it. A catalog recommendation alone does not make an expert a launch requirement.
4. **Apply changes through the shared Mission service.** A status question reads
   observed state. A direction change records the request, actor, base plan revision
   and outcome. The host validates authority, budget and current state before
   applying changes. A repeated request resolves to the same persisted receipt.
   Eligible changes within the approved adjustment policy can
   apply automatically. Additional authority requires explicit approval. Preserve
   completed evidence and keep unaffected work running. Change pending work in a
   new revision. For affected active work, use verified native steering when
   available, wait for a safe checkpoint or confirm a stop before replacing the
   attempt. Show the actual receipt, including when a change is waiting or failed.
5. **Reuse the execution contract.** Mission owns a specific goal and its lifecycle.
   Workflow describes a reusable method. Workspace conversations, native Workflow
   development steps and Missions share verified provider capabilities and native
   permission mappings while keeping their respective session and attempt lifecycles.
   Pure inference steps can use the text or structured-output AI service. Codex,
   Claude Code, official DeepSeek Harness and OpenCode are execution adapters.
   ChatGPT and Claude remain client surfaces. T3 Code remains an implementation
   reference. The existing retirement of the embedded DSH entry still applies.

## Implementation and acceptance

1. **First P0 success.** Finish the Codex native Full Access scheduled path and
   verify a real, naturally triggered occurrence in an authorized workspace. Open
   its existing Mission detail in the installed HiMind Agent. Match the occurrence,
   Mission and attempt to the visible state and final delivery. Follow the functional
   test, independent review, checkpoint, diff and Artifact evidence from that view.
   Tie the notification to the same published result. Fix any gap that prevents the
   existing workbench from showing those facts. The small pilot can prove the shared
   path. The original build-animation task keeps its separate acceptance.
2. **P0 recovery and direction change.** Verify restart or interruption without
   duplicate execution, edits or publication. Then use the same execution path to
   change a running Mission from HiMind. For example, retain the completed work and
   switch the remaining work to build tests. Verify one matching request receipt and
   revision, truthful handling of affected active work, retention of completed
   evidence and continued unrelated work where present. Test replay and stale revision
   rejection. Add these checks to the existing acceptance matrix.
3. **P1 client bridge and adapter coverage.** Verify that a ChatGPT or Claude
   handoff resolves the same Mission and result, including the backlink into HiMind.
   Prove each executor's capabilities separately. Ordinary conversation UI closeout
   remains P2 and follows v0.3. Keep source, fixture, installed candidate and real
   execution evidence distinct.

## Relationship to earlier records

[ADR-0028](0028-host-owned-collaboration-mission-handoff.md) and the
[Mission core boundary](../mission-core-client-boundary.md) govern host ownership.
This record refines [ADR-0032](0032-sustainable-coordination-and-dynamic-mission-workbench.md)
decision 6 by making the coordinator conversation primary in the active workbench.
Its incremental change and verification rules still apply. It refines
[ADR-0029](0029-expert-team-entry-and-parallel-mission-execution.md) decision 2 by
making teams and expert pins depend on the task and policy. It clarifies
ADR-0035 decision 3 for Mission interaction and uses the
[native executor contract](../native-executor-mission-contract.md) for execution.

## Alternatives considered

- An external chat as the primary Mission surface was rejected. Coordinating work
  would depend on that client's ability to show current authority, pending decisions
  and complete execution evidence.
- A separate collaboration page and runtime were rejected. The existing detail view
  and shared Mission services already own the relevant state and controls.
- A fixed team or permanent coordinator process was rejected. Task complexity
  determines the need for a team, and durable Mission state supports on-demand
  coordination.

## Consequences

The existing workbench becomes part of P0 acceptance for real scheduled delivery
and runtime direction changes. The current keyword-based team picker and the first
Codex role as coordinator are transitional implementation choices. This accepted
record defines the target architecture and its acceptance, separate from runtime
implementation and installed evidence.
