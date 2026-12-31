use super::{Entry, check_repository, execute, field, trusted, validate_action};
use anyhow::{Context, Result, ensure};
use rusty_fleet_engine::tools::Tools;
use serde_json::{Value, json};
use std::{
    collections::{HashSet, VecDeque},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Instant,
};

struct Task {
    id: u64,
    path: PathBuf,
    request: Value,
}

impl Task {
    fn info(&self) -> Value {
        json!({"job":self.id,"request":self.request})
    }

    fn launch(&self, signal: Arc<AtomicBool>) -> Result<JoinHandle<Result<Value>>> {
        let path = self.path.clone();
        let request = self.request.clone();
        Ok(thread::Builder::new()
            .name("Fleet repository task".into())
            .spawn(move || {
                check_repository(&path)?;
                execute(
                    &Tools {
                        dir: &path,
                        stop: &signal,
                    },
                    &request,
                )
            })?)
    }
}

struct Active {
    task: Task,
    started: Instant,
    stop: Arc<AtomicBool>,
    handle: JoinHandle<Result<Value>>,
}

pub(super) struct Batch {
    slots: usize,
    waiting: VecDeque<Task>,
    active: Vec<Active>,
}

impl Drop for Batch {
    fn drop(&mut self) {
        self.cancel(None);
        for job in self.active.drain(..) {
            let _ = job.handle.join();
        }
    }
}

impl Batch {
    pub fn new(entries: &[Entry], list: &[Value], slots: usize, serial: &mut u64) -> Result<Self> {
        ensure!((1..=500).contains(&list.len()), "Choose up to 500 tasks");
        let mut waiting = VecDeque::new();
        let mut seen = HashSet::new();
        for request in list {
            let path = PathBuf::from(field(request, "path")?);
            trusted(entries, &path)?;
            validate_action(request)?;
            let op = field(request, "op")?;
            ensure!(
                matches!(op, "build" | "inspect" | "fetch" | "github"),
                "This operation requires individual review"
            );
            ensure!(
                seen.insert((path.clone(), op, request["task"].as_str())),
                "Duplicate task in this folder"
            );
            *serial += 1;
            waiting.push_back(Task {
                id: *serial,
                path,
                request: request.clone(),
            });
        }
        Ok(Self {
            slots,
            waiting,
            active: Vec::new(),
        })
    }

    pub fn cancel(&mut self, id: Option<u64>) {
        self.waiting.retain(|task| id.is_some_and(|i| i != task.id));
        for job in &self.active {
            // An in-progress fetch may be writing refs; let Git finish it.
            if id.is_none_or(|i| i == job.task.id) && job.task.request["op"] != "fetch" {
                job.stop.store(true, Ordering::Relaxed);
            }
        }
    }

    pub fn poll(&mut self) -> Value {
        let mut results = Vec::new();
        for i in (0..self.active.len()).rev() {
            if !self.active[i].handle.is_finished() {
                continue;
            }
            let job = self.active.swap_remove(i);
            let output = job
                .handle
                .join()
                .unwrap_or_else(|_| Err(anyhow::anyhow!("Worker stopped unexpectedly")));
            results.push(json!({
                "request":job.task.request,"result":output.as_ref().ok(),
                "error":output.err().map(|e|format!("{e:#}")),"cancelled":job.stop.load(Ordering::Relaxed),
                "seconds":job.started.elapsed().as_secs_f32()
            }));
        }
        while self.active.len() < self.slots {
            let Some(index) = self
                .waiting
                .iter()
                .position(|t| self.active.iter().all(|a| a.task.path != t.path))
            else {
                break;
            };
            let Some(task) = self.waiting.remove(index) else {
                break;
            };
            let stop = Arc::new(AtomicBool::new(false));
            match task.launch(stop.clone()).context("Cannot start a worker") {
                Ok(handle) => self.active.push(Active {task, stop, started:Instant::now(), handle}),
                Err(e) => results.push(json!({"request":task.request,"error":format!("{e:#}"),"cancelled":false,"seconds":0})),
            }
        }
        json!({"done":self.waiting.is_empty()&&self.active.is_empty(),"results":results,
            "waiting":self.waiting.iter().map(Task::info).collect::<Vec<_>>(),
            "active":self.active.iter().map(|job| json!({
                "job":job.task.id, "request":job.task.request,"seconds":job.started.elapsed().as_secs()
            })).collect::<Vec<_>>()})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_each_folder_and_drops_queued_tasks_without_starting_tools() -> Result<()> {
        let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let entries = ["missing-a", "missing-b"].map(|name| Entry {
            path: root.path().join(name),
            group: String::new(),
            pinned: false,
        });
        let tasks: Vec<_> = entries
            .iter()
            .flat_map(|e| {
                [
                    json!({"op":"inspect","path":e.path}),
                    json!({"op":"fetch","path":e.path,"approved":true}),
                ]
            })
            .collect();
        let mut batch = Batch::new(&entries, &tasks, 4, &mut 0)?;
        let response = batch.poll();
        assert_eq!(response["active"].as_array().unwrap().len(), 2);
        assert_eq!(response["waiting"].as_array().unwrap().len(), 2);
        batch.cancel(Some(2));
        assert_eq!(batch.waiting.len(), 1);
        batch.cancel(None);
        assert!(batch.waiting.is_empty());
        Ok(())
    }
}
