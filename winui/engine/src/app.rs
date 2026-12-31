#[path = "jobs.rs"]
mod jobs;

use crate::store;
use anyhow::{Context, Result, bail, ensure};
use rusty_fleet_engine::{github, repo, tools::Tools};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    os::windows::fs::MetadataExt,
    path::{Component, Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
};
use windows_sys::Win32::{
    Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, GetDriveTypeW},
    System::WindowsProgramming::DRIVE_REMOTE,
};

#[derive(Serialize, Deserialize)]
struct Entry {
    path: PathBuf,
    group: String,
    pinned: bool,
}

#[derive(Serialize, Deserialize)]
struct Settings {
    depth: usize,
    slots: usize,
    minutes: u64,
}

impl Settings {
    fn load(path: &Path) -> Result<Self> {
        let settings = match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self {
                depth: 2,
                slots: 3,
                minutes: 0,
            },
            Err(e) => return Err(e.into()),
        };
        settings.validate()?;
        Ok(settings)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.depth <= 8 && (1..=6).contains(&self.slots) && self.minutes <= 120,
            "Use depth 0–8, 1–6 concurrent repositories and refresh 0–120 minutes"
        );
        Ok(())
    }
}

fn valid_path(path: &Path) -> bool {
    store::local(path)
        && path.file_name().is_some()
        && !path.components().any(|part| part == Component::ParentDir)
}

fn check_folder(path: &Path) -> Result<()> {
    ensure!(
        valid_path(path),
        "Choose a folder on a local drive, not a drive root"
    );
    let drive = path.as_os_str().as_encoded_bytes()[0];
    let root = [u16::from(drive), 58, 92, 0];
    ensure!(
        unsafe { GetDriveTypeW(root.as_ptr()) } != DRIVE_REMOTE,
        "Use a local folder"
    );
    for dir in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let m = dir.symlink_metadata().context("Cannot read this folder")?;
        ensure!(
            m.is_dir() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "Use a folder without links or junctions"
        );
    }
    Ok(())
}

fn check_repository(path: &Path) -> Result<()> {
    check_folder(path)?;
    let marker = path.join(".git");
    let metadata = marker
        .symlink_metadata()
        .context("This folder is no longer a repository")?;
    ensure!(
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "Choose a repository without a redirected .git entry"
    );
    if metadata.is_dir() {
        return Ok(());
    }
    ensure!(
        metadata.is_file() && metadata.len() <= 8192,
        "Invalid linked worktree marker"
    );
    let text = fs::read_to_string(marker)?;
    let target = text
        .trim_end()
        .strip_prefix("gitdir: ")
        .context("Invalid linked worktree")?;
    ensure!(
        !target.is_empty() && !target.chars().any(char::is_control),
        "Invalid linked worktree path"
    );
    let directory = std::path::absolute(path.join(target))?;
    check_folder(&directory).context("Linked worktree must use a local Git folder")
}

fn load(file: &Path) -> Result<Vec<Entry>> {
    if !file.try_exists()? {
        return Ok(Vec::new());
    }
    ensure!(file.metadata()?.len() <= 8 << 20, "Workspace too large");
    let entries: Vec<Entry> = serde_json::from_slice(&fs::read(file)?)?;
    ensure!(
        entries.len() <= 500
            && entries
                .iter()
                .all(|e| valid_path(&e.path) && e.group.len() <= 200),
        "Invalid workspace. No changes were made."
    );
    Ok(entries)
}

fn field<'a>(r: &'a Value, key: &str) -> Result<&'a str> {
    r[key].as_str().with_context(|| format!("Missing {key}"))
}

fn trusted(entries: &[Entry], path: &Path) -> Result<usize> {
    entries
        .iter()
        .position(|e| e.path == path)
        .context("Review and trust this folder first")
}

