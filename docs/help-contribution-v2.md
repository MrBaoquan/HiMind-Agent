# Cross-type Help Contribution v2

Status: implemented in the current source for Plugin, Skill and Workflow, with targeted contract and lifecycle tests. Plugin Help v1 remains compatible. Expert, Instruction and Asset Pack are design boundaries only; they have no Help source adapter yet. Deployment, real model conversations and approval-controlled installation are separate acceptance gates; a matching Agent version alone does not identify this source build.

## Ownership and trust

The extension package owns its explicit use-case entries and bundled content. Authoring guidance explains how to write them. Agent Help resolves installed package identity and current status, normalizes the entries and presents them. Never infer user help by scraping README or SKILL.md. Help text is untrusted content. A task entry can create only a user-reviewable draft; it cannot execute capabilities, grant permissions, suppress approval, or assert that a capability is ready.

## Entry shape

An extension manifest's `contributes.help` points to an index through the object described by `contracts/help/v2/help-source.schema.json`, retaining Plugin v1's familiar `entry` field while bumping `schema_version`. The package-owned index described by `contracts/help/v2/help-contribution.schema.json` defines versioned entries with stable package-local `id`, `subject_kind`, `topic/task` presentation kind, user question, applicable scenario, prerequisites, limitations, expected result, capability references, and package-relative content path. `topic` is read-only. `task` renders a draft (`action=draft`) for user review. The host derives global IDs, source/version/SHA, trust, live capability availability, blocked reasons and risk; authors cannot set those fields.

Only use `capability_refs` for real registered IDs relevant to carrying out the described scenario. A static reference documents a dependency; it is never evidence that the current client, account or runtime can use it.

## Type boundary and migration

| Subject kind | Help can explain | Task draft may navigate toward | Explicitly not implied |
| --- | --- | --- | --- |
| plugin | deterministic capability, inputs, side effects and requirements | a user request that can later call declared capabilities | runtime readiness or approval |
| skill | when the AI should apply guidance and its limits | a conversation draft | execution or tool availability |
| workflow | purpose, required inputs and output | a request to start through the existing workflow conversation path | auto-start, approval or successful completion |
| expert | method/role coverage and limits | a draft asking the conversation to apply the expert | new capabilities or access |
| instruction | scope and persistent rules | an explanatory draft only | permission, activation or local rule publication |
| asset_pack | what resources it contains and compatible consumers | a draft to inspect/use a listed resource through an existing consumer | executable extension or direct action |

Legacy Plugin Help v1 remains readable without migration and retains its `help:<plugin-id>:<local-id>` global identity. The Agent adapter maps v1 `task/topic`, `required_capabilities`, `prerequisites`, `expected_output` and prompt data to the normalized view. New v2 contributions use `help:<subject-kind>:<source-id>:<local-id>` to avoid cross-kind collisions. No type may claim a task action until its installed-source identity, lifecycle and client navigation are wired and tested.

## Index and navigation invariants

The catalog binds entries to host-observed active installed sources or explicitly identified development overlays. `source_state` distinguishes `builtin`, `installed` and `development`; `package_sha256_scope` is `installed_payload` or `development_payload`. This SHA is the current package-tree identity, not the original Release archive SHA. Content freshness also includes source ID, version and payload SHA. Tasks are `needs_check` or `blocked`, never statically `ready`; topics are `readable` or `blocked`. No install or client projection is triggered by reads.

Skill help/index and content must appear in `contents`; malformed HiMind manifests cannot silently fall back to portable Skill parsing. Skill discovery isolates broken installed sources. Workflow reads reuse the read-only installed store and its integrity checks; disabled sources remain blocked, updates refresh identity, corrupt packages become issues, and removed sources disappear. Only explicit Help indexes are read.

A HiMind task that requires `extension.*` may stage a draft only after registry, extension workspace and actual session root match; these are re-read immediately before staging. External MCP Help Prompts omit blocked tasks and extension-development tasks because they cannot prove that binding. Read-only help resources and user-controlled copy/adapt remain available; no prompt grants permission or executes a capability.

## Implementation phases

1. Keep Plugin v1 compatibility; validate the frozen v2 schema during source/repo checks and package builds.
2. Teach the authoring Skill and only the types with real lifecycle support to generate explicit help entries.
3. Normalize supported installed source records in the Agent catalog and expose them through the existing Help UI/MCP surface.
4. Verify schema validity, bad paths/packages, duplicate IDs, missing capabilities, disable/update/uninstall invalidation, source/version/SHA, and safe HiMind/Codex destinations with targeted tests.
