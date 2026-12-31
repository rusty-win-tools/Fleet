use super::*;
use std::sync::atomic::AtomicBool;
use tools::Tools;

#[test]
fn git_workspace_handles_changes_and_branch_guards() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("my project");
    fs::create_dir(&root)?;
    let stop = AtomicBool::new(false);
    let t = Tools {
        dir: &root,
        stop: &stop,
    };
    t.git(&["init", "-q", "-b", "test-base"])?;
    fs::write(root.join("example file.txt"), "one")?;
    fs::write(root.join("package.json"), r#"{"scripts":{"test":"test"}}"#)?;
    t.git(&["add", "--", "example file.txt", "package.json"])?;
    t.git(&[
        "-c",
        "user.name=Fleet tests",
        "-c",
        "user.email=tests@example.invalid",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-q",
        "-m",
        "Test revision",
    ])?;
    t.git(&[
        "remote",
        "add",
        "origin",
        "git@github.com:example/project.git",
    ])?;
    let initial = repo::inspect(&t)?;
    assert_eq!(initial.count, 0);
    assert_eq!(initial.commits[0].2, "Test revision");
    assert_eq!(initial.branches[0].name, "test-base");
    assert_eq!(initial.slug.as_deref(), Some("example/project"));
    assert_eq!(initial.builds, vec![repo::BuildTask::NodeTest]);
    assert!(repo::switch(&t, "main", true, &initial.oid).is_err());
    assert!(repo::switch(&t, "--discard-changes", true, &initial.oid).is_err());
    assert!(repo::switch(&t, "feature/bad", true, "stale").is_err());
    repo::switch(&t, "feature/doc", true, &initial.oid)?;
    fs::write(root.join("example file.txt"), "two")?;
    let changed = repo::status(&t)?;
    assert_eq!(
        changed.files,
        vec![(".M".to_string(), "example file.txt".to_string())]
    );
    assert!(repo::switch(&t, "test-base", false, &initial.oid).is_err());
    assert_eq!(repo::status(&t)?.branch, "feature/doc");
    assert_eq!(fs::read_to_string(root.join("example file.txt"))?, "two");
    fs::write(root.join("example file.txt"), "one")?;
    repo::switch(&t, "test-base", false, &initial.oid)?;
    Ok(())
}

#[test]
fn discovery_limits_depth_ignores_build_artifacts_and_round_trips() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let base = dir.path().to_path_buf();
    fs::create_dir_all(base.join("target").join("build").join(".git"))?;
    let project = base.join("team").join("tool");
    fs::create_dir_all(&project)?;
    fs::write(project.join(".git"), "gitdir: elsewhere")?;
    let search = |d| repo::discover(vec![base.clone()], d, &AtomicBool::new(false));
    assert!(search(1).is_err());
    let found = search(2)?;
    assert_eq!(found, vec![project.clone()]);
    let mut w = Workspace::default();
    assert_eq!(w.add(found)?.len(), 1);
    assert!(w.add(vec![project.clone()])?.is_empty());
    let file = base.join("ws.json");
    ui::save(&file, serde_json::to_vec(&w)?)?;
    assert_eq!(Workspace::load(&file)?.repos[0].path, project);
    fs::write(&file, "{")?;
    assert!(Workspace::load(&file).is_err());
    Ok(())
}

#[test]
fn git_and_github_inputs_restrict_actions_to_reviewed_targets() {
    assert_eq!(
        repo::slug("https://github.com/acme/demo.git").as_deref(),
        Some("acme/demo")
    );
    for bad in [
        "https://example.com/org/repo",
        "https://github.com/owner/../other",
        "https://github.com/owner/repo?x=1",
        "https://github.com/-R/demo",
    ] {
        assert!(repo::slug(bad).is_none());
    }
    assert!(github::check_tag("v1.2.3-rc.1").is_ok());
    for bad in ["--draft", "v", "v2..3", "v1/tag", "v2\n"] {
        assert!(github::check_tag(bad).is_err());
    }
    let mut r:github::Run=serde_json::from_str(r#"{"id":42,"name":"CI","branch":"topic","event":"pull_request","state":"failure","path":".github/workflows/windows.yml","created":"2026-03-05"}"#).unwrap();
    assert!(r.can_retry());
    r.event = "push".into();
    assert!(!r.can_retry());
    r.event = "pull_request".into();
    r.path = ".github/workflows/store-publish.yml".into();
    assert!(!r.can_retry());
}

#[test]
fn workers_serialize_per_checkout_and_cancel_waiting_work() {
    let mut jobs = Workers::default();
    let ctx = Context::default();
    for name in ["checkout-one", "checkout-two"] {
        jobs.schedule(name.into(), Action::Scan);
        jobs.schedule(name.into(), Action::Scan);
        jobs.schedule(name.into(), Action::Log("not-a-revision".into()));
    }
    jobs.poll(&ctx, 4);
    assert_eq!(jobs.running.len(), 2);
    assert_ne!(jobs.running[0].task.dir, jobs.running[1].task.dir);
    assert_eq!(jobs.pending.len(), 2);
    jobs.cancel();
    assert!(jobs.pending.is_empty());
}