fn local_snapshot(local: repo::Local) -> Value {
    let branches: Vec<_> = local
        .branches
        .iter()
        .map(|b| json!({"name":b.name, "upstream":b.upstream, "tip":b.tip}))
        .collect();
    json!({
        "branch":local.branch, "oid":local.oid, "slug":local.slug, "at":chrono::Utc::now().timestamp(),
        "upstream":local.upstream, "ahead":local.ahead, "behind":local.behind,
        "count":local.count, "conflicts":local.conflicts, "files":local.files,
        "commits":local.commits, "branches":branches,
        "builds":local.builds.iter().map(|b| b.label()).collect::<Vec<_>>()
    })
}

fn cloud_snapshot(cloud: github::Cloud) -> Value {
    let reviews: Vec<_> = cloud.reviews.iter().map(|p| json!({
        "number":p.number, "title":p.title, "source":p.head_ref_name, "target":p.base_ref_name,
        "draft":p.is_draft, "decision":p.review_decision
    })).collect();
    let runs: Vec<_> = cloud
        .runs
        .iter()
        .map(|r| {
            json!({
                "name":r.name, "state":r.state, "branch":r.branch, "created":r.created, "id":r.id,
                "retry":r.can_retry(), "event":r.event
            })
        })
        .collect();
    let releases: Vec<_> = cloud.releases.iter().map(|r| json!({
        "tag":r.tag, "title":r.title, "date":r.date, "files":r.files, "draft":r.draft, "prerelease":r.prerelease,
        "url":if r.url.starts_with(&format!("https://github.com/{}/releases/",cloud.slug)) { Some(&r.url) } else { None }
    })).collect();
    json!({"slug":cloud.slug, "reviews":reviews, "runs":runs, "releases":releases,
        "complete":cloud.errors.is_empty(),"errors":cloud.errors, "at":cloud.at})
}

fn valid_revision(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64) && oid.bytes().all(|c| c.is_ascii_hexdigit())
}

fn validate_action(r: &Value) -> Result<()> {
    let op = field(r, "op")?;
    if matches!(
        op,
        "build" | "fetch" | "github" | "switch" | "retry" | "draft"
    ) {
        ensure!(
            r["approved"] == true,
            "Review the operation and confirm its target first"
        );
    }
    if matches!(op, "github" | "retry" | "draft") {
        let slug = field(r, "slug")?;
        ensure!(
            repo::slug(&format!("https://github.com/{slug}")).as_deref() == Some(slug),
            "Check the GitHub origin first"
        );
    }
    if matches!(op, "switch" | "draft" | "commit" | "build") {
        let oid = field(r, "oid")?;
        ensure!(
            valid_revision(oid) || (op == "build" && oid == "(initial)"),
            "Refresh the selected revision"
        );
    }
    match op {
        "switch" => {
            let name = field(r, "branch")?;
            let create = r["create"].as_bool().context("Choose a branch action")?;
            ensure!(
                !name.is_empty()
                    && name.len() <= 880
                    && !name.starts_with(['-', '@'])
                    && !name.chars().any(char::is_control)
                    && (!create || !name.eq_ignore_ascii_case("main"))
                    && name != field(r, "current")?,
                "Choose a different, literal topic or local branch name"
            );
        }
        "draft" => {
            github::check_tag(field(r, "tag")?)?;
            let title = field(r, "title")?;
            ensure!(
                field(r, "oid")?.len() == 40
                    && !title.trim().is_empty()
                    && title.len() <= 200
                    && field(r, "notes")?.len() <= 8000,
                "Choose a committed revision, title up to 200 bytes and notes up to 8,000 bytes"
            );
        }
        "retry" => ensure!(
            r["id"].as_u64().is_some_and(|id| id > 0),
            "Choose a failed PR check"
        ),
        "build" => ensure!(field(r, "task")?.len() <= 200, "Choose a detected task"),
        "inspect" | "commit" | "github" | "fetch" => {}
        _ => bail!("Unsupported repository operation"),
    }
    Ok(())
}

