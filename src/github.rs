use crate::{
    repo::{remote, status},
    tools::Tools,
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;

#[derive(Clone, Deserialize)]
pub struct Run {
    pub id: u64,
    pub name: String,
    pub event: String,
    pub branch: String,
    pub path: String,
    pub state: String,
    pub created: String,
}

impl Run {
    pub fn can_retry(&self) -> bool {
        self.event == "pull_request"
            && matches!(self.state.as_str(), "failure" | "timed_out" | "cancelled")
            && matches!(
                self.path.as_str(),
                ".github/workflows/windows.yml"
                    | ".github/workflows/ci.yml"
                    | ".github/workflows/test.yml"
                    | ".github/workflows/ci.yaml"
                    | ".github/workflows/test.yaml"
            )
    }
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Review {
    pub number: u64,
    pub title: String,
    pub head_ref_name: String,
    pub base_ref_name: String,
    pub is_draft: bool,
    pub review_decision: Option<String>,
}

#[derive(Clone, Deserialize)]
pub struct Release {
    pub tag: String,
    pub url: String,
    pub title: String,
    pub draft: bool,
    pub prerelease: bool,
    pub date: String,
    pub files: Vec<String>,
}

#[derive(Default, Clone)]
pub struct Cloud {
    pub slug: String,
    pub runs: Vec<Run>,
    pub reviews: Vec<Review>,
    pub releases: Vec<Release>,
    pub errors: Vec<String>,
    pub at: i64,
}

fn require_remote(tool: &Tools, slug: &str) -> Result<()> {
    ensure!(
        remote(tool)? == slug,
        "Origin changed. Refresh the repository first."
    );
    Ok(())
}

const RUN_FIELDS: &str = r#"{id,name:(.name//.display_title//"Workflow"),event,branch:(.head_branch//"detached"),path:(.path//""),state:(.conclusion//.status),created:.created_at}"#;

fn get<T: serde::de::DeserializeOwned>(
    tool: &Tools,
    label: &str,
    args: &[&str],
    errors: &mut Vec<String>,
) -> Vec<T> {
    match tool.gh(args).and_then(|s| Ok(serde_json::from_str(&s)?)) {
        Ok(items) => items,
        Err(e) => {
            errors.push(format!("{label}: {e:#}"));
            Vec::new()
        }
    }
}

pub fn inspect(tool: &Tools, slug: &str) -> Result<Cloud> {
    require_remote(tool, slug)?;
    let mut errors = Vec::new();
    let runs = get(
        tool,
        "Actions",
        &[
            "api",
            &format!("repos/{slug}/actions/runs?per_page=30"),
            "--jq",
            &format!("[.workflow_runs[] | {RUN_FIELDS}]"),
        ],
        &mut errors,
    );
    tool.check()?;
    let reviews = get(
        tool,
        "Pull requests",
        &[
            "pr",
            "list",
            "-R",
            slug,
            "--limit",
            "50",
            "--state",
            "open",
            "--json",
            "number,title,headRefName,baseRefName,isDraft,reviewDecision",
        ],
        &mut errors,
    );
    tool.check()?;
    let releases = get(
        tool,
        "Releases",
        &[
            "api",
            &format!("repos/{slug}/releases?per_page=25"),
            "--jq",
            r#"[.[]|{tag:.tag_name,url:.html_url,title:(.name//.tag_name),draft,prerelease,date:(.published_at//.created_at),files:[.assets[]|.name]}]"#,
        ],
        &mut errors,
    );
    tool.check()?;
    Ok(Cloud {
        slug: slug.into(),
        runs,
        reviews,
        releases,
        errors,
        at: chrono::Local::now().timestamp(),
    })
}

pub fn retry(tool: &Tools, slug: &str, id: u64) -> Result<String> {
    require_remote(tool, slug)?;
    let path = format!("repos/{slug}/actions/runs/{id}");
    let run: Run = serde_json::from_str(&tool.gh(&["api", &path, "--jq", RUN_FIELDS])?)?;
    ensure!(
        run.id == id && run.can_retry(),
        "Only failed PR checks in Windows, CI or test workflows can be retried"
    );
    tool.gh(&["run", "rerun", &id.to_string(), "--failed", "-R", slug])?;
    Ok(format!("Requested failed jobs for PR run {id}"))
}

pub fn check_tag(tag: &str) -> Result<()> {
    ensure!(
        (2..=80).contains(&tag.len())
            && tag.starts_with('v')
            && tag.as_bytes()[1].is_ascii_digit()
            && tag
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            && !tag.contains("..")
            && !tag.ends_with('.'),
        "Use a version tag such as v1.2.3"
    );
    Ok(())
}

pub fn draft(
    tool: &Tools,
    slug: &str,
    head: &str,
    tag: &str,
    title: &str,
    body: &str,
) -> Result<String> {
    require_remote(tool, slug)?;
    check_tag(tag)?;
    ensure!(
        head.len() == 40 && head.bytes().all(|b| b.is_ascii_hexdigit()),
        "Select a committed revision"
    );
    ensure!(
        !title.trim().is_empty() && title.len() <= 200 && body.len() <= 8000,
        "Enter a short title and up to 8,000 bytes of notes"
    );
    let data = status(tool)?;
    ensure!(
        data.oid == head && data.count == 0,
        "Only a clean unchanged revision can be drafted"
    );
    let published = tool.gh(&[
        "api",
        &format!("repos/{slug}/commits/{head}"),
        "--jq",
        ".sha",
    ])?;
    ensure!(
        published.trim() == head,
        "This revision isn't available on the remote"
    );
    let tags = tool.gh(&[
        "api",
        &format!("repos/{slug}/git/matching-refs/tags/{tag}"),
        "--jq",
        ".[].ref",
    ])?;
    ensure!(
        !tags.lines().any(|r| r == format!("refs/tags/{tag}")),
        "This tag already exists. Choose an unused version."
    );
    let result = tool
        .gh(&[
            "release",
            "create",
            tag,
            "--draft",
            "--target",
            head,
            "-R",
            slug,
            &format!("--title={title}"),
            &format!("--notes={body}"),
        ])
        .context("Could not create a release draft. Existing drafts are never replaced.")?;
    Ok(format!("Draft {tag} for {head}\n{result}"))
}
