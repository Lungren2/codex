use super::*;
use crate::ModelsManagerConfig;
use codex_prompts::render_model_instructions;
use codex_protocol::config_types::Personality;
use codex_protocol::openai_models::ApprovalMessages;
use codex_protocol::openai_models::AppsMessages;
use codex_protocol::openai_models::AutoReviewMessages;
use codex_protocol::openai_models::CollaborationModeMessages;
use codex_protocol::openai_models::ConfirmationPolicies;
use codex_protocol::openai_models::GranularApprovalMessages;
use codex_protocol::openai_models::GuardianV2ModelConfig;
use codex_protocol::openai_models::ModelTokenBudgetConfig;
use codex_protocol::openai_models::MultiAgentMessages;
use codex_protocol::openai_models::MultiAgentModeMessages;
use codex_protocol::openai_models::MultiAgentRoleMessages;
use codex_protocol::openai_models::MultiAgentToolMessages;
use codex_protocol::openai_models::PermissionMessages;
use codex_protocol::openai_models::ToolMessage;
use codex_protocol::openai_models::ToolMessages;
use pretty_assertions::assert_eq;

fn config_with_personality(personality: Option<Personality>) -> ModelsManagerConfig {
    ModelsManagerConfig {
        personality,
        ..Default::default()
    }
}

#[test]
fn minimal_is_the_default_only_for_managed_astra() {
    let mut model = model_info_from_slug("gpt-6.3-astra");
    model
        .model_messages
        .as_mut()
        .unwrap()
        .persistent_instructions = Some("catalog persistence".into());
    let config = ModelsManagerConfig::default();
    let baseline = resolve_overrides(model.clone(), &config, Some("0"));
    let minimal = resolve_overrides(model.clone(), &config, None);
    assert!(minimal_astra(&minimal));
    let rendered = render_model_instructions(&minimal);
    assert!(rendered.contains(include_str!("../professional-judgement.md").trim()));
    assert!(rendered.contains("Require explicit authorization before messaging others"));
    assert!(
        !render_model_instructions(&baseline)
            .contains(include_str!("../professional-judgement.md").trim())
    );
    assert_eq!(
        resolve_overrides(model.clone(), &config, Some("1")),
        minimal
    );
    let mut expected = baseline.clone();
    let messages = expected.model_messages.as_mut().unwrap();
    messages.managed_minimal_astra = true;
    messages.instructions_template = Some(MINIMAL_ASTRA.into());
    messages.persistent_instructions = Some(MINIMAL_PERSISTENT.into());
    assert_eq!(minimal, expected);
    let mut revised = minimal.clone();
    revised
        .model_messages
        .as_mut()
        .unwrap()
        .instructions_template = Some("revised prose".into());
    assert!(minimal_astra(&revised));
    assert!(!minimal_astra(&resolve_overrides(
        revised,
        &config,
        Some("0")
    )));
    assert!(!minimal_astra(&baseline));
    for config in [
        ModelsManagerConfig {
            base_instructions: Some("custom".into()),
            ..Default::default()
        },
        ModelsManagerConfig {
            model_catalog: Some(codex_protocol::openai_models::ModelsResponse {
                models: vec![model.clone()],
            }),
            ..Default::default()
        },
    ] {
        assert_eq!(
            resolve_overrides(model.clone(), &config, Some("1")),
            resolve_overrides(model.clone(), &config, None)
        );
    }
    model.slug = "gpt-6.3-astra-preview".to_string();
    assert_eq!(
        resolve_overrides(model.clone(), &config, Some("1")),
        resolve_overrides(model, &config, None)
    );
}

#[test]
fn harness_baseline_changes_only_managed_templates() {
    for (slug, harness) in [
        ("gpt-6.2-sol", Some(HARNESS_6_2_INSTRUCTIONS)),
        ("gpt-6.2-astra", Some(HARNESS_6_2_INSTRUCTIONS)),
        ("gpt-6.3-astra", Some(HARNESS_6_3_INSTRUCTIONS)),
        ("gpt-6.3-astra-preview", None),
        ("another-model", None),
    ] {
        let mut model = model_info_from_slug(slug);
        let messages = model.model_messages.as_mut().unwrap();
        messages.instructions_template = Some("catalog base".into());
        messages.persistent_instructions = Some("persistent guidance".into());
        let mut expected = model.clone();
        if let Some(harness) = harness {
            expected
                .model_messages
                .as_mut()
                .unwrap()
                .instructions_template = Some(harness.into());
        }
        assert_eq!(
            resolve_overrides(model.clone(), &ModelsManagerConfig::default(), Some("0")),
            expected
        );
        let config = ModelsManagerConfig {
            model_catalog: Some(codex_protocol::openai_models::ModelsResponse {
                models: vec![model.clone()],
            }),
            ..Default::default()
        };
        assert_eq!(with_config_overrides(model.clone(), &config), model);
        let explicit = ModelsManagerConfig {
            base_instructions: Some("explicit base".into()),
            ..Default::default()
        };
        expected
            .model_messages
            .as_mut()
            .unwrap()
            .instructions_template = Some("explicit base".into());
        assert_eq!(with_config_overrides(model, &explicit), expected);
    }
}

