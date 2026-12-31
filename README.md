<p align="center"><img src="docs/images/banner.svg" width="100%" alt="Rusty Fleet: Manage repositories, builds, pipelines and releases"></p>
<h1 align="center"><img src="docs/images/icon.svg" width="40" height="40" align="middle" alt=""> Rusty Fleet</h1>

Manage repositories, builds, pipelines and releases.

## Windows downloads

Choose the download that matches **Settings > System > About > System type**. No GitHub account is required.

| Your PC | Installer | Portable |
| --- | --- | --- |
| Intel or AMD (x64) | [Install x64](https://github.com/rusty-win-tools/Fleet/releases/latest/download/Fleet-windows-x64.msi) | [x64 ZIP](https://github.com/rusty-win-tools/Fleet/releases/latest/download/Fleet-windows-x64.zip) |
| Windows on Arm (ARM64) | [Install ARM64](https://github.com/rusty-win-tools/Fleet/releases/latest/download/Fleet-windows-arm64.msi) | [ARM64 ZIP](https://github.com/rusty-win-tools/Fleet/releases/latest/download/Fleet-windows-arm64.zip) |

- **Installer:** Close the app before updating. Run the MSI, then open **Rusty Fleet** from Start. It installs for your account only. Uninstall in **Settings > Apps** without removing your data or portable copies.
- **Portable:** Extract the ZIP to a folder and run `Fleet.exe`. No setup is required.

Find standalone executables and checksums on the [release page](https://github.com/rusty-win-tools/Fleet/releases).
To verify an MSI, ZIP or EXE, open PowerShell in your download folder and run
`Get-FileHash .\Fleet-windows-x64.msi -Algorithm SHA256`, replacing the filename with yours.
Compare the hash with the entry for that filename in `SHA256SUMS.txt` from the same release.

## Using Fleet

Install **Git for Windows** and put `git.exe` on PATH. Choose **Add folder**
or drop one or more local folders. Fleet finds working repositories and linked
worktrees, skipping junctions, build folders and nested repository contents.
Review the complete list before trusting it. Git may use project-specific
filters. A saved workspace can contain up to 500 repositories.

**Overview** filters by path, group, branch or GitHub origin. Pin a repository
or type a group name on **Worktree**. Click a changed file to copy its relative
path, or a commit to view its metadata and change summary under **Activity**.
Use **F5** to refresh all local statuses. Ahead / behind counts compare with the
local tracking ref; **Fetch origin** or **Fetch visible** updates remote refs
without merging. Automatic refresh is local only and off by default.

**Branches** can switch to a local branch or create a topic at the current
commit. Save or stash changes first. Fleet rechecks the revision and working
tree before switching. It does not commit, push or merge branches.

**Builds** detects Cargo, .NET, Go and npm tasks in the repository root.
Install the corresponding tools and project dependencies first. The current
working files, including local edits, are used. Review the exact task before
running it; build scripts run as you. Configure up to six simultaneous
repositories. Tasks in one folder run serially. **Activity** can remove queued
tasks or cancel a running process tree. It keeps up to 160 session reports,
including the last 96 KiB of each build. Closing Fleet stops local workers.

### GitHub

For a github.com `origin`, install GitHub CLI and run `gh auth login` outside
Fleet. Choose **Check GitHub** in Pull requests, Pipelines or Releases, or
check the visible repositories from Overview. One check reads up to 50 open
PRs, 30 recent runs and 25 releases per origin. Open an item on GitHub for
full history and reviews. Failed PR checks in supported Windows, CI and test
workflows can be retried after confirmation. This can use Actions minutes.

To prepare an unpublished draft, use an unused version, a clean checkout and
a revision already on GitHub. Confirm the repository, commit, title and notes.
Fleet does not publish the draft, replace release assets or submit Store updates.
Cancelling a local worker does not undo requests already accepted by GitHub.

Folder paths, pins, groups and refresh settings are local to
`%LOCALAPPDATA%\Rusty\Fleet\workspace.json`. Git and GitHub CLI use your
existing sign-in. Build output and draft text stay in memory unless you copy
the output or explicitly create a draft. Removing a folder only forgets it.

## Worksets and offline guide

Open **Worksets** from the sidebar or press **Ctrl+Alt+J**. Search page names,
saved worksets and the built-in guide. Press Enter to open the first matching page.
Choose **Build**, add pages in the order you use them, rearrange the steps and
save a named workset. Reopen it under **Saved** and choose a step to go there.
Press **Ctrl+Alt+J** again to pick up at the next step. A step changes the view;
it never automatically runs a command. Up to 24 worksets are stored locally in
`worksets.txt` alongside appearance settings.

To reuse inputs, drop them into the app first. **Attach last drop** adds up to
64 local paths to a draft. Saving records the paths in plain text, not the files
or unsaved changes. Review the list and use **Open inputs in this view** to send
it through the normal drop handler. Existing format and item limits still apply.
Removing a workset never removes source files.

## WinUI 3 preview

The optional WinUI 3 interface uses a local Rust engine. It stores its own settings
and Worksets under `%LOCALAPPDATA%\Rusty\Fleet.WinUI`. The release downloads
still use the original interface; some features and shortcuts differ.

From the repository root, with the .NET 10 SDK, Windows App Runtime 2, stable Rust
for MSVC, Visual C++ tools and the Windows SDK:

```powershell
dotnet build .\winui\RustyFleet.csproj -c Release -r win-x64
cargo test --locked --release --manifest-path .\winui\engine\Cargo.toml
```

Open `RustyFleet.exe` in the build output. Keep `rusty-fleet-engine.exe` and
the other output files beside it. Press **Ctrl+Alt+J** for Worksets and help.

## Build

Use stable Rust with the MSVC toolchain, Visual Studio C++ build tools and the Windows SDK. Run `cargo test --locked` and `cargo clippy --locked --all-targets -- -D warnings`.

For the native static-CRT build, run `.\release.ps1 -Architecture x64` or `.\release.ps1 -Architecture arm64` with the corresponding Rust target and MSVC libraries installed. Run tests on the target architecture when cross-compiling.

### Build the Windows installer

From the repository root in PowerShell 7.3 or later, with the .NET 8 SDK or newer:

```powershell
.\release.ps1 -Architecture x64
.\installer\build.ps1 -Architecture x64
```

Use `arm64` in both commands for Windows on Arm. The installer script restores WiX 5.0.2
in a temporary folder and checks the packaged executable against the ZIP before writing
the MSI to `dist`.
