# ADR-0036: Extensible native IM channels and optional workbench integration

Status: accepted (2026-11-21; architecture accepted, implementation and live acceptance pending)
Deciders: Product owner and HiMind architecture

## Context

The owner uses two environments. The private computer primarily develops and
uses a standalone personal Agent; personal WeChat is its first required IM.
The office computer has the organizational Dashboard and Agent environment;
DingTalk is the organization's communication entry point. Neither path replaces
the other. More native personal IM providers will follow WeChat.

The Agent already has interaction envelopes, local principals and optional
delegated identities, managed conversations, durable request receipts, Mission,
Workflow, scheduling, LocalRun, credential storage and outbound notifications.
The notification module explicitly does not own inbound conversations. The
existing interaction source enum includes individual surfaces such as DingTalk;
it is not yet a dynamically extensible IM registry. Connector policy currently
addresses connector IDs, so instance and management ownership must be explicit
before organizational policy is applied to personal channel credentials.

The Agent's existing business-integration protocol defines Dashboard as an
optional trusted organization provider. The organization-facing design keeps
channel services, business conversations, work items, agent runs and delivery
records on that side. Exact deployed Dashboard modules, protocol versions and
their mapping to new local Mission/conversation paths require an office baseline;
this ADR does not assert that those paths are already connected.

## Decision

1. **Make native IM an independent Agent capability.** Personal WeChat works
   without a Dashboard deployment, account, delegated identity or worker.
   Office DingTalk remains in Dashboard channel-services. Both paths call the
   Agent's application services with their actual principals and permissions.
2. **Build a provider-neutral channel framework, with WeChat first.** A
   versioned registry supplies provider IDs, configuration schemas, capabilities,
   health and adapter factories. Adding a provider within the existing contract
   adds an adapter package and registration, not platform branches in Session,
   Mission or executor code. Existing persisted source values remain readable;
   introduce a generic channel source/reference through an explicit compatible
   contract migration, not by silently changing strict v1 envelopes.
3. **Separate three identities.** A provider definition identifies protocol
   code. A channel instance identifies one configured account on one Agent
   installation. A principal binding maps a verified external sender to an
   allowed local principal and remote scope. QR authorization creates channel
   credentials; it does not authorize every sender to control the machine.
4. **Keep transport adapters narrow.** Adapters authenticate to the platform,
   connect, parse messages, transfer bounded media and deliver replies. Host
   services resolve principals, select sessions, admit commands, call models,
   create Missions and authorize actions. Adapter-supplied identity and action
   fields are untrusted until checked by the host. Transport callbacks never
   directly execute native tools, model prompts or capabilities.
5. **Let the host supervise persistent channels.** A single owned service lease
   controls receiving for an account; desktop and MCP companion processes must
   not compete for its polling or WebSocket connection. Start, stop, drain,
   crash recovery, configuration generation and credential revocation are host
   responsibilities. An official adapter may run in a supervised subprocess.
   Reusing a transport library does not embed another Agent harness, session
   store or scheduler. Ordinary request/response plugin invocation must not be
   assumed to support a long-lived service before that contract exists.
6. **Normalize messages and report capabilities truthfully.** Common envelopes
   carry instance, external message/conversation/sender/thread identities,
   timestamps, reply references and attachment handles. Provider declarations
   describe DM/group/topic support, media, native actions, message editing,
   streaming, proactive-send constraints and delivery receipts. The host renders
   supported forms and falls back to bounded text or milestones. Unsupported
   actions remain disabled; native platform metadata does not grant authority.
7. **Reuse one conversation and execution substrate.** Channel endpoint
   bindings reference the existing managed conversation and optional active
   Mission. Desktop can open the same conversation. Ordinary questions do not
   create Missions. A normal personal conversation needs no organizational
   project; tool execution still requires an explicit permitted local workspace.
   This refines ADR-0035's project-centered entry default without removing
   workspace authorization. Never invent an empty workspace to satisfy a UI or
   native runtime's working-directory requirement.