#[test]
fn base_instruction_override_is_literal_and_preserves_catalog_messages() {
    let override_instructions = "override {{ personality }}\n# Personality\nKeep me";
    let persistent_instructions = "Follow up on the active task.";
    let async_message_description = "Catalog async message description.";
    let mut model = model_info_from_slug("unknown-model");
    let approvals = ApprovalMessages {
        on_request: Some("user approvals".into()),
        on_request_auto_review: Some("auto approvals".into()),
        never: Some("never approvals".into()),
        unless_trusted: Some("unless-trusted approvals".into()),
        granular: Some(GranularApprovalMessages {
            intro: Some("Catalog: {{ policy }}".into()),
            prompted_categories: Some("Allowed: {{ categories }}".into()),
            rejected_categories: Some("Denied: {{ categories }}".into()),
        }),
        ..Default::default()
    };
    let collaboration_modes = CollaborationModeMessages {
        initial: Some("initial instructions".into()),
        default: Some("default instructions".into()),
        plan: Some("plan instructions".into()),
    };
    let auto_review = AutoReviewMessages {
        deny_threshold_basis_points: None,
        policy: Some("review policy".into()),
        policy_template: Some("review policy template".into()),
        node_repl_policy: None,
        rejection_instructions: Some("rejection instructions".into()),
        timeout_instructions: Some("".into()),
    };
    let permissions = PermissionMessages {
        danger_full_access: Some("danger".into()),
        workspace_write: Some("".into()),
        read_only: None,
        approved_prefixes: None,
        ..PermissionMessages::default()
    };
    let multi_agent = MultiAgentMessages {
        role: Some(MultiAgentRoleMessages {
            root: Some("root base".into()),
            subagent: Some("subagent base".into()),
        }),
        mode: Some(MultiAgentModeMessages {
            explicit: Some("explicit mode".into()),
            proactive: Some("proactive mode".into()),
            hint_text: Some("mode hint".into()),
        }),
    };
    let token_budget = ModelTokenBudgetConfig {
        enabled: false,
        use_history_notes_extension: false,
        history_notes_tools_in_code_mode: false,
        history_notes_api_version: None,
        reminder_threshold_tokens: 128,
        reminder_message_template: "budget reminder".into(),
        guidance_message: "budget guidance".into(),
        auto_compact_fallback_prompt: "compact prompt".into(),
        auto_compact_fallback_buffer_tokens: 64,
    };
    let guardian_v2 = GuardianV2ModelConfig {
        classifier_instructions: Some("Guardian experiment".into()),
        ..Default::default()
    };
    let confirmation_policies = ConfirmationPolicies {
        browser_use: Some("# Browser policy\n\n{{literal_markdown}}\n".into()),
        computer_use: Some("  # Native policy\r\n\n${native_markdown}\n".into()),
    };
    let mut messages = ModelMessages {
        managed_minimal_astra: false,
        apps: Some(AppsMessages {
            usage_instructions: Some("Catalog Apps instructions.".into()),
        }),
        plugins: None,
        async_compaction: None,
        content_filter_guidance: None,
        persistent_instructions: Some(persistent_instructions.into()),
        persistent_turn_budget: None,
        persistent_cost_budget: None,
        tools: Some(ToolMessages {
            send_user_message_async: Some(ToolMessage {
                description: Some(async_message_description.into()),
                ..Default::default()
            }),
            multi_agent: Some(MultiAgentToolMessages {
                spawn_agent: Some(ToolMessage {
                    description: Some("Catalog spawn description.".into()),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        }),
        instructions_template: Some("template".into()),
        approvals: Some(approvals),
        collaboration_modes: Some(collaboration_modes),
        auto_review: Some(auto_review),
        permissions: Some(permissions),
        multi_agent: Some(multi_agent),
        token_budget: Some(token_budget),
        confirmation_policies: Some(confirmation_policies),
        guardian_v2: Some(guardian_v2),
        intelligent_ui_instructions: None,
    };
    model.model_messages = Some(messages.clone());
    let config = ModelsManagerConfig {
        base_instructions: Some(override_instructions.to_string()),
        personality: Some(Personality::None),
        ..Default::default()
    };

    let updated = with_config_overrides(model, &config);

    messages.instructions_template = Some(override_instructions.into());
    assert_eq!(updated.model_messages, Some(messages));
    assert_eq!(render_model_instructions(&updated), override_instructions);
}

#[test]
fn catalog_writing_sections_are_removed_at_any_heading_level() {
    let config = config_with_personality(Some(Personality::None));
    for (instructions, expected) in [
        (
            "Intro\n\n# Personality\n\nRemove me\n\n## Writing Style\n\nRemove me too\n\n# Safety\n\nKeep me",
            "Intro\n\n# Safety\n\nKeep me",
        ),
        (
            "# Writing style\nStyle.\n```md\n# Example\n```\n## Final answer\n- Tone of your final answer must match your personality.\nDisclose failures.\n### Formatting rules\nLink format.",
            "## Final answer\nDisclose failures.\n### Formatting rules\nLink format.",
        ),
        ("Intro\n\n# Personality\n\nRemove me", "Intro\n\n"),
        ("Intro\n\n## Personality\n\nRemove me", "Intro\n\n"),
        (
            "Intro\n\n# Personality \nRemove me\n## Intermediate commentary\nKeep me",
            "Intro\n\n## Intermediate commentary\nKeep me",
        ),
        (
            "Intro\r\n\r\n# Personality\r\n\r\nRemove me\r\n\r\n## Writing Style\r\n\r\nRemove me too\r\n\r\n# General\r\n\r\nKeep me",
            "Intro\r\n\r\n# General\r\n\r\nKeep me",
        ),
    ] {
        let mut messages = ModelMessages {
            instructions_template: Some(instructions.into()),
            persistent_instructions: Some("".into()),
            tools: Some(ToolMessages {
                send_user_message_async: Some(ToolMessage {
                    description: Some("".into()),
                    ..Default::default()
                }),
                multi_agent: Some(MultiAgentToolMessages {
                    spawn_agent: Some(ToolMessage {
                        description: Some("".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            approvals: Some(ApprovalMessages {
                on_request: Some("user approvals".into()),
                on_request_auto_review: None,
                never: None,
                unless_trusted: None,
                granular: None,
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut model = model_info_from_slug("unknown-model");
        model.model_messages = Some(messages.clone());

        let updated = with_config_overrides(model, &config);

        messages.instructions_template = Some(expected.into());
        assert_eq!(updated.model_messages, Some(messages));
    }
}

#[test]
fn catalog_writing_filter_applies_to_default_and_legacy_personalities() {
    let instructions = "Intro\n# Personality\nKeep me\n# General\nKeep me too";
    let configs = [
        config_with_personality(/*personality*/ None),
        config_with_personality(Some(Personality::Friendly)),
        config_with_personality(Some(Personality::Pragmatic)),
    ];

    for config in configs {
        let mut model = model_info_from_slug("unknown-model");
        model
            .model_messages
            .as_mut()
            .expect("fallback model messages")
            .instructions_template = Some(instructions.into());

        assert_eq!(
            render_model_instructions(&with_config_overrides(model, &config)),
            "Intro\n# General\nKeep me too"
        );
    }
}

#[test]
fn explicit_empty_base_instructions_stay_empty_with_personality_none() {
    let mut model = model_info_from_slug("unknown-model");
    model
        .model_messages
        .as_mut()
        .expect("fallback model messages")
        .instructions_template = Some("Intro\n# Personality\nRemove me".into());
    let config = ModelsManagerConfig {
        base_instructions: Some(String::new()),
        personality: Some(Personality::None),
        ..Default::default()
    };

    let updated = with_config_overrides(model, &config);

    assert_eq!(
        updated
            .model_messages
            .as_ref()
            .and_then(|messages| messages.instructions_template.as_deref()),
        Some("")
    );
    assert_eq!(render_model_instructions(&updated), "");
}

#[test]
fn unknown_model_uses_builtin_instruction_template() {
    let model = model_info_from_slug("unknown-model");

    assert_eq!(render_model_instructions(&model), BASE_INSTRUCTIONS);
}

#[test]
fn model_context_window_override_clamps_to_max_context_window() {
    let mut model = model_info_from_slug("unknown-model");
    model.context_window = Some(273_000);
    model.max_context_window = Some(400_000);
    let config = ModelsManagerConfig {
        model_context_window: Some(500_000),
        ..Default::default()
    };

    let updated = with_config_overrides(model.clone(), &config);
    let mut expected = model;
    expected.context_window = Some(400_000);

    assert_eq!(updated, expected);
}

#[test]
fn model_context_window_uses_model_value_without_override() {
    let mut model = model_info_from_slug("unknown-model");
    model.context_window = Some(273_000);
    model.max_context_window = Some(400_000);
    let config = ModelsManagerConfig::default();

    let updated = with_config_overrides(model.clone(), &config);

    assert_eq!(updated, model);
}
