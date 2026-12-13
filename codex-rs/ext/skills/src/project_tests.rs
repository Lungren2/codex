use super::*;
use crate::HostSkillsLoadInput;
use crate::HostSkillsService;
use codex_config::ConfigLayerStack;
use codex_exec_server::FileSystemEnvironmentAccessor;
use codex_exec_server::LOCAL_FS;
use pretty_assertions::assert_eq;
use std::fs;

#[tokio::test]
async fn nearest_package_refreshes_and_stays_inside_repository() -> std::io::Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = dunce::canonicalize(tmp.path())?;
    let app = root.join("app");
    fs::create_dir_all(app.join("src"))?;
    fs::create_dir(root.join(".git"))?;
    fs::write(
        root.join("package.json"),
        r#"{"dependencies":{"expo":"*"}}"#,
    )?;
    let cwd = AbsolutePathBuf::from_absolute_path(app.join("src"))?;
    let config = ConfigLayerStack::new(Vec::new(), Default::default(), Default::default()).unwrap();
    let fs = FileSystemEnvironmentAccessor::unrestricted(&LOCAL_FS);
    let home = tempfile::tempdir()?;
    let service = HostSkillsService::new(
        AbsolutePathBuf::from_absolute_path(home.path())?,
        /*bundled_skills_enabled*/ false,
    );
    let input = HostSkillsLoadInput::new(cwd, Vec::new(), config).with_project_awareness();
    let discover = || async { service.snapshot_for_config(&input, Some(&fs)).await.project };
    assert_eq!(discover().await.0, ["expo"].into());
    fs::write(
        app.join("package.json"),
        r#"{"dependencies":{"convex":"*"}}"#,
    )?;
    assert_eq!(discover().await.0, ["convex"].into());
    fs::write(
        app.join("package.json"),
        r#"{"peerDependencies":{"@clerk/clerk-js":"*"}}"#,
    )?;
    fs::write(app.join("wrangler.toml"), "")?;
    assert_eq!(discover().await.0, ["clerk", "cloudflare"].into());
    fs::create_dir(app.join("src/.git"))?;
    assert_eq!(discover().await, Project::default());
    Ok(())
}
