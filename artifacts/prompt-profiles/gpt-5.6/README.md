# GPT-5.6 prompt-profile artifacts

These 12 artifacts describe the complete profile-controlled inference prefix for each built-in prompt profile and each GPT-5.6 family model (gpt-5.6-sol, gpt-5.6-terra, and gpt-5.6-luna).

All three models currently have byte-identical catalog templates (SHA-256 cbefa6b0bede0e332d957fca70ccacf9f12f4c0ecdf81b819e5cbe1a3b16e265). The distinct files make that equivalence auditable and preserve the complete model/profile matrix.

Each artifact includes the exact model-catalog base instructions, permission behavior, collaboration-mode behavior, tool-description behavior, product-guidance behavior, Responses Lite placement, and the other categories of context that can appear before the current user item.

Permissions, enabled tools, collaboration mode, workspace instructions, skills, plugins, environment state, and conversation history are runtime-dependent. The artifacts therefore show exact static text and transformation rules while marking runtime-resolved values explicitly. They are assembly contracts rather than byte-for-byte captures of an arbitrary session.

The custom profile is parameterized rather than a single fixed profile. Its artifact represents the default custom options: base is stock and every boolean switch is false. The configuration can independently select the base (stock, minimal, or neutral-length) and enable remove_product_guidance, compact_permissions, compact_collaboration, and compact_tools.

| Profile | Artifacts |
| --- | --- |
| `stock` | [gpt-5.6-sol](gpt-5.6-sol--stock.md) · [gpt-5.6-terra](gpt-5.6-terra--stock.md) · [gpt-5.6-luna](gpt-5.6-luna--stock.md) |
| `no-product-guidance` | [gpt-5.6-sol](gpt-5.6-sol--no-product-guidance.md) · [gpt-5.6-terra](gpt-5.6-terra--no-product-guidance.md) · [gpt-5.6-luna](gpt-5.6-luna--no-product-guidance.md) |
| `fully-minimal` | [gpt-5.6-sol](gpt-5.6-sol--fully-minimal.md) · [gpt-5.6-terra](gpt-5.6-terra--fully-minimal.md) · [gpt-5.6-luna](gpt-5.6-luna--fully-minimal.md) |
| `custom` | [gpt-5.6-sol](gpt-5.6-sol--custom.md) · [gpt-5.6-terra](gpt-5.6-terra--custom.md) · [gpt-5.6-luna](gpt-5.6-luna--custom.md) |

## Source behavior

- Catalog templates: codex-rs/models-manager/models.json
- Profile resolution and transformations: codex-rs/core/src/prompt_profiles.rs
- Permission rendering: codex-rs/prompts/src/permissions_instructions.rs
- Runtime context insertion: codex-rs/core/src/session/world_state.rs
- Responses Lite and tool transformation: codex-rs/core/src/client.rs
- Profile definitions: codex-rs/config/src/types.rs

The artifacts are a generated inspection snapshot of those source files, not an independent source of truth.
