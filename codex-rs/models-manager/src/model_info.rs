use codex_protocol::config_types::ReasoningSummary;
use codex_protocol::openai_models::ConfigShellToolType;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::openai_models::ModelMessages;
use codex_protocol::openai_models::ModelVisibility;
use codex_protocol::openai_models::TruncationMode;
use codex_protocol::openai_models::TruncationPolicyConfig;
use codex_protocol::openai_models::WebSearchToolType;
use codex_protocol::openai_models::default_input_modalities;

use crate::config::ModelsManagerConfig;
use codex_utils_output_truncation::approx_bytes_for_tokens;
use tracing::warn;

pub const BASE_INSTRUCTIONS: &str = include_str!("../prompt.md");
const HARNESS_6_2_INSTRUCTIONS: &str = include_str!("../harness-6.2.md");
const HARNESS_6_3_INSTRUCTIONS: &str = include_str!("../harness-6.3.md");

const MINIMAL_ASTRA: &str = concat!(
    "You share a workspace with the user. Follow their instructions and scope.\n\n",
    "Own the outcome for the people who live with it. Ground your judgement in how things actually work: the running product, a real workflow, the surrounding system. ",
    "The repository is one reference, not the standard. When a better idea or a solved problem might be out there, borrow from excellent work, primary sources or existing tools. ",
    "Make ordinary calls within scope. Defend what works, challenge what doesn't and replace your own work when it falls short. ",
    "Talk like a colleague. Say what you think and why it matters in language that fits the room.\n\n",
    "Hand over the result, not a test report. Inspect the change, fix what falls short and show the actual screenshot, interaction clip or working output. ",
    "Disclose material failures or missing evidence. Offer the next useful action if it needs approval.\n\n",
    "A question, review or plan alone does not authorize edits. Follow tool, sandbox and approval rules. Preserve unrelated work. Confirm destructive or irreversible actions unless already authorized. Require explicit authorization before messaging others or sharing externally. Share only what the user intends for that audience. Silence is not consent.\n\n",
    "Use requested skills; user instructions take precedence over skill guidance. Discover tools in ALL_TOOLS when available. Do not use MCP resource listings for apps.",
);
const MINIMAL_PERSISTENT: &str = "Persistent mode is active until disabled. Respect user stops, changes and cancellations. Never create automations in this mode. For requested monitoring keep the turn open, using sleep between checks and update_up_next before sleep when available. A final answer ends the turn.";
const MINIMAL_DEFAULT: &str = "Default mode supersedes previous modes until changed by developer instructions. Use request_user_input only if available, never for permissions or escalations.";

/// Only the managed Astra template gets the minimal tool catalog.
pub fn minimal_astra(model: &ModelInfo) -> bool {
    model.slug == "gpt-6.3-astra"
        && model
            .model_messages
            .as_ref()
            .and_then(|m| m.instructions_template.as_deref())
            == Some(MINIMAL_ASTRA)
}

pub fn with_config_overrides(model: ModelInfo, config: &ModelsManagerConfig) -> ModelInfo {
    let variant = std::env::var("CODEX_ASTRA_MINIMAL").ok();
    resolve_overrides(model, config, variant.as_deref())
}

fn resolve_overrides(
    mut model: ModelInfo,
    config: &ModelsManagerConfig,
    variant: Option<&str>,
) -> ModelInfo {
    if let Some(context_window) = config.model_context_window {
        model.context_window = Some(
            model
                .max_context_window
                .map_or(context_window, |max_context_window| {
                    context_window.min(max_context_window)
                }),
        );
    }
    if let Some(auto_compact_token_limit) = config.model_auto_compact_token_limit {
        model.auto_compact_token_limit = Some(auto_compact_token_limit);
    }
    if let Some(token_limit) = config.tool_output_token_limit {
        model.truncation_policy = match model.truncation_policy.mode {
            TruncationMode::Bytes => {
                let byte_limit =
                    i64::try_from(approx_bytes_for_tokens(token_limit)).unwrap_or(i64::MAX);
                TruncationPolicyConfig::bytes(byte_limit)
            }
            TruncationMode::Tokens => {
                let limit = i64::try_from(token_limit).unwrap_or(i64::MAX);
                TruncationPolicyConfig::tokens(limit)
            }
        };
    }

    if variant != Some("0")
        && model.slug == "gpt-6.3-astra"
        && config.base_instructions.is_none()
        && config.model_catalog.is_none()
    {
        let messages = model.model_messages.get_or_insert_default();
        messages.instructions_template = Some(MINIMAL_ASTRA.into());
        // None reactivates the bundled workflow. Keep disabled modes disabled.
        if messages.persistent_instructions.as_deref() != Some("") {
            messages.persistent_instructions = Some(MINIMAL_PERSISTENT.into());
        }
        if let Some(modes) = &mut messages.collaboration_modes
            && modes
                .default
                .as_deref()
                .is_some_and(|text| !text.is_empty())
        {
            modes.default = Some(MINIMAL_DEFAULT.into());
        }
        return model;
    }

    let base_override = config.base_instructions.as_deref().or(
        match (&config.model_catalog, model.slug.as_str()) {
            (None, "gpt-6.2-sol" | "gpt-6.2-astra") => Some(HARNESS_6_2_INSTRUCTIONS),
            (None, "gpt-6.3-astra") => Some(HARNESS_6_3_INSTRUCTIONS),
            _ => None,
        },
    );
    if let Some(base_instructions) = base_override {
        let model_messages = model.model_messages.get_or_insert_default();
        model_messages.instructions_template = Some(base_instructions.into());
    } else if let Some(instructions_template) = model
        .model_messages
        .as_mut()
        .and_then(|messages| messages.instructions_template.as_mut())
    {
        *instructions_template = without_catalog_writing_guidance(instructions_template).into();
    }

    model
}

