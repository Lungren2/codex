use super::*;
use pretty_assertions::assert_eq;

fn skill(name: &str, kind: SkillKind) -> AdmittedSkill {
    AdmittedSkill {
        name: name.to_owned(),
        kind,
    }
}

#[test]
fn groups_only_admitted_handles_and_ranks_opaque_prefixes() {
    let project = Project::from_manifest(
        r#"{"devDependencies":{"@clerk/nextjs":"1"},"scripts":{"expo":"run"}}"#,
    );
    let provider = "app-0123456789abcdef0123456789abcdef";
    let mut admitted = vec![
        skill("imagegen", SkillKind::Other),
        skill("local:demo", SkillKind::Other),
        skill("expo2:deploy", SkillKind::Plugin),
    ];
    for child in ["clerk", "setup", "cli", "auth", "clerk@abc"] {
        admitted.push(skill(&format!("{provider}:{child}"), SkillKind::Plugin));
    }
    let mut lines: Vec<_> = admitted
        .iter()
        .map(|skill| format!("- {}", skill.name))
        .collect();
    let before = lines.join("\n").len();
    project.compact(&mut lines, &admitted, str::len);
    assert!(lines.join("\n").len() < before);
    assert_eq!(
        lines[0..3],
        [
            "- imagegen",
            "- local:demo",
            &format!("- {provider}:clerk@abc")
        ]
    );
    assert_eq!(
        lines[4..],
        [
            format!("- {provider}: {{clerk, setup, cli, auth}}"),
            "- expo2:deploy".to_owned()
        ]
    );
}

#[test]
fn small_catalog_keeps_full_handles_without_spending_more_budget() {
    let names = ["convex:add", "expo2:deploy"].map(|name| skill(name, SkillKind::Plugin));
    let mut lines = vec!["- convex:add".to_owned(), "- expo2:deploy".to_owned()];
    let project =
        Project::from_manifest(r#"{"dependencies":{"expo":"*"},"scripts":{"convex":"add"}}"#);
    project.compact(&mut lines, &names, str::len);
    assert_eq!(lines, ["- expo2:deploy", "- convex:add"]);
    assert_eq!(Project::from_manifest("oops"), Project::default());
}

#[test]
fn preview_prioritizes_project_and_repo_without_reprinting_the_index() {
    let project = Project::from_manifest(r#"{"dependencies":{"expo":"1","@clerk/nextjs":"2"}}"#);
    let clerk = "app-0123456789abcdef0123456789abcdef:clerk-auth";
    let admitted = [
        skill("convex:db", SkillKind::Plugin),
        skill("imagegen", SkillKind::Other),
        skill("documents", SkillKind::Other),
        skill("spreadsheets", SkillKind::Other),
        skill("expo2:build", SkillKind::Plugin),
        skill("expo2:deploy", SkillKind::Plugin),
        skill(clerk, SkillKind::Plugin),
        skill("test-mobile", SkillKind::Repo),
        skill("duplicate@abc", SkillKind::Other),
        skill("not a handle", SkillKind::Other),
    ];
    assert_eq!(
        project.preview(&admitted),
        "Skill topics include: expo2:build, clerk-auth, test-mobile, imagegen, documents. "
    );
}
