# Plugins call registered capabilities through declared dependencies

Status: accepted (2026-11-03)

## Context

Plugins are first-class capability producers: every capability declared in
`plugin.json` is registered with the Agent Gateway. Domain extensions also need
to consume other registered capabilities. `media-workbench` already composes
`audio-production` and `audio-intelligence`, and its UI declares external
capability patterns. That composition is intentional.

The missing symmetric mechanism is for a plugin backend process to call the
same registry safely. Letting plugins call each other as raw processes would
bypass Agent identity, approval, audit, capability aliases and fallback policy.
Letting every plugin receive the full Gateway endpoint would make the manifest
declaration meaningless and could expose management capabilities.

Credentials are a separate concern. The credential broker gives a plugin its
own declared secret for the current invocation. It must not expose the Agent's
AI provider keys. A plugin that needs `media.audio.speech` asks the Gateway for
that capability; the provider plane resolves the Fish or another model key.

## Decision

Plugins may declare capability dependencies:

```json
{
  "capability_dependencies": [
    "media.audio.speech",
    "media.audio.transcribe",
    "audio.*"
  ]
}
```

Broker dependencies and plugin-view `external_capabilities` have separate
authorization rules. Views retain their UI-facing `media.*`, `audio.*`, `visual.*`,
`asset.*` and `render.*` allowlist. Broker dependencies retain those domains
and additionally allow the exact read-only Agent session capabilities
`workspace.session.sources`, `.list`, `.messages` and `.activity`; the broader
`workspace.*` namespace is not granted. An exact dependency is a request to
resolve a capability. A registered host capability still needs the host
policy to permit it. The broker rejects the generic `plugin.invoke` wrapper.

A process plugin may set `broker_export: true` on an individual local
capability. The broker resolves the current enabled provider through the
Gateway and requires the caller to declare its exact ID. Read-only exports
can be called directly from the parent. Local writes require a parent with a
local write/action risk declaration. Privileged and unknown risk levels
cannot be exported.

An exported `network_write` is broker-only. The caller and provider must
declare `network.external.write`. The caller's network-write parent declares
`broker_write_scope: {"capability": "provider.entry.publish", "input_field": "publish"}`.
The parent supplies the complete child input as the named object. Agent presents
the provider, version, child capability and exact input in a fresh manual
approval. Approval admits one matching child call during that parent
invocation. A nested call cannot expand or retransmit the authorization.
Plugin-supplied confirmation fields carry no Agent authority.

As of Agent 0.3.94, a plugin may declare up to 64 distinct capability
dependencies. The bound accommodates existing media integrations plus exact
`asset.pack.*` operation IDs. Asset pack operations require exact declarations;
neither `asset.*` nor `asset.pack.*` grants access to their management API.

For each plugin invocation with declared dependencies, the Agent starts a
loopback-only capability broker bound to:

- plugin ID;
- the parent plugin capability;
- the invocation deadline;
- the declared dependency patterns;
- a per-invocation token;
- a bounded request budget and recursion chain.

The plugin receives only:

```text
HIMIND_CAPABILITY_BROKER_URL
HIMIND_CAPABILITY_BROKER_TOKEN
```

It posts `{capability, input}` to the broker. The broker validates the token,
deadline, declaration and recursion policy, then calls the normal Agent
Gateway with `InvocationSource::Plugin`. The plugin never learns the Agent
HTTP endpoint, provider credential or other plugins' process endpoints.

Nested calls use the Gateway's current registration, provider availability,
input schemas, policy and audit. Broker calls use the registered ID directly.
The broker rejects cycles and excessive depth.

Capability dependencies do not replace plugin dependencies. `plugin_dependencies`
controls installation/version order. `capability_dependencies` controls runtime
invocation authorization. A plugin may select a compatible installed provider
without embedding its implementation.

## Consequences

- `media-workbench` can continue composing `audio.speech` and other registered
  domain capabilities.
- `audio-production` can call `media.audio.speech` and `media.audio.transcribe`
  without receiving Fish keys or implementing vendor HTTP.
- Cloud TTS providers remain exchangeable; Fish is an Agent adapter.
- Plugin backend code becomes testable against a fake Agent capability.
- The broker is generic and applies to current and future plugin families.
- A plugin's manifest becomes an explicit part of the trust and review surface.

## Rejected alternatives

- **Let plugins call each other directly.** Rejected: bypasses identity,
  approvals, audit, aliases and provider routing.
- **Inject the full Gateway URL and credentials.** Rejected: a manifest
  declaration would become decorative and management capabilities would leak.
- **Give the plugin the AI provider key.** Rejected: credentials remain owned by
  the Agent provider plane; plugin credentials are consumer-private.
- **Put audio production into an Agent super-plugin.** Rejected: project,
  character, beat, mixing and QA policy are domain workflow state.
- **Only expose reverse calls in plugin UI.** Rejected: headless workflows and
  backend batch generation need the same governed contract.
