use super::*;
use pretty_assertions::assert_eq;

#[test]
fn groups_only_admitted_handles_and_ranks_opaque_prefixes() {
    let project = Project::from_manifest(
        r#"{"devDependencies":{"@clerk/nextjs":"1"},"scripts":{"expo":"run"}}"#,
    );
    let provider = "app-0123456789abcdef0123456789abcdef";
    let mut lines = vec![
        "- imagegen".to_owned(),
        "- local:demo".to_owned(),
        "- expo2:deploy".to_owned(),
    ];
    let mut names = HashSet::from(["expo2:deploy".to_owned(), format!("{provider}:hidden")]);
    for child in ["clerk", "setup", "cli", "auth", "clerk@abc"] {
        let name = format!("{provider}:{child}");
        lines.push(format!("- {name}"));
        names.insert(name);
    }
    let before = lines.join("\n").len();
    project.compact(
        &mut lines,
        &names.iter().map(String::as_str).collect(),
        str::len,
    );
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
    let names = HashSet::from(["convex:add", "expo2:deploy"]);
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
    let plugins = HashSet::from([
        clerk,
        "expo2:build",
        "expo2:deploy",
        "convex:db",
        "expo2:hidden",
    ]);
    let lines = [
        "convex:db",
        "imagegen",
        "documents: description stays in the index",
        "spreadsheets",
        "expo2:build",
        "expo2:deploy",
        clerk,
        "test-mobile",
        "duplicate@abc",
        "not a handle",
    ]
    .map(|name| format!("- {name}"));
    assert_eq!(
        project.preview(&lines, &plugins, &HashSet::from(["test-mobile"])),
        "Skill topics include: expo2:build, clerk-auth, test-mobile, imagegen, documents. "
    );
}
