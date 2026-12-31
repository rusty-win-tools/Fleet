use crate::{
    github::{self, Cloud},
    repo::{self, BuildTask, Local},
    tools::Tools,
};
use anyhow::{Result, ensure};
use pulse_ui::egui::Context;
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Instant,
};

#[derive(Clone)]
pub enum Action {
    Discover(Vec<PathBuf>, usize),
    Scan,
    Fetch,
    Log(String),
    Cloud(String),
    Switch {
        branch: String,
        create: bool,
        head: String,
    },
    Build(BuildTask, String),
    Retry(String, u64),
    Draft {
        slug: String,
        head: String,
        tag: String,
        title: String,
        body: String,
    },
}

impl Action {
    pub fn label(&self) -> String {
        match self {
            Self::Discover(..) => "Find repositories".into(),
            Self::Scan => "Refresh worktree".into(),
            Self::Fetch => "Fetch origin".into(),
            Self::Log(s) => format!("Inspect {}", s.chars().take(10).collect::<String>()),
            Self::Cloud(s) => format!("Check {s} on GitHub"),
            Self::Switch { branch, create, .. } => format!(
                "{} {branch}",
                if *create {
                    "Create and switch to"
                } else {
                    "Switch to"
                }
            ),
            Self::Build(b, _) => b.label(),
            Self::Retry(_, id) => format!("Retry failed PR jobs in run {id}"),
            Self::Draft { tag, .. } => format!("Create unpublished draft {tag}"),
        }
    }
    fn execute(&self, t: &Tools) -> Result<Output> {
        let msg = match self {
            Self::Discover(paths, d) => {
                return Ok(Output::Found(repo::discover(paths.clone(), *d, t.stop)?));
            }
            Self::Scan => return Ok(Output::Status(Box::new(repo::inspect(t)?))),
            Self::Cloud(slug) => return Ok(Output::Cloud(github::inspect(t, slug)?)),
            Self::Fetch => {
                t.git(&["remote", "get-url", "origin"])?;
                t.git(&["fetch", "--no-recurse-submodules", "origin"])?;
                "Fetched remote refs. Working files were not changed.".into()
            }
            Self::Log(sha) => {
                ensure!(
                    sha.len() >= 40 && sha.bytes().all(|c| c.is_ascii_hexdigit()),
                    "Select a revision"
                );
                t.git_text(&[
                    "show",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-show-signature",
                    "--stat",
                    "--format=fuller",
                    sha,
                    "--",
                ])?
            }
            Self::Switch {
                branch,
                create,
                head,
            } => repo::switch(t, branch, *create, head)?,
            Self::Build(b, head) => b.execute(t, head)?,
            Self::Retry(slug, id) => github::retry(t, slug, *id)?,
            Self::Draft {
                slug,
                head,
                tag,
                title,
                body,
            } => github::draft(t, slug, head, tag, title, body)?,
        };
        Ok(Output::Report(msg))
    }
}

pub enum Output {
    Found(Vec<PathBuf>),
    Status(Box<Local>),
    Cloud(Cloud),
    Report(String),
}
pub struct Task {
    pub dir: PathBuf,
    pub action: Action,
}
pub struct Active {
    pub task: Task,
    pub started: Instant,
    stop: Arc<AtomicBool>,
    handle: JoinHandle<Result<Output>>,
}
impl Active {
    pub fn cancel(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub struct Workers {
    pub pending: VecDeque<Task>,
    pub running: Vec<Active>,
}
impl Workers {
    pub fn schedule(&mut self, dir: PathBuf, action: Action) {
        if self
            .pending
            .iter()
            .chain(self.running.iter().map(|w| &w.task))
            .any(|t| t.dir == dir && t.action.label() == action.label())
        {
            return;
        }
        self.pending.push_back(Task { dir, action });
    }
    pub fn busy(&self, path: &Path) -> bool {
        self.running.iter().any(|w| w.task.dir == path)
            || self.pending.iter().any(|w| w.dir == path)
    }
    pub fn cancel(&mut self) {
        self.pending.clear();
        for w in &self.running {
            w.cancel();
        }
    }
    pub fn poll(&mut self, ctx: &Context, limit: usize) -> Vec<(Task, Result<Output>, f32)> {
        let mut results = vec![];
        for i in (0..self.running.len()).rev() {
            if self.running[i].handle.is_finished() {
                let w = self.running.swap_remove(i);
                let result = w
                    .handle
                    .join()
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("Worker stopped unexpectedly")));
                results.push((w.task, result, w.started.elapsed().as_secs_f32()));
            }
        }
        while self.running.len() < limit {
            let Some(index) = self
                .pending
                .iter()
                .position(|t| self.running.iter().all(|a| a.task.dir != t.dir))
            else {
                break;
            };
            let task = self.pending.remove(index).unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let signal = stop.clone();
            let (dir, action) = (task.dir.clone(), task.action.clone());
            let ctx = ctx.clone();
            let handle = thread::spawn(move || {
                let out = action.execute(&Tools {
                    dir: &dir,
                    stop: &signal,
                });
                ctx.request_repaint();
                out
            });
            self.running.push(Active {
                task,
                started: Instant::now(),
                stop,
                handle,
            });
        }
        results
    }
}