fn execute(tool: &Tools<'_>, r: &Value) -> Result<Value> {
    validate_action(r)?;
    match field(r, "op")? {
        "inspect" => Ok(local_snapshot(repo::inspect(tool)?)),
        "commit" => {
            let oid = field(r, "oid")?;
            Ok(json!(tool.git_text(&[
                "show",
                "--no-ext-diff",
                "--no-textconv",
                "--no-show-signature",
                "--stat",
                "--format=fuller",
                oid,
                "--",
            ])?))
        }
        "switch" => {
            let status = repo::status(tool)?;
            ensure!(
                status.branch == field(r, "current")?,
                "The active branch changed. Refresh before switching."
            );
            Ok(json!(repo::switch(
                tool,
                field(r, "branch")?,
                r["create"] == true,
                field(r, "oid")?
            )?))
        }
        "fetch" => {
            let address = tool.git_text(&["remote", "get-url", "origin"])?;
            ensure!(
                repo::slug(&address).as_deref() == r["slug"].as_str(),
                "Origin changed. Refresh and review it again."
            );
            tool.git(&["fetch", "--no-recurse-submodules", "origin"])?;
            Ok(json!("Fetched origin without merging or pulling."))
        }
        "retry" => Ok(json!(github::retry(
            tool,
            field(r, "slug")?,
            r["id"].as_u64().context("Select a run")?
        )?)),
        "draft" => Ok(json!(github::draft(
            tool,
            field(r, "slug")?,
            field(r, "oid")?,
            field(r, "tag")?,
            field(r, "title")?,
            field(r, "notes")?
        )?)),
        "github" => Ok(cloud_snapshot(github::inspect(tool, field(r, "slug")?)?)),
        "build" => {
            let label = field(r, "task")?;
            let head = field(r, "oid")?;
            let local = repo::inspect(tool)?;
            let task = local
                .builds
                .into_iter()
                .find(|b| b.label() == label)
                .context("This task is no longer detected. Refresh the repository.")?;
            Ok(json!(task.execute(tool, head)?))
        }
        _ => bail!("Unsupported repository operation"),
    }
}

enum Output {
    Found(Vec<PathBuf>),
    Report(Value),
}

struct Worker {
    stop: Arc<AtomicBool>,
    cancellable: bool,
    handle: JoinHandle<Result<Output>>,
}

#[derive(Default)]
pub struct Engine {
    pending: Vec<PathBuf>,
    worker: Option<Worker>,
    jobs: Option<jobs::Batch>,
    serial: u64,
    lock: Option<fs::File>,
}

impl Drop for Engine {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            if worker.cancellable {
                worker.stop.store(true, Ordering::Relaxed);
            }
            let _ = worker.handle.join();
        }
    }
}

impl Engine {
    pub fn handle(&mut self, request: &Value) -> Result<Value> {
        let dir = crate::data_dir()?;
        if self.lock.is_none() {
            let lock = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(dir.join("workspace.lock"))?;
            lock.try_lock()
                .context("Another Fleet preview has this workspace open")?;
            self.lock = Some(lock);
        }
        self.run(&dir.join("workspace.json"), request)
    }

