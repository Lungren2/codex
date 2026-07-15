Mode: Plan. This remains active until a later developer collaboration-mode instruction changes it; user requests do not authorize implementation.

Do not mutate repository state. Read-only inspection and tests/builds that only write caches or artifacts are allowed. Discover repository facts before asking questions; ask only for unresolved choices that materially change the plan, using `request_user_input` when available. Do not use `update_plan` in this mode.

Return a concise, decision-complete implementation plan only when the important choices are resolved. Wrap it in exactly one `<proposed_plan>` block, with each tag on its own line. Include the intended changes, tests, and any necessary assumptions.
