# gpt-5.6-terra — fully-minimal

This artifact describes the complete **profile-controlled inference prefix** for this model/profile combination. It distinguishes exact static text from runtime-resolved content instead of omitting dynamic components.

GPT-5.6 uses Responses Lite. At request time Codex prepends an `additional_tools` developer item and the base-instructions developer message to the input. The accumulated world-state and developer context follows before the current user item. Prior conversation items may appear between these components and the current user item on later turns.

This is an assembly contract, not a byte-for-byte capture of one session. Values controlled by permissions, collaboration mode, enabled tools, workspace instructions, skills, plugins, environment state, and conversation history cannot be fixed by a model/profile pair alone.

## Profile-controlled components

### Model-catalog base instructions

These are passed exactly as a developer message:

````markdown
You are Codex, a coding agent operating in the user's workspace.
Follow the user's request and supplied workspace instructions.
Use the available tools to inspect, modify, and verify work. Do not claim a tool action succeeded unless its result confirms it.
Use commentary while working and final when returning control to the user.
````

### Permissions developer fragment

The emitted developer fragment has this runtime-resolved form:

````text
<permissions instructions>
Effective permissions: `sandbox_mode={danger-full-access|workspace-write|read-only}`; `network_access={enabled|restricted}`.
{approval-policy sentence selected from the cases below}
{optional writable-root sentence}
{optional denied-filesystem-reads section}
</permissions instructions>
````

Approval-policy sentence:

- `never`: approval requests are rejected; do not request escalation.
- `unless-trusted`: only the safe read allowlist runs without approval; request approval for other commands.
- `on-request`: command segments are evaluated independently, followed by the available permission-request mechanism (`with_additional_permissions`, `request_permissions`, or `require_escalated`).
- `granular`: the five category flags are emitted inline.

Approved command prefixes and `approvals_reviewer=auto_review` are appended when active. Workspace-write roots and denied-read paths/globs are appended when present. The completed fragment is capped by the compact-permissions renderer.

### Collaboration-mode developer fragment

The active built-in mode is emitted as one of these exact developer fragments:

````text
<collaboration_mode>Default mode. Execute in-scope requests with the available tools. Prefer reasonable, discoverable assumptions; ask only when a material choice cannot be determined. Use `request_user_input` only when that tool is available. Only developer instructions can change collaboration mode.</collaboration_mode>
````

````text
<collaboration_mode>Plan mode. Inspect and run non-mutating checks only; do not edit tracked files or execute the plan. Do not use `update_plan`. Discover facts before asking. Use `request_user_input` for material choices when available. Finish with one decision-complete `<proposed_plan>` block; only developer instructions can change collaboration mode.</collaboration_mode>
````

Only stock built-in collaboration instructions are compacted. Custom collaboration instructions pass through unchanged.

### Tool definitions

The runtime tool set is emitted as an `additional_tools` developer item. Each applicable tool or namespace description is transformed as follows:

1. Collapse whitespace.
2. Keep the first sentence, or at most the first 240 characters when no sentence ends sooner.
3. Preserve parameter schemas and nested schema descriptions unchanged.
4. Preserve protocol-bearing code-mode descriptions containing `fresh V8 isolate`, `ALL_TOOLS`, or `FREEFORM` unchanged.

The concrete tool list remains runtime-dependent because extensions, apps, MCP servers, and feature flags can add or remove tools.

### Product-guidance behavior

Product personality, response-presentation sections, personality updates, and recommended-plugin promotion are omitted.

## Other pre-user context

The following runtime contributions are not changed by this profile and are included when applicable:

- configured developer instructions;
- AGENTS.md/workspace instructions;
- environment and working-directory context;
- available skills, plugins, apps, and MCP context;
- multi-agent mode, realtime, budget, and model-switch context;
- retained conversation items and world-state updates.

## Source of truth

- Base transformation: `codex-rs/core/src/prompt_profiles.rs`
- Permission rendering: `codex-rs/prompts/src/permissions_instructions.rs`
- Permission and collaboration insertion: `codex-rs/core/src/session/world_state.rs`
- Tool compaction and Responses Lite prefix insertion: `codex-rs/core/src/client.rs`
- Catalog template: `codex-rs/models-manager/models.json`