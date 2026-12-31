use anyhow::{Context, Result, bail, ensure};
use std::{
    env, fs,
    io::{self, Read, Seek, SeekFrom},
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::System::{
    JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    },
    Threading::CREATE_NO_WINDOW,
};

pub fn locate(name: &str) -> Result<PathBuf> {
    env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .filter(|p| p.is_absolute())
        .map(|p| p.join(name))
        .find(|file| file.is_file())
        .with_context(|| {
            format!("Install {name} and add its directory to PATH, then restart Fleet")
        })
}

fn process_group(child: &Child) -> io::Result<OwnedHandle> {
    // Closing this job also cancels any compiler or test processes spawned by the tool.
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        let guard = OwnedHandle::from_raw_handle(job);
        let mut limit = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limit.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const limit).cast(),
            size_of_val(&limit) as u32,
        ) == 0
            || AssignProcessToJobObject(job, child.as_raw_handle()) == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(guard)
    }
}

pub struct Tools<'a> {
    pub dir: &'a Path,
    pub stop: &'a AtomicBool,
}

fn read_tail(mut log: fs::File, limit: u64, tail: bool) -> Result<Vec<u8>> {
    let length = log.metadata()?.len();
    ensure!(
        tail || length <= limit,
        "Tool produced too much output. Narrow the selection."
    );
    let mut bytes = Vec::new();
    if length > limit {
        bytes.extend_from_slice(b"[earlier output omitted]\n");
    }
    log.seek(SeekFrom::Start(length.saturating_sub(limit)))?;
    log.take(limit).read_to_end(&mut bytes)?;
    Ok(bytes)
}

impl Tools<'_> {
    pub fn check(&self) -> Result<()> {
        ensure!(!self.stop.load(Ordering::Relaxed), "Stopped by user");
        Ok(())
    }
    pub fn git(&self, args: &[&str]) -> Result<Vec<u8>> {
        let mut fixed = vec![
            "--no-pager",
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "color.ui=false",
            "-c",
            "core.quotePath=false",
        ];
        fixed.extend(args);
        self.run("git.exe", &fixed, false)
    }
    pub fn git_text(&self, args: &[&str]) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.git(args)?).trim_end().into())
    }
    pub fn gh(&self, args: &[&str]) -> Result<String> {
        Ok(String::from_utf8(self.run("gh.exe", args, false)?)?)
    }
    pub fn run(&self, name: &str, args: &[&str], build: bool) -> Result<Vec<u8>> {
        self.check()?;
        let mut cmd = Command::new(locate(name)?);
        cmd.current_dir(self.dir)
            .args(args)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "never")
            .env("GH_PROMPT_DISABLED", "1")
            .env("GH_HOST", "github.com")
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .env("GH_PAGER", "cat")
            .env("NO_COLOR", "1")
            .env("CARGO_TERM_COLOR", "never")
            .env("DOTNET_NOLOGO", "1")
            .env("DOTNET_CLI_TELEMETRY_OPTOUT", "1");
        for key in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GH_REPO"] {
            cmd.env_remove(key);
        }
        let stdout = tempfile::tempfile()?;
        let stderr = if build {
            stdout.try_clone()?
        } else {
            tempfile::tempfile()?
        };
        cmd.stdout(stdout.try_clone()?).stderr(stderr.try_clone()?);
        let mut child = cmd
            .spawn()
            .with_context(|| format!("Could not start {name}"))?;
        let group = match process_group(&child) {
            Ok(h) => h,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e).context("Cannot isolate the tool process");
            }
        };
        let clock = Instant::now();
        let timeout = Duration::from_secs(if build { 3600 } else { 120 });
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if self.check().is_err()
                || clock.elapsed() > timeout
                || stdout.metadata()?.len() + stderr.metadata()?.len() > (256 << 20)
            {
                drop(group);
                let _ = child.wait();
                self.check()?;
                bail!("{name} exceeded its time or output limit");
            }
            thread::sleep(Duration::from_millis(if build { 100 } else { 20 }));
        };
        drop(group);
        if !status.success() {
            let output = read_tail(stderr, if build { 96 << 10 } else { 4096 }, true)?;
            let text = String::from_utf8_lossy(&output);
            let filtered = if build {
                text.into_owned()
            } else {
                redact_locations(&text)
            };
            bail!("{} ({})\n{}", name, status, filtered.trim());
        }
        read_tail(stdout, if build { 96 << 10 } else { 16 << 20 }, build)
    }
}

fn redact_locations(text: &str) -> String {
    text.lines()
        .map(|line| {
            if line.contains("://") && line.contains('@') {
                "[remote URL omitted]"
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}
