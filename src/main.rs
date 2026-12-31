#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod github;
mod repo;
#[cfg(test)]
mod tests;
mod tools;
mod views;
mod work;

use anyhow::{Result, ensure};
use pulse_ui::{self as ui, Shell, eframe, egui::*};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use work::{Action, Output, Task, Workers};

fn main() {
    ui::run("Fleet", Fleet::new)
}

fn label(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

#[derive(Serialize, Deserialize, Clone, Default)]
struct Entry {
    path: PathBuf,
    group: String,
    pinned: bool,
}

#[derive(Serialize, Deserialize)]
struct Workspace {
    repos: Vec<Entry>,
    depth: usize,
    slots: usize,
    refresh_minutes: u64,
}
impl Default for Workspace {
    fn default() -> Self {
        Self {
            repos: vec![],
            depth: 2,
            slots: 3,
            refresh_minutes: 0,
        }
    }
}
impl Workspace {
    fn load(path: &Path) -> Result<Self> {
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        ensure!(path.metadata()?.len() <= 8 << 20, "Workspace too large");
        let ws: Self = serde_json::from_slice(&fs::read(path)?)?;
        ensure!(
            ws.depth <= 8
                && (1..=6).contains(&ws.slots)
                && ws.refresh_minutes <= 120
                && ws.repos.len() <= 500
                && ws
                    .repos
                    .iter()
                    .all(|r| r.path.is_absolute() && r.group.len() <= 200),
            "Invalid workspace"
        );
        Ok(ws)
    }
    fn add(&mut self, paths: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
        let mut seen = self
            .repos
            .iter()
            .map(|e| e.path.to_string_lossy().to_lowercase())
            .collect::<std::collections::HashSet<_>>();
        let fresh = paths
            .into_iter()
            .filter(|p| seen.insert(p.to_string_lossy().to_lowercase()))
            .collect::<Vec<_>>();
        ensure!(
            seen.len() <= 500,
            "This would exceed 500 working folders. Remove some entries first."
        );
        self.repos.extend(fresh.iter().map(|p| Entry {
            path: p.clone(),
            ..Default::default()
        }));
        Ok(fresh)
    }
}

#[derive(Default)]
struct Snapshot {
    local: Option<Box<repo::Local>>,
    remote: Option<github::Cloud>,
    error: Option<String>,
    last_build: Option<(bool, String)>,
    refreshed: String,
}

struct Record {
    path: PathBuf,
    title: String,
    text: String,
    ok: bool,
}

#[derive(Default)]
struct Draft {
    tag: String,
    title: String,
    notes: String,
}

enum Confirm {
    Trust(Vec<PathBuf>),
    Run(Vec<Task>),
}

struct Fleet {
    shell: Shell,
    page: usize,
    space: Workspace,
    selected: PathBuf,
    snapshots: HashMap<PathBuf, Snapshot>,
    workers: Workers,
    log: VecDeque<Record>,
    record: usize,
    query: String,
    filter: usize,
    branch: String,
    drafts: HashMap<PathBuf, Draft>,
    confirm: Option<Confirm>,
    next_refresh: Instant,
    locked: Option<String>,
    dirty: bool,
    closing: bool,
}

impl Fleet {
    fn new(_: &eframe::CreationContext<'_>, shell: Shell) -> Self {
        let data = Workspace::load(&shell.dir.join("workspace.json"));
        let locked = data
            .as_ref()
            .err()
            .map(|e| format!("Cannot read workspace.json: {e:#}. Saving is off to protect it."));
        let space = data.unwrap_or_default();
        let selected = space
            .repos
            .first()
            .map(|e| e.path.clone())
            .unwrap_or_default();
        let mut fleet = Self {
            shell,
            page: 0,
            space,
            selected,
            snapshots: HashMap::new(),
            workers: Workers::default(),
            log: VecDeque::new(),
            record: 0,
            query: String::new(),
            filter: 0,
            branch: String::new(),
            drafts: HashMap::new(),
            confirm: None,
            next_refresh: Instant::now(),
            locked,
            dirty: false,
            closing: false,
        };
        fleet.refresh();
        fleet
    }
    fn refresh(&mut self) {
        for entry in &self.space.repos {
            self.workers.schedule(entry.path.clone(), Action::Scan);
        }
        self.next_refresh = Instant::now() + Duration::from_secs(self.space.refresh_minutes * 60);
    }
    fn save_workspace(&mut self) {
        if !self.dirty || self.locked.is_some() {
            return;
        }
        let path = self.shell.dir.join("workspace.json");
        let result = serde_json::to_vec_pretty(&self.space)
            .map_err(std::io::Error::other)
            .and_then(|bytes| ui::save(&path, bytes));
        if let Err(e) = result {
            self.locked = Some(format!("Cannot save the workspace: {e}"));
        }
        self.dirty = false;
    }
    fn choose(&mut self, path: PathBuf) {
        if self.selected != path {
            self.selected = path;
            self.branch.clear();
        }
    }
    fn discover(&mut self, paths: Vec<PathBuf>) {
        if !paths.is_empty() {
            if self.confirm.is_some() || self.workers.busy(Path::new("")) {
                self.shell
                    .notice("Finish the current folder review before adding more.");
            } else {
                self.workers
                    .schedule(PathBuf::new(), Action::Discover(paths, self.space.depth));
                self.page = 0;
            }
        }
    }
    fn review(&mut self, path: &Path, action: Action) {
        self.confirm = Some(Confirm::Run(vec![Task {
            dir: path.into(),
            action,
        }]));
    }
    fn finish(&mut self, task: Task, result: Result<Output>, secs: f32) {
        let path = task.dir;
        let action = task.action;
        let title = format!(
            "{}    {}    {:.1}s",
            chrono::Local::now().format("%H:%M:%S"),
            action.label(),
            secs
        );
        let ok = result.is_ok();
        let snapshot = self.snapshots.entry(path.clone()).or_default();
        let text = match result {
            Ok(Output::Found(paths)) => {
                if !self.closing {
                    self.confirm = Some(Confirm::Trust(paths));
                }
                return;
            }
            Ok(Output::Status(data)) => {
                if snapshot
                    .remote
                    .as_ref()
                    .is_some_and(|r| Some(&r.slug) != data.slug.as_ref())
                {
                    snapshot.remote = None
                }
                if snapshot
                    .local
                    .as_ref()
                    .is_some_and(|old| old.oid != data.oid)
                {
                    snapshot.last_build = None;
                }
                snapshot.local = Some(data);
                snapshot.refreshed = chrono::Local::now().format("%H:%M:%S").to_string();
                snapshot.error = None;
                return;
            }
            Ok(Output::Cloud(cloud)) => {
                let errors = cloud.errors.join("\n");
                snapshot.remote = Some(cloud);
                if errors.is_empty() {
                    return;
                }
                self.shell
                    .notice("Some GitHub data could not be loaded. See Activity.");
                errors
            }
            Ok(Output::Report(report)) => report,
            Err(e) => {
                let reason = format!("{e:#}");
                if matches!(action, Action::Scan) {
                    snapshot.local = None;
                    snapshot.remote = None;
                    snapshot.error = Some(reason.clone());
                }
                self.shell
                    .notice(format!("{} failed. See Activity.", action.label()));
                reason
            }
        };
        let ok = ok && !matches!(action, Action::Cloud(_));
        if matches!(action, Action::Build(..)) {
            snapshot.last_build = Some((ok, action.label()));
        }
        if !self.closing {
            match &action {
                Action::Fetch | Action::Switch { .. } | Action::Build(..) => {
                    self.workers.schedule(path.clone(), Action::Scan)
                }
                Action::Retry(slug, _) | Action::Draft { slug, .. } if ok => {
                    if matches!(action, Action::Draft { .. }) {
                        self.drafts.remove(&path);
                    }
                    self.workers
                        .schedule(path.clone(), Action::Cloud(slug.clone()));
                }
                _ => {}
            }
        }
        self.log.push_front(Record {
            path,
            title,
            text,
            ok,
        });
        self.log.truncate(160);
        self.record = 0;
    }
}

impl eframe::App for Fleet {
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        if ctx.input(|i| i.viewport().close_requested()) && !self.workers.running.is_empty() {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.closing = true;
            self.workers.cancel();
        }
        for (task, result, secs) in self.workers.poll(ctx, self.space.slots) {
            self.finish(task, result, secs);
        }
        if self.closing {
            if self.workers.running.is_empty() {
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
        } else {
            if self.space.refresh_minutes > 0 && self.next_refresh <= Instant::now() {
                self.refresh();
            }
            self.discover(ui::dropped(ctx));
            self.draw(ctx);
            self.save_workspace();
        }
        if !self.workers.pending.is_empty() || !self.workers.running.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(150));
        } else if self.space.refresh_minutes > 0 {
            ctx.request_repaint_after(self.next_refresh.saturating_duration_since(Instant::now()));
        }
    }
}