8. **Freeze context per request.** Resolve and persist installation, channel
   instance, principal binding revision, personal/organization realm, optional
   workbench connection, workspace, conversation and reply target at admission.
   A later active-workbench or endpoint selection change applies to new work,
   never silently retargeting an in-flight request. Business facts and grants
   are revalidated when used; a frozen reference is not permanent permission.
9. **Keep personal and organizational ownership explicit.** Personal channel
   credentials, sessions and tasks stay local unless explicitly shared under an
   applicable policy. Organization capabilities require the corresponding
   verified delegated identity. Organization policy may govern its resources
   and explicitly managed instances, not implicitly revoke a private instance
   by a global provider ID. Sending organizational results to personal WeChat
   requires an allowed egress policy as well as resource access.
10. **Persist delivery intent and uncertainty.** Store inbound events before
    committing receive cursors or acknowledging them where the protocol permits.
    Deduplication includes channel instance and stable platform event identity;
    identical text alone must not collapse distinct user messages. Reuse durable
    session and Mission request receipts. Outbound delivery has its own outbox,
    attempt and uncertain state, separate from execution. A lost send response
    never causes a prompt or side effect to be rerun. Without provider evidence,
    ambiguous delivery requires reconciliation or explicit operator action;
    neither execution nor message delivery is advertised as exactly once.
11. **Unify events, subscriptions and responses.** Desktop, channel and schedule
    work publish the same durable application facts. Explicit subscriptions and
    egress checks select personal IM, desktop or workbench delivery. Reuse the
    existing notification safety rules while keeping inbound and delivery
    records separate from the legacy notification configuration. Responses bind
    to an exact pending question, approval, task revision or native turn, with
    actor validation, expiry and replay protection. The original approval or
    runtime owner settles the decision; displaying a button is not authorization.
12. **Keep Dashboard an optional organization provider.** It owns organizational
    facts and business WorkItems; Agent owns local conversations, Missions and
    execution facts. Bind their IDs explicitly, publish allowed projections and
    route supported commands through the existing verified boundary. Dashboard
    outages do not disable personal IM. A native IM deployment does not require
    copying office credentials or a Dashboard onto the private computer.
13. **Scope the first transport honestly.** Validate the WeChat iLink Bot-style
    QR and long-poll path against the owner's actual account before committing
    to a dependency. Verify eligibility, bot identity, media, send windows,
    session expiry and reconnect behavior. First delivery targets paired DM;
    groups, voice control, full contact/history access and an offline relay are
    outside v1. An offline computer cannot provide an immediate local response.
14. **Prove extensibility and real use separately.** Add a second minimal test
    provider after the core contract is frozen, demonstrating registration,
    instance isolation and rendering fallback without changing Session/Mission
    semantics. That proof does not replace real WeChat, real executors, desktop
    UI or office-environment acceptance.
15. **Adapt the Octop gateway protocol into the existing Rust stack.** Pin
    `TencentCloud/octop-gateway` at
    `f7b419dc61e62b1387ed8196e94d572097662f75` (MIT, package 1.0.4), and retain
    attribution. Reuse its QR/API/message-format knowledge, with host-owned
    durable cursors, sender authorization and stable outbound identities.
    Do not embed its processor queue, Python platform SDK set or Octop harness.
    The [reuse decision](../native-im-octop-reuse-20261121.md) records rationale
    and limitations. Account eligibility and proactive delivery remain live
    acceptance inputs.
