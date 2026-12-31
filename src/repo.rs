use crate::tools::{Tools, locate};
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::BTreeSet,
    fs,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

pub fn discover(roots: Vec<PathBuf>, depth: usize, stop: &AtomicBool) -> Result<Vec<PathBuf>> {
    let mut todo = roots.into_iter().map(|p| (p, 0)).collect::<Vec<_>>();
    let mut seen = BTreeSet::new();
    let mut found = BTreeSet::new();
    let mut ignored = 0;
    while let Some((path, level)) = todo.pop() {
        ensure!(!stop.load(Ordering::Relaxed), "Stopped by user");
        ensure!(
            seen.len() < 20000 && found.len() < 500,
            "Scan limit reached. Choose a smaller parent folder."
        );
        let Ok(m) = path.symlink_metadata() else {
            ignored += 1;
            continue;
        };
        if !m.is_dir() || m.file_attributes() & 0x400 != 0 || !seen.insert(path.clone()) {
            continue;
        }
        let git = path.join(".git");
        if git.is_dir() || git.is_file() {
            found.insert(std::path::absolute(path)?);
            continue;
        }
        if level == depth {
            continue;
        }
        let Ok(list) = fs::read_dir(path) else {
            ignored += 1;
            continue;
        };
        for entry in list.flatten() {
            if entry.file_type().is_ok_and(|m| m.is_dir())
                && !matches!(
                    entry.file_name().to_str(),
                    Some(".git" | "target" | "node_modules" | ".venv" | "dist" | "vendor")
                )
            {
                ensure!(
                    todo.len() < 20000,
                    "Scan limit reached. Choose a smaller folder."
                );
                todo.push((entry.path(), level + 1));
            }
        }
    }
    ensure!(
        !found.is_empty(),
        "No working repositories found ({ignored} paths could not be read). Choose a repository root or raise the search depth."
    );
    Ok(found.into_iter().collect())
}

#[derive(Default, Clone)]
pub struct Local {
    pub branch: String,
    pub oid: String,
    pub upstream: String,
    pub ahead: u32,
    pub behind: u32,
    pub count: usize,
    pub conflicts: usize,
    pub files: Vec<(String, String)>,
    pub branches: Vec<Branch>,
    pub commits: Vec<(String, String, String)>,
    pub slug: Option<String>,
    pub builds: Vec<BuildTask>,
}

#[derive(Clone)]
pub struct Branch {
    pub name: String,
    pub upstream: String,
    pub tip: String,
}

fn parse_status(bytes: &[u8]) -> Result<Local> {
    let text = String::from_utf8_lossy(bytes);
    let mut status = Local::default();
    for line in text.split('\0').filter(|s| !s.is_empty()) {
        if let Some(v) = line.strip_prefix("# branch.head ") {
            status.branch = v.to_string()
        } else if let Some(v) = line.strip_prefix("# branch.oid ") {
            status.oid = v.to_string()
        } else if let Some(v) = line.strip_prefix("# branch.upstream ") {
            status.upstream = v.to_string()
        } else if let Some(v) = line.strip_prefix("# branch.ab ") {
            let (a, b) = v.split_once(' ').context("Malformed tracking counts")?;
            status.ahead = a.trim_start_matches('+').parse()?;
            status.behind = b.trim_start_matches('-').parse()?;
        } else if !line.starts_with('#') {
            status.count += 1;
            if line.starts_with("u ") {
                status.conflicts += 1;
            }
            if status.files.len() >= 2000 {
                continue;
            }
            let (code, name) = if let Some(untracked) = line.strip_prefix("? ") {
                ("??", untracked)
            } else {
                let parts = if line.starts_with("u ") { 11 } else { 9 };
                (
                    line.split(' ').nth(1).unwrap_or("!"),
                    line.splitn(parts, ' ').last().unwrap_or(line),
                )
            };
            status.files.push((code.into(), name.into()));
        }
    }
    ensure!(
        !status.branch.is_empty() && !status.oid.is_empty(),
        "Git did not report a worktree"
    );
    Ok(status)
}

pub fn slug(url: &str) -> Option<String> {
    let full = url
        .strip_prefix("https://github.com/")
        .or_else(|| url.strip_prefix("git@github.com:"))
        .or_else(|| url.strip_prefix("ssh://git@github.com/"))?;
    let repo = full
        .trim_end_matches('/')
        .strip_suffix(".git")
        .unwrap_or_else(|| full.trim_end_matches('/'));
    let (owner, name) = repo.split_once('/')?;
    let valid = |s: &str| {
        !s.is_empty()
            && s.len() <= 100
            && !s.starts_with('-')
            && !matches!(s, "." | "..")
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
    };
    (valid(owner) && valid(name)).then(|| repo.to_owned())
}

pub fn remote(tool: &Tools) -> Result<String> {
    let url = tool.git_text(&["remote", "get-url", "origin"])?;
    slug(&url).context("Origin is not a supported github.com repository")
}

pub fn status(tool: &Tools) -> Result<Local> {
    ensure!(
        tool.dir.join(".git").exists(),
        "Working directory is no longer a repository"
    );
    parse_status(&tool.git(&[
        "status",
        "--porcelain=v2",
        "--branch",
        "-z",
        "--untracked-files=normal",
        "--no-renames",
    ])?)
}