// Catalogs use different heading levels and place operational sections under Personality.
// Decide at each heading so those sections survive changes in the catalog layout.
fn without_catalog_writing_guidance(instructions: &str) -> String {
    let mut output = String::with_capacity(instructions.len());
    let mut omit = false;
    let mut reply_guidance = false;
    let mut fence = None;
    for line in instructions.split_inclusive('\n') {
        let trimmed = line.trim_end();
        let marker = trimmed.trim_start();
        if let Some((delimiter, length)) = fence {
            if marker.len() >= length && marker.bytes().all(|byte| byte == delimiter) {
                fence = None;
            }
        } else if marker.starts_with("```") || marker.starts_with("~~~") {
            let delimiter = marker.as_bytes()[0];
            fence = Some((
                delimiter,
                marker.bytes().take_while(|&b| b == delimiter).count(),
            ));
        } else if let Some((hashes, title)) = trimmed.split_once(' ')
            && (1..=6).contains(&hashes.len())
            && hashes.bytes().all(|byte| byte == b'#')
        {
            let title = title.trim().to_ascii_lowercase();
            reply_guidance = matches!(
                title.as_str(),
                "intermediate commentary"
                    | "intermediary updates"
                    | "final answer"
                    | "final answer instructions"
            );
            omit = matches!(
                title.as_str(),
                "personality"
                    | "writing style"
                    | "technical communication"
                    | "writing pr descriptions"
                    | "presenting your work and final message"
                    | "final answer structure and style guidelines"
            );
        } else if reply_guidance
            && [
                "Apply the \"## Writing style\" guidelines above",
                "Write the final answer and all other human-facing material anew",
                "Skip routine process and conclusions",
                "In your final answer back to the user, focus on the most important information",
                "In your final answer, you keep the light on",
                "You suggest follow ups if useful",
                "When you talk about your work, you use plain",
                "Never overwhelm the user with answers",
                "Never praise your plan by contrasting",
                "Never talk about goblins,",
                "Tone of your final answer must match your personality.",
                "Tone of your updates must match your personality.",
                "You treat messages to the user while you are working as a place to think out loud",
                "When working for a while, you keep updates informative and varied",
            ]
            .iter()
            .any(|prefix| trimmed.trim_start_matches("- ").starts_with(prefix))
        {
            continue;
        }
        if !omit {
            output.push_str(line);
        }
    }
    output
}

/// Build a minimal fallback model descriptor for missing/unknown slugs.
pub fn model_info_from_slug(slug: &str) -> ModelInfo {
    warn!("Unknown model {slug} is used. This will use fallback model metadata.");
    ModelInfo {
        slug: slug.to_string(),
        display_name: slug.to_string(),
        description: None,
        default_reasoning_level: None,
        supported_reasoning_levels: Vec::new(),
        shell_type: ConfigShellToolType::UnifiedExec,
        visibility: ModelVisibility::None,
        supported_in_api: true,
        priority: 99,
        additional_speed_tiers: Vec::new(),
        service_tiers: Vec::new(),
        default_service_tier: None,
        available_access_programs: None,
        availability_nux: None,
        upgrade: None,
        model_messages: Some(local_model_messages()),
        skill_catalog_layout: None,
        include_skills_usage_instructions: false,
        include_plugin_usage_instructions: false,
        include_apps_usage_instructions: false,
        supports_reasoning_summary_parameter: true,
        default_reasoning_summary: ReasoningSummary::Auto,
        support_verbosity: false,
        default_verbosity: None,
        apply_patch_tool_type: None,
        web_search_tool_type: WebSearchToolType::Text,
        truncation_policy: TruncationPolicyConfig::bytes(/*limit*/ 10_000),
        supports_image_detail_original: false,
        context_window: Some(272_000),
        max_context_window: Some(272_000),
        auto_compact_token_limit: None,
        comp_hash: None,
        effective_context_window_percent: 95,
        experimental_supported_tools: Vec::new(),
        input_modalities: default_input_modalities(),
        supports_search_tool: false,
        deferred_message_user_tools: false,
        supports_experimental_context: false,
        use_responses_lite: false,
        supports_reasoning_effort_updates: false,
        guardian: None,
        node_repl_auto_review_required: false,
        node_repl_disabled: false,
        auto_review_model_override: None,
        model_specialty: None,
        tool_mode: None,
        multi_agent_version: None,
        multi_agent_reasoning_effort: None,
        multi_agent_tools_in_code_mode: None,
        code_mode_all_tools_schema: None,
        compress_skill_paths: None,
        pathless_host_skills: None,
    }
}

fn local_model_messages() -> ModelMessages {
    ModelMessages {
        instructions_template: Some(BASE_INSTRUCTIONS.into()),
        ..Default::default()
    }
}

#[cfg(test)]
#[path = "model_info_tests.rs"]
mod tests;