16. **Separate channel providers from execution providers.** `weixin` identifies
    an IM transport; `acp.deepseek-harness` identifies an execution runtime.
    A personal ChatOnly managed session selects and freezes one available
    execution provider at creation, persists that identity in its session and
    receipt, and uses it for all turns in that session. A provider change must
    create a new managed session or pass an explicit versioned migration; it
    must never silently retarget an in-flight or existing session. Selection
    does not grant workspace, tool, organization or Mission permissions.
    Capability differences and availability are advertised from the actual
    execution-provider registration. Ordinary IM ChatOnly remains independent
    of Mission; Mission continues to own long-task state and recovery.
    The host-resolved creation intent and its idempotency fingerprint also bind
    the authenticated installation/principal, channel instance and route
    generation, provider ID plus observed runtime/installation version, and
    the exact execution scope: no workspace, or an authorized workspace grant
    ID, revision and canonical root. Channel payloads cannot choose an
    arbitrary provider version, executable, route or workspace. Reusing a
    request ID with any changed binding is a conflict; stale route/grant state
    or provider version drift fails closed without fallback. Existing legacy
    ChatOnly rows whose creation version was not recorded remain explicitly
    unpinned; a migration must not invent a historical version or silently
    rebind them.

17. **Keep session selection independent of pairing.** A verified personal
    endpoint starts with a default ChatOnly session. It can list and select
    explicitly authorized managed sessions, including eligible desktop sessions.
    The selected session retains its execution provider and scope. IM can show
    the active session, provider, workspace and permission mode. Selection
    changes the destination for new requests. Existing admissions, pending
    responses and Missions retain their original session and scope, subject to
    current revocation and expiry checks. The host resolves separate workspace
    grants before dispatch and asks the user to select an ambiguous target.
    On WeChat, `/new <codex|claude|deepseek> <workspace-grant-id>`
    selects a grant already confirmed in desktop settings. The ID is the
    one shown in the workspace's existing index or development command.
    `/context` shows the workspace name and its granted operation. The
    grant targets explicit Mission commands. Ordinary turns use the personal
    ChatOnly runtime, and the workspace remains governed by the Mission
    permission and candidate workflow.

## Architecture

```mermaid
flowchart LR
  WX[Personal WeChat] --> WA[WeChat adapter]
  IM[Future IM providers] --> PA[Provider adapters]
  WA --> CH[Agent channel host\ninstances, bindings, inbox/outbox]
  PA --> CH
  CH --> AS[Existing application services\nconversation, authorization, Mission]
  UI[Agent desktop] --> AS
  DT[Office DingTalk] --> WB[Optional organization workbench]
  WB --> BP[Verified business-provider boundary]
  BP --> AS
  AS --> EP[Execution-provider registry\nCodex, Claude Code, external ACP]
  EP --> EX[Existing runtimes, Workflow and scheduler]
```

Arrows show admission paths; results return through explicit subscriptions and
authorized reply targets. The shared application layer does not merge personal
and organization identities or copy their credentials.
### Mission and native IM ownership boundary

Mission is the sole owner of canonical Mission attempts and recovery, workspace write leases, checkpoints and verification, occurrence-to-Mission association, terminal facts, frozen result preparation/publication, and generic notification intent/idempotency receipts. A scheduler or occurrence record may hold a Mission-owned projection, but it must retain the exact Mission/event identity and must not become a second independently authored result.

The Agent exposes stable, versioned, read-only Mission result references to channel consumers. Resolving a reference grants neither file access nor permission to send, and never triggers Mission recovery. A generic Mission notification intent carries its stable notification ID and result reference, without a WeChat endpoint. Its receipt records publication/intent state, not provider delivery.

The native IM channel owns pairing, sender/principal/owner checks, subscriptions, endpoint and route-generation authorization, and the provider delivery outbox/transport. It consumes the Mission reference, creates at most one channel delivery intent for the exact notification ID and authorized endpoint generation, and records accepted/rejected/unknown provider evidence. Unknown delivery is reconciled against the original request; it never reruns the Mission or blindly resends. Mission generic notification receipts and provider receipts are separate records linked by the notification ID.

Accordingly, R062 terminal reconciliation, R063 completion/result publication and read-only references, and R064 committed-Mission link recovery belong to the Mission core integration. The IM implementation consumes its stable API and retains only channel-specific authorization and delivery behavior.