pub fn inspect(tool: &Tools) -> Result<Local> {
    let mut data = status(tool)?;
    data.slug = remote(tool).ok();
    data.builds = BuildTask::detect(tool.dir);
    for row in tool
        .git_text(&[
            "for-each-ref",
            "--sort=-committerdate",
            "--count=1000",
            "--format=%(refname:strip=2)%09%(upstream:short)%09%(objectname:short) %(subject)",
            "refs/heads",
        ])?
        .lines()
    {
        let mut items = row.splitn(3, '\t');
        if let (Some(name), Some(upstream), Some(tip)) = (items.next(), items.next(), items.next())
        {
            data.branches.push(Branch {
                name: name.into(),
                upstream: upstream.into(),
                tip: tip.into(),
            });
        }
    }
    if data.oid != "(initial)" {
        for line in tool
            .git_text(&[
                "log",
                "-n",
                "60",
                "--no-show-signature",
                "--format=%H%x09%cs  %an%x09%s",
            ])?
            .lines()
        {
            let mut items = line.splitn(3, '\t');
            if let (Some(oid), Some(author), Some(subject)) =
                (items.next(), items.next(), items.next())
            {
                data.commits
                    .push((oid.into(), author.into(), subject.into()));
            }
        }
    }
    Ok(data)
}

pub fn switch(tool: &Tools, name: &str, new: bool, head: &str) -> Result<String> {
    ensure!(
        !name.starts_with(['-', '@']) && !name.contains(['\r', '\n', '\0']) && !name.is_empty(),
        "Use a literal branch name"
    );
    if new {
        ensure!(
            !name.eq_ignore_ascii_case("main"),
            "Create a topic branch, not main"
        );
    }
    let data = status(tool)?;
    ensure!(data.oid == head, "HEAD changed. Refresh first.");
    ensure!(
        data.count == 0,
        "Commit or stash your changes first. Fleet never discards a working tree."
    );
    tool.git(&["check-ref-format", &format!("refs/heads/{name}")])?;
    if new {
        tool.git(&["switch", "--no-guess", "-c", name])?;
    } else {
        tool.git(&[
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{name}"),
        ])?;
        tool.git(&["switch", "--no-guess", name])?;
    }
    ensure!(
        status(tool)?.branch == name,
        "Branch changed during checkout. Refresh the workspace."
    );
    Ok(format!("Now on {name}"))
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BuildTask {
    CargoCheck,
    CargoTest,
    CargoBuild,
    Clippy,
    DotnetBuild,
    DotnetTest,
    GoBuild,
    GoTest,
    NodeBuild,
    NodeTest,
}

impl BuildTask {
    fn detect(root: &Path) -> Vec<Self> {
        let mut result = vec![];
        if root.join("Cargo.toml").is_file() {
            result.extend([
                Self::CargoCheck,
                Self::CargoTest,
                Self::CargoBuild,
                Self::Clippy,
            ]);
        }
        if root.join("go.mod").is_file() {
            result.extend([Self::GoBuild, Self::GoTest]);
        }
        if fs::read_dir(root).is_ok_and(|list| {
            list.flatten().any(|f| {
                matches!(
                    f.path().extension().and_then(|s| s.to_str()),
                    Some("sln" | "slnx" | "csproj" | "fsproj")
                )
            })
        }) {
            result.extend([Self::DotnetBuild, Self::DotnetTest]);
        }
        let pkg = root.join("package.json");
        if pkg.metadata().is_ok_and(|m| m.len() < 4 << 20)
            && let Ok(bytes) = fs::read(pkg)
            && let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes)
        {
            for (key, b) in [("build", Self::NodeBuild), ("test", Self::NodeTest)] {
                if value["scripts"][key].is_string() {
                    result.push(b);
                }
            }
        }
        result
    }
    fn args(self) -> (&'static str, &'static [&'static str]) {
        match self {
            Self::CargoCheck => ("cargo.exe", &["check", "--locked", "--all-targets"]),
            Self::CargoTest => ("cargo.exe", &["test", "--locked"]),
            Self::CargoBuild => ("cargo.exe", &["build", "--locked", "--release"]),
            Self::Clippy => (
                "cargo.exe",
                &[
                    "clippy",
                    "--locked",
                    "--all-targets",
                    "--",
                    "-D",
                    "warnings",
                ],
            ),
            Self::DotnetBuild => ("dotnet.exe", &["build", "--configuration", "Release"]),
            Self::DotnetTest => ("dotnet.exe", &["test", "--configuration", "Release"]),
            Self::GoBuild => ("go.exe", &["build", "./..."]),
            Self::GoTest => ("go.exe", &["test", "./..."]),
            Self::NodeBuild => ("npm", &["run", "build"]),
            Self::NodeTest => ("npm", &["test"]),
        }
    }
    pub fn label(self) -> String {
        let (exe, args) = self.args();
        format!("{} {}", exe.trim_end_matches(".exe"), args.join(" "))
    }
    pub fn execute(self, tool: &Tools, head: &str) -> Result<String> {
        ensure!(
            status(tool)?.oid == head,
            "HEAD changed. Review and start a new build."
        );
        ensure!(
            Self::detect(tool.dir).contains(&self),
            "Project no longer supports this task"
        );
        let (exe, args) = self.args();
        let bytes = if exe == "npm" {
            let npm = locate("node.exe")?
                .with_file_name("node_modules")
                .join("npm")
                .join("bin")
                .join("npm-cli.js");
            if !npm.is_file() {
                bail!("Install npm alongside Node.js")
            }
            let mut argv = vec![npm.to_str().context("Invalid Node.js path")?];
            argv.extend(args);
            tool.run("node.exe", &argv, true)?
        } else {
            tool.run(exe, args, true)?
        };
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}