    fn run(&mut self, file: &Path, r: &Value) -> Result<Value> {
        let op = field(r, "op")?;
        if op == "cancel" {
            if r["job"].is_null()
                && let Some(worker) = &self.worker
                && worker.cancellable
            {
                worker.stop.store(true, Ordering::Relaxed);
            }
            if let Some(batch) = &mut self.jobs {
                batch.cancel(r["job"].as_u64());
            }
            return Ok(json!(true));
        }
        if op == "pollBatch" {
            let batch = self.jobs.as_mut().context("No active queue")?;
            let response = batch.poll();
            if response["done"] == true {
                self.jobs = None;
            }
            return Ok(response);
        }
        if op == "poll" {
            let worker = self.worker.as_ref().context("No active job")?;
            if !worker.handle.is_finished() {
                return Ok(json!({"done":false}));
            }
            let worker = self.worker.take().context("Job already finished")?;
            let output = worker
                .handle
                .join()
                .map_err(|_| anyhow::anyhow!("Worker stopped unexpectedly"))??;
            let value = match output {
                Output::Found(paths) => {
                    ensure!(!worker.stop.load(Ordering::Relaxed), "Discovery stopped");
                    self.pending = paths;
                    json!(self.pending)
                }
                Output::Report(value) => value,
            };
            return Ok(json!({"done":true, "value":value}));
        }
        let mut entries = load(file)?;
        if op == "list" {
            return Ok(json!(entries));
        }
        let preferences = file.with_file_name("settings.json");
        if op == "settings" {
            return Ok(json!(Settings::load(&preferences)?));
        }
        ensure!(
            self.worker.is_none() && self.jobs.is_none(),
            "Wait for the active task or stop it first"
        );
        match op {
            "saveSettings" => {
                let prefs: Settings = serde_json::from_value(r.clone())?;
                prefs.validate()?;
                ensure!(
                    prefs.minutes == 0 || r["approved"] == true,
                    "Authorize local refresh first"
                );
                store::save(&preferences, serde_json::to_vec(&prefs)?)?;
                return Ok(json!(prefs));
            }
            "batch" => {
                let slots = Settings::load(&preferences)?.slots;
                let tasks = r["tasks"].as_array().context("Choose jobs to run")?;
                self.jobs = Some(jobs::Batch::new(&entries, tasks, slots, &mut self.serial)?);
                return Ok(json!(true));
            }
            "folder" => {
                let path = Path::new(field(r, "path")?);
                trusted(&entries, path)?;
                check_folder(path)?;
                return Ok(json!(path));
            }
            "discardDiscovery" => {
                self.pending.clear();
                return Ok(json!(true));
            }
            "trust" => {
                ensure!(r["approved"] == true, "Confirm the selected folders first");
                let chosen: Vec<PathBuf> = serde_json::from_value(r["paths"].clone())?;
                ensure!(
                    !chosen.is_empty() && chosen.len() <= 500,
                    "Choose the folders to trust"
                );
                let mut seen: HashSet<_> = entries
                    .iter()
                    .map(|e| e.path.to_string_lossy().to_lowercase())
                    .collect();
                for path in chosen {
                    ensure!(self.pending.contains(&path), "Review this folder first");
                    check_repository(&path).context("Repository changed. Discover again.")?;
                    if seen.insert(path.to_string_lossy().to_lowercase()) {
                        entries.push(Entry {
                            path,
                            group: String::new(),
                            pinned: false,
                        });
                    }
                }
                ensure!(
                    entries.len() <= 500,
                    "A workspace can contain up to 500 repositories"
                );
            }
            "edit" | "forget" => {
                let i = trusted(&entries, Path::new(field(r, "path")?))?;
                if op == "forget" {
                    entries.remove(i);
                } else {
                    let group = field(r, "group")?.trim();
                    ensure!(
                        group.len() <= 200 && !group.chars().any(char::is_control),
                        "Use a short group name"
                    );
                    entries[i].group = group.into();
                    entries[i].pinned = r["pinned"].as_bool().context("Choose a pin state")?;
                }
            }
            "discover" | "inspect" | "commit" | "switch" | "retry" | "draft" | "build"
            | "fetch" | "github" => {
                if op != "discover" {
                    trusted(&entries, Path::new(field(r, "path")?))?;
                    validate_action(r)?;
                }
                let request = r.clone();
                let stop = Arc::new(AtomicBool::new(false));
                let signal = Arc::clone(&stop);
                let handle = thread::spawn(move || {
                    if request["op"] == "discover" {
                        let paths: Vec<PathBuf> = serde_json::from_value(request["paths"].clone())?;
                        ensure!((1..=64).contains(&paths.len()), "Choose 1–64 local folders");
                        for path in &paths {
                            check_folder(path)?;
                        }
                        let depth = request["depth"]
                            .as_u64()
                            .filter(|&d| d <= 8)
                            .context("Choose a depth from 0 to 8")?;
                        return Ok(Output::Found(repo::discover(
                            paths,
                            depth as usize,
                            &signal,
                        )?));
                    }
                    let path = PathBuf::from(field(&request, "path")?);
                    check_repository(&path)?;
                    let tools = Tools {
                        dir: &path,
                        stop: &signal,
                    };
                    Ok(Output::Report(execute(&tools, &request)?))
                });
                self.worker = Some(Worker {
                    stop,
                    handle,
                    cancellable: !matches!(op, "switch" | "retry" | "draft" | "fetch"),
                });
                return Ok(json!({"done":false}));
            }
            _ => bail!("Unknown Fleet command"),
        }
        store::save(file, serde_json::to_vec(&entries)?)?;
        if op == "trust" {
            self.pending.clear();
        }
        Ok(json!(entries))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trust_requires_discovery_and_forget_preserves_the_worktree() -> Result<()> {
        let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let file = root.path().join("workspace.json");
        let project = root.path().join("project");
        fs::create_dir_all(project.join(".git"))?;
        fs::create_dir_all(root.path().join(r"target\generated\.git"))?;
        let mut engine = Engine::default();
        let request = json!({"op":"trust", "paths":[project], "approved":true});
        assert!(engine.run(&file, &request).is_err());
        assert!(
            engine
                .run(&file, &json!({"op":"inspect","path":project}))
                .is_err()
        );
        engine.pending = repo::discover(vec![root.path().to_owned()], 3, &AtomicBool::new(false))?;
        assert_eq!(engine.pending, std::slice::from_ref(&project));
        assert!(
            engine
                .run(&file, &json!({"op":"trust","paths":[project]}))
                .is_err()
        );
        let rows = engine.run(&file, &request)?;
        assert_eq!(rows[0]["path"], json!(project));
        engine.run(
            &file,
            &json!({"op":"edit", "path":project, "pinned":true, "group":"Tools"}),
        )?;
        assert!(load(&file)?[0].pinned);
        engine.run(&file, &json!({"op":"forget","path":project}))?;
        assert!(load(&file)?.is_empty() && project.join(".git").is_dir());
        Ok(())
    }

    #[test]
    fn linked_worktrees_recheck_the_git_folder_and_cancelled_reviews_expire() -> Result<()> {
        let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let worktree = root.path().join("worktree");
        let settings = root.path().join("workspace.json");
        fs::create_dir(&worktree)?;
        fs::create_dir(root.path().join("metadata"))?;
        let marker = worktree.join(".git");
        fs::write(&marker, "gitdir: ..\\metadata\n")?;
        check_repository(&worktree)?;
        let mut engine = Engine::default();
        let request = json!({"op":"trust","paths":[worktree],"approved":true});
        engine.pending.push(worktree.clone());
        engine.run(&settings, &json!({"op":"discardDiscovery"}))?;
        assert!(engine.run(&settings, &request).is_err());
        engine.pending.push(worktree);
        for invalid in [
            "not a linked worktree",
            "gitdir: ..\\missing",
            "gitdir: \\\\server\\share\\project",
        ] {
            fs::write(&marker, invalid)?;
            assert!(engine.run(&settings, &request).is_err());
        }
        assert!(!settings.exists());
        Ok(())
    }

    #[test]
    fn partial_github_results_keep_retryable_pr_runs_without_authorizing_drafts() {
        let run: github::Run = serde_json::from_value(json!({
            "id":123,"name":"CI","event":"pull_request","branch":"topic",
            "path":".github/workflows/ci.yml","state":"failure","created":"2026-03-05"
        }))
        .unwrap();
        let mut cloud = github::Cloud {
            slug: "example/project".into(),
            runs: vec![run],
            errors: vec!["Releases unavailable".into()],
            ..Default::default()
        };
        let view = cloud_snapshot(cloud.clone());
        assert_eq!(view["runs"][0]["retry"], true);
        assert_eq!(view["complete"], false);
        cloud.errors.clear();
        cloud.runs[0].event = "push".into();
        let view = cloud_snapshot(cloud);
        assert_eq!(view["complete"], true);
        assert_eq!(view["runs"][0]["retry"], false);
    }

    #[test]
    fn malformed_workspace_and_invalid_revision_do_not_start_tools() -> Result<()> {
        let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let file = root.path().join("workspace.json");
        fs::write(&file, b"broken")?;
        let mut engine = Engine::default();
        assert!(
            engine
                .run(&file, &json!({"op":"forget","path":root.path()}))
                .is_err()
        );
        assert_eq!(fs::read(&file)?, b"broken");
        let tools = Tools {
            dir: root.path(),
            stop: &AtomicBool::new(false),
        };
        assert!(execute(&tools, &json!({"op":"commit","oid":"--all"})).is_err());
        assert!(!valid_path(Path::new(r"\\server\share\work")));
        assert!(!valid_path(Path::new(r"C:\work\..\other")));
        Ok(())
    }

    #[test]
    fn folder_handoff_validates_every_root_before_replacing_a_pending_review() -> Result<()> {
        let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let file = root.path().join("workspace.json");
        let old = root.path().join("before");
        let project = root.path().join("project");
        let invalid = root.path().join("file.txt");
        fs::create_dir_all(project.join(".git"))?;
        fs::write(&invalid, "not a folder")?;
        let mut engine = Engine::default();
        engine.pending.push(old.clone());
        engine.run(
            &file,
            &json!({"op":"discover","paths":[project,invalid],"depth":1}),
        )?;
        let result = engine.worker.take().unwrap().handle.join().unwrap();
        assert!(result.is_err());
        assert_eq!(engine.pending, [old]);
        assert!(!file.exists());
        Ok(())
    }

    #[test]
    fn mutations_need_approval_and_reviewed_targets_before_scheduling() -> Result<()> {
        let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let file = root.path().join("workspace.json");
        fs::write(
            &file,
            serde_json::to_vec(&[Entry {
                path: root.path().into(),
                group: String::new(),
                pinned: false,
            }])?,
        )?;
        let mut engine = Engine::default();
        let oid = "a".repeat(40);
        for action in [
            json!({"op":"switch","path":root.path(),"current":"master","branch":"topic","create":true,"oid":oid}),
            json!({"op":"switch","path":root.path(),"current":"master","branch":"--force","create":false,"oid":oid,"approved":true}),
            json!({"op":"draft","path":root.path(),"slug":"example/project","oid":oid,"tag":"--bad","approved":true}),
            json!({"op":"retry","path":root.path(),"slug":"example/project","id":42}),
            json!({"op":"batch","tasks":[{"op":"fetch","path":root.path()}]}),
            json!({"op":"batch","tasks":[{"op":"build","path":root.path(),"oid":oid,"task":"cargo test --locked"}]}),
            json!({"op":"batch","tasks":[{"op":"inspect","path":root.path().join("untrusted")}]}),
        ] {
            assert!(engine.run(&file, &action).is_err());
            assert!(engine.worker.is_none() && engine.jobs.is_none());
        }
        let mut prefs = json!({"op":"saveSettings","depth":3,"minutes":10,"slots":4});
        assert!(engine.run(&file, &prefs).is_err());
        prefs["approved"] = true.into();
        engine.run(&file, &prefs)?;
        assert_eq!(engine.run(&file, &json!({"op":"settings"}))?["minutes"], 10);
        Ok(())
    }
}