## Implementation and acceptance

The versioned [implementation plan](../native-im-implementation-plan-20261121.md)
defines phases, proposed contract records, source ownership and migration gates.
The [acceptance scenarios](../native-im-acceptance-scenarios-20261121.md) define
A01-A21 with actors, steps, expected facts, evidence and pass rules.

### Clarification addendum (2026-11-22): DSH terminology and current execution path

“DSH” previously referred to two distinct components. The legacy HiMind
embedded DSH conversation entry/runtime is retired under its existing product
direction. The separately installed official DeepSeek Harness ACP execution
provider, registered as `acp.deepseek-harness`, is a different integration and
remains supported. Its external-program discovery/launch path is
`src/runtime/acp/deepseek_harness.rs`; personal ChatOnly currently calls it via
`src/session_service/personal_chat.rs`. Do not remove this ACP adapter as a
consequence of retiring the legacy embedded entry.

The implementation gap is per-session choice and binding: current ChatOnly is
fixed to the external DeepSeek Harness provider. The next contract adds IM
selection and durable provider identity for Codex, Claude Code and the external
DeepSeek Harness, with session receipts, desktop continuation, permission
revalidation and truthful provider capability handling. This clarification
changes product semantics and acceptance scope only; it does not itself change
business source or authorize a production switch.

The repository baseline is the Agent source and its
[business-integration protocol](../business-integration-protocol.md), together
with the owner's explicit personal/office constraints. The current upstream
Dashboard implementation and actual WeChat transport remain versioned M0/M4
verification inputs; source availability is not a live-acceptance result.

Execution state is tracked in the workspace long task
`.himind/long-tasks/20261121-agent-native-im-weixin/`. Establishing this ADR and
task does not start implementation, pair an account, send a message, register a
schedule, deploy binaries or declare any feature accepted.

Reuse the running production Agent for extension and product-interface
acceptance. Build the actual changed artifact, refresh the real entry, cover
entry/normal/empty/error states and leave the Agent running. Do not restart to
obtain debugging access or create an empty profile/second Agent. An explicitly
authorized host update follows the verified-manifest deployment path. Preserve
existing dirty work, identities, skills, plugins, schedules and AI-service data.
Record PID, executable, port, production profile, build hashes and actual
workspace count. Record unavailable DOM geometry as unverified. Office live
acceptance remains open until the owner can use that environment; local fixtures
may prove rejection contracts but cannot substitute for an organization run.

## Alternatives considered

- **Only use Dashboard IM.** Rejected: it makes private personal use depend on
  an organizational service and identity the user does not need on this machine.
- **Build WeChat-specific chat and task handlers.** Rejected: additional IMs
  would duplicate state, recovery and authorization, fragmenting desktop work.
- **Embed Octop as a second assistant.** Rejected: a transport dependency may
  be useful, but an additional harness, data model and scheduler duplicate the
  Agent's core services. Record upstream versions and licenses if reused.
- **Treat every channel as a webhook notification.** Rejected: receiving,
  pairing, interactive responses and recovery require a bidirectional contract.
- **Merge all endpoints or identities automatically.** Rejected: identical
  human ownership does not transfer organization permissions or egress consent.
- **Implement all platforms and a public plugin ecosystem first.** Rejected:
  a versioned extension contract plus a second test adapter proves the boundary;
  actual product quality is first established on personal WeChat.

## Consequences

Native IM becomes an independently usable Agent surface. New protocols can
reuse host semantics while preserving their own limitations. Service supervision,
identity binding, cursor/outbox recovery, credential scoping and schema migration
are explicit costs, not hidden adapter details. WeChat account eligibility and
send policy are external dependencies; unsupported success branches remain open
instead of being redefined as passing error handling. The office integration is
a separately verified compatibility boundary, not a prerequisite for developing
the private computer's personal capabilities.
