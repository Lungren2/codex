//! Project evidence affects presentation only. Never put manifest text into instructions.
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashSet;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Project(pub(crate) BTreeSet<&'static str>);

/// A pathless host row admitted by the metadata allocator, before grouping.
pub(crate) struct AdmittedSkill {
    pub(crate) name: String,
    pub(crate) kind: SkillKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SkillKind {
    Plugin,
    Repo,
    Other,
}

fn simple(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
}

impl Project {
    pub(crate) fn from_manifest(text: &str) -> Self {
        let Ok(package) = serde_json::from_str::<serde_json::Value>(text) else {
            return Self::default();
        };
        let mut project = Self::default();
        for section in [
            "dependencies",
            "devDependencies",
            "optionalDependencies",
            "peerDependencies",
        ] {
            let Some(dependencies) = package[section].as_object() else {
                continue;
            };
            for name in dependencies.keys() {
                let family = match name.as_str() {
                    "expo" | "expo-router" => "expo",
                    "wrangler" | "cloudflare" => "cloudflare",
                    "convex" => "convex",
                    "tldraw" => "tldraw",
                    "posthog-js" | "posthog-node" | "posthog-react-native" => "posthog",
                    _ if name.starts_with("@expo/") => "expo",
                    _ if name.starts_with("@cloudflare/") => "cloudflare",
                    _ if name.starts_with("@clerk/") => "clerk",
                    _ if name.starts_with("@convex-dev/") => "convex",
                    _ if name.starts_with("@tldraw/") => "tldraw",
                    _ if name.starts_with("@posthog/") => "posthog",
                    _ => continue,
                };
                project.0.insert(family);
            }
        }
        project
    }

    // Some remote prefixes are opaque app IDs. Match the leading skill family too.
    fn matches(&self, prefix: &str, children: &[&str]) -> bool {
        self.0.contains(prefix)
            || (prefix == "expo2" && self.0.contains("expo"))
            || children
                .iter()
                .any(|child| self.0.contains(child.split('-').next().unwrap_or_default()))
    }

    /// Sample the admitted names before compacting them into plugin groups.
    /// These are topics, not read handles: opaque plugin IDs stay in the index.
    pub(crate) fn preview(&self, admitted: &[AdmittedSkill]) -> String {
        let mut choices = Vec::new();
        for skill in admitted {
            let name = skill.name.as_str();
            let (family, topic, rank) = if skill.kind == SkillKind::Plugin
                && let Some((prefix, child)) = skill.name.split_once(':')
                && simple(prefix)
                && simple(child)
            {
                let relevant = self.matches(prefix, &[child]);
                let opaque = prefix
                    .strip_prefix("app-")
                    .or_else(|| prefix.strip_prefix("dev-"))
                    .is_some_and(|id| id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit()));
                (
                    prefix,
                    if opaque { child } else { name },
                    if relevant { 0 } else { 3 },
                )
            } else if simple(name) {
                (
                    name,
                    name,
                    if skill.kind == SkillKind::Repo { 1 } else { 2 },
                )
            } else {
                continue;
            };
            if topic.len() <= 36 {
                choices.push((rank, family, topic));
            }
        }
        choices.sort_by_key(|&(rank, _, _)| rank);
        let mut families = HashSet::new();
        let mut topics = Vec::new();
        for (_, family, topic) in choices {
            if !topics.contains(&topic) && families.insert(family) {
                topics.push(topic);
                if topics.len() == 5 {
                    break;
                }
            }
        }
        if topics.is_empty() {
            return String::new();
        }
        format!("Skill topics include: {}. ", topics.join(", "))
    }

    /// Only rewrite exact, already budgeted handles. Qualified names, non-plugin skills,
    /// omission markers and aliases must not be interpreted as plugin syntax.
    pub(crate) fn compact(
        &self,
        lines: &mut Vec<String>,
        admitted: &[AdmittedSkill],
        cost: impl Fn(&str) -> usize,
    ) {
        let mut groups = BTreeMap::<&str, Vec<&str>>::new();
        let mut other = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            if let Some(skill) = admitted.get(index)
                && skill.kind == SkillKind::Plugin
                && let Some((prefix, child)) = skill.name.split_once(':')
                && simple(prefix)
                && simple(child)
            {
                groups.entry(prefix).or_default().push(child);
            } else {
                other.push(line.clone());
            }
        }
        if groups.is_empty() {
            return;
        }
        let mut ranked = groups.into_iter().collect::<Vec<_>>();
        ranked.sort_by_key(|(prefix, children)| !self.matches(prefix, children));
        let mut compact =
            vec!["Plugin groups: p: {a, b} means skills.read package p:a or p:b.".to_owned()];
        for (prefix, children) in &ranked {
            if let [child] = children.as_slice() {
                compact.push(format!("- {prefix}:{child}"));
            } else {
                compact.push(format!("- {prefix}: {{{}}}", children.join(", ")));
            }
        }
        let total = |rows: &[String]| rows.iter().map(|line| cost(line)).sum::<usize>();
        if total(&other) + total(&compact) < total(lines) {
            other.extend(compact);
        } else {
            for (prefix, children) in ranked {
                other.extend(children.iter().map(|child| format!("- {prefix}:{child}")));
            }
        }
        *lines = other;
    }
}

#[cfg(test)]
#[path = "plugin_index_tests.rs"]
mod tests;
