using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using System.Text.Json;
using Windows.ApplicationModel.DataTransfer;
using Windows.System;

namespace RustyPreview;

public sealed partial class MainWindow
{
    private sealed record Folder(string Path, string Group, bool Pinned);
    private readonly TextBox search = new() { PlaceholderText = "Find a path, group, branch or origin" };
    private readonly ComboBox filter = new() { Items = { "All folders", "Pinned", "Changed", "Behind", "Conflicts", "Unavailable", "Failed build", "Failed CI" }, SelectedIndex = 0 };
    private readonly ComboBox depth = new();
    private readonly TextBlock counters = Caption("Reading the workspace…");
    private readonly ListView overview = new();
    private readonly ListView candidates = new() { SelectionMode = ListViewSelectionMode.Multiple };
    private readonly StackPanel overviewBar = new() { Spacing = 10 };
    private readonly StackPanel trustBar = new() { Spacing = 10 };
    private readonly StackPanel tree = new() { Spacing = 12 };
    private readonly StackPanel builds = new() { Spacing = 12 };
    private readonly StackPanel github = new() { Spacing = 12 };
    private readonly StackPanel branches = new() { Spacing = 12 };
    private readonly ListView history = new();
    private readonly TextBlock log = new() { IsTextSelectionEnabled = true, TextWrapping = TextWrapping.Wrap, FontFamily = new FontFamily("Consolas") };
    private readonly List<Folder> folders = [];
    private readonly Dictionary<string, JsonElement> snapshots = [], remote = [];
    private readonly Dictionary<string, string> errors = [];
    private readonly Dictionary<string, (string Group, bool Pinned)> drafts = [];
    private readonly List<(StackPanel Panel, TextBlock Status)> indicators = [];
    private string? selected;
    private Task? loading;
    private bool working, stopping, loaded, completingWrite;

    private static TextBlock Note(string text) => new() { Text = text, TextWrapping = TextWrapping.Wrap, IsTextSelectionEnabled = true };
    private static StackPanel Line(params UIElement[] items)
    {
        var line = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8 };
        foreach (var item in items) line.Children.Add(item);
        return line;
    }

    private static Grid Above(FrameworkElement top, FrameworkElement bottom)
    {
        var grid = new Grid { RowSpacing = 12 };
        grid.RowDefinitions.Add(new() { Height = GridLength.Auto });
        grid.RowDefinitions.Add(new());
        grid.Children.Add(top);
        Grid.SetRow(bottom, 1);
        grid.Children.Add(bottom);
        return grid;
    }

    private Grid WithStatus(FrameworkElement body)
    {
        var status = Caption("");
        var stop = ActionButton("Stop", async () =>
        {
            if (!working) return;
            if (completingWrite) { Notify("Wait for the confirmed change to finish."); return; }
            stopping = true;
            Status("Stopping pending work. An active fetch will finish…");
            await CallAsync(new { op = "cancel" });
        });
        var panel = new StackPanel { Visibility = Visibility.Collapsed, Children =
        {
            Row(new ProgressRing { IsActive = true, Width = 22, Height = 22 }, status,
                Line(ActionButton("Activity", () => Navigate(4)), stop))
        }};
        indicators.Add((panel, status));
        return Above(panel, body);
    }

    private void BuildPages()
    {
        CanClosePreviewAsync = async () =>
        {
            if (working)
            {
                Notify("Stop the active job or wait for it to finish before closing Fleet.");
                return false;
            }
            return (drafts.Count == 0 && branchNames.Count == 0 && releaseDrafts.Count == 0 && buildPlan.Count == 0 &&
                candidates.SelectedItems.Count == 0 && !SettingsDirty)
                || await ConfirmAsync("Discard unsaved work?",
                    "Unconfirmed folder selections, workspace edits, branch names, draft notes, settings and unsubmitted build choices will be lost. No task will start.", "Discard");
        };
        ReceivePathsAsync = ReceiveFoldersAsync;
        Root.AllowDrop = true;
        Root.DragOver += (_, args) =>
        {
            if (!working && args.DataView.Contains(StandardDataFormats.StorageItems)) args.AcceptedOperation = DataPackageOperation.Copy;
        };
        Root.Drop += async (_, args) =>
        {
            if (working || !args.DataView.Contains(StandardDataFormats.StorageItems)) return;
            var deferral = args.GetDeferral();
            try
            {
                await GuardAsync(async () =>
                {
                    var items = await args.DataView.GetStorageItemsAsync();
                    if (items.Count is < 1 or > 64) throw new InvalidOperationException("Choose up to 64 local folders.");
                    await ReceiveFoldersAsync(items.Select(i => i.Path).ToArray());
                });
            }
            finally { deferral.Complete(); }
        };
        AddAccelerator(VirtualKey.F5, VirtualKeyModifiers.None,
            async () => await GuardAsync(() => RunAsync("Refreshing local status…", RefreshAllAsync)));
        AddAccelerator(VirtualKey.F, VirtualKeyModifiers.Control, () =>
        {
            GoTo(0);
            search.Focus(FocusState.Keyboard);
            search.SelectAll();
        });
        for (int n = 0; n <= 8; n++) depth.Items.Add($"Depth {n}");
        depth.SelectedIndex = 2;
        AutomationProperties.SetName(depth, "Folder discovery depth");
        AutomationProperties.SetName(search, "Search repositories");
        AutomationProperties.SetName(filter, "Filter local status");
        AutomationProperties.SetName(overview, "Trusted repositories");
        AutomationProperties.SetName(candidates, "Choose repositories to trust");
        search.TextChanged += (_, _) => ShowOverview();
        filter.SelectionChanged += (_, _) => ShowOverview();
        overview.SelectionChanged += (_, _) =>
        {
            if (overview.SelectedItem is not ListViewItem { Tag: Folder folder }) return;
            selected = folder.Path;
            GoTo(1);
        };
        overviewBar.Children.Add(Row(filter, search, ActionButton("Options", () => Navigate(6))));
        overviewBar.Children.Add(counters);
        overviewBar.Children.Add(Line(
            ActionButton("Fetch visible…", () => RunAsync("Review visible origins", () => RemoteAsync(VisiblePaths(), false))),
            ActionButton("Check GitHub for visible…", () => RunAsync("Review GitHub origins", () => RemoteAsync(VisiblePaths(), true)))));
        trustBar.Children.Add(Heading("Review discovered worktrees"));
        trustBar.Children.Add(Note("Only select repositories you trust. Git may run project-specific filters. No Git command has run during discovery."));
        trustBar.Children.Add(Line(
            ActionButton("Trust selected", () => RunAsync("Saving workspace…", TrustAsync), true),
            ActionButton("Select all", () => { candidates.SelectAll(); return Task.CompletedTask; }),
            ActionButton("Cancel", () => RunAsync("Leaving folder review…", async () =>
            {
                await CallAsync(new { op = "discardDiscovery" });
                ShowDiscovery(false);
            }))));
        ShowDiscovery(false);
        var bar = new StackPanel { Children = { overviewBar, trustBar } };
        var rows = new Grid { Children = { overview, candidates } };
        AddPage("Repositories", "\uE8B7", WithStatus(Above(bar, rows)), LoadAsync,
            Line(ActionButton("Refresh all", () => RunAsync("Refreshing local status…", RefreshAllAsync)),
                ActionButton("Add folder", () => RunAsync("Choose a folder…", DiscoverAsync), true)));

        AddPage("Worktree", "\uE8AB", WithStatus(new ScrollViewer { Content = tree }), ShowRepositoryAsync,
            ActionButton("Refresh local", () => RunAsync("Reading local Git status…", RefreshOneAsync)));
        AddPage("Builds", "\uE943", WithStatus(new ScrollViewer { Content = builds }), ShowRepositoryAsync,
            ActionButton("Choose repository", ChooseAsync));
        AddPage("GitHub", "\uE753", WithStatus(new ScrollViewer { Content = github }), ShowRepositoryAsync,
            ActionButton("Choose repository", ChooseAsync));

        AutomationProperties.SetName(history, "Session reports");
        history.MaxHeight = 154;
        history.SelectionChanged += (_, _) =>
        {
            log.Text = (history.SelectedItem as ListViewItem)?.Tag as string ?? "Open a commit or run a detected build task. Reports stay in this session.";
        };
        log.Text = "Select a commit in Worktree or run a build to inspect its output.";
        AddPage("Activity", "\uE9D9", WithStatus(new ScrollViewer { Content = new StackPanel { Spacing = 10,
            Children = { queue, history, Card(log) } } }),
            commands: Line(ActionButton("Copy output", () => CopyAsync(log.Text)), ActionButton("Clear reports", () =>
            {
                history.Items.Clear();
                log.Text = "Session reports cleared.";
                return Task.CompletedTask;
            })));
        AddPage("Branches", "\uE8AB", WithStatus(new ScrollViewer { Content = branches }), ShowRepositoryAsync,
            ActionButton("Refresh local", () => RunAsync("Reading worktree…", RefreshOneAsync)));
        BuildSettings();
    }

    private Task ChooseAsync() { GoTo(0); return Task.CompletedTask; }
    private Task Navigate(int page) { GoTo(page); return Task.CompletedTask; }

    private Task CopyAsync(string value)
    {
        var data = new DataPackage();
        data.SetText(value);
        if (!Clipboard.SetContentWithOptions(data, new ClipboardContentOptions { IsAllowedInHistory = false, IsRoamable = false }))
            throw new InvalidOperationException("Clipboard unavailable.");
        Notify("Copied locally.");
        return Task.CompletedTask;
    }

    private void Status(string text)
    {
        foreach (var item in indicators)
        {
            item.Panel.Visibility = ShowIf(working);
            item.Status.Text = text;
        }
    }

    private async Task RunAsync(string label, Func<Task> work)
    {
        if (working) { Notify("Wait for the active job or stop it first."); return; }
        working = true;
        stopping = false;
        Status(label);
        try { await work(); }
        catch (PreviewException ex) when (stopping && !ex.Disconnected) { Notify("Stopped."); }
        finally
        {
            working = false;
            Status("");
            if (stopping) ShowOverview();
        }
    }

    private async Task<JsonElement> JobAsync(object request)
    {
        var reply = await CallAsync(request);
        while (!reply.GetProperty("done").GetBoolean())
        {
            await Task.Delay(150);
            reply = await CallAsync(new { op = "poll" });
        }
        return reply.GetProperty("value");
    }

    private async Task LoadAsync()
    {
        if (!loaded)
        {
            loading ??= LoadWorkspaceAsync();
            try { await loading; }
            finally { loading = null; }
        }
        ShowOverview();
    }

    private async Task LoadWorkspaceAsync()
    {
        Workspace(await CallAsync(new { op = "list" }));
        ApplySettings(await CallAsync(new { op = "settings" }));
        loaded = true;
        if (savedMinutes > 0 && folders.Count > 0 && !working && !hostReceivingInputs)
            await RunAsync("Refreshing trusted local worktrees…", RefreshAllAsync);
    }

    private void Workspace(JsonElement rows)
    {
        folders.Clear();
        foreach (var row in rows.EnumerateArray())
            folders.Add(new Folder(row.GetProperty("path").ToString(), row.GetProperty("group").ToString(),
                row.GetProperty("pinned").GetBoolean()));
        if (!folders.Any(f => f.Path == selected)) selected = folders.FirstOrDefault()?.Path;
        ShowOverview();
    }

    private void ShowDiscovery(bool visible)
    {
        overviewBar.Visibility = overview.Visibility = ShowIf(!visible);
        trustBar.Visibility = candidates.Visibility = ShowIf(visible);
        if (!visible) candidates.Items.Clear();
    }

    private async Task DiscoverAsync()
    {
        if (candidates.Items.Count != 0) throw new InvalidOperationException("Finish reviewing the current folders first.");
        var path = await OpenFolderAsync();
        if (path == null || stopping) return;
        await DiscoverFoldersAsync([path]);
    }

    private async Task ReceiveFoldersAsync(string[] paths)
    {
        if (working || candidates.Items.Count != 0)
            throw new InvalidOperationException("Finish the active work or folder review first. Nothing has been added.");
        await RunAsync("Checking the selected folders…", () => DiscoverFoldersAsync(paths));
    }

    private async Task DiscoverFoldersAsync(string[] paths)
    {
        await LoadAsync();
        Status($"Discovering under {paths.Length} folders   ·   Depth {savedDepth}");
        var found = await JobAsync(new { op = "discover", paths, depth = savedDepth });
        if (stopping) return;
        candidates.Items.Clear();
        foreach (var item in found.EnumerateArray())
        {
            var candidate = item.ToString();
            if (!folders.Any(f => string.Equals(f.Path, candidate, StringComparison.OrdinalIgnoreCase)))
                candidates.Items.Add(new ListViewItem { Content = Note(candidate), Tag = candidate });
        }
        ShowDiscovery(candidates.Items.Count > 0);
        if (hostIndex != 0) GoTo(0);
        if (candidates.Items.Count == 0) Notify("All discovered folders are already in your workspace.");
    }

    private async Task TrustAsync()
    {
        var paths = candidates.SelectedItems.Cast<ListViewItem>().Select(i => (string)i.Tag).ToArray();
        if (paths.Length == 0) { Notify("Select at least one repository."); return; }
        if (!await ConfirmAsync($"Trust {paths.Length} working folders?",
            "Fleet will remember these folders in its preview workspace and read their local status. Git filters can execute project code. Only trust folders you recognize.", "Trust folders")) return;
        Workspace(await CallAsync(new { op = "trust", paths, approved = true }));
        ShowDiscovery(false);
        selected = paths[0];
        await RefreshAsync(paths);
    }

    private void ShowOverview()
    {
        overview.Items.Clear();
        var query = search.Text.Trim();
        foreach (var folder in folders.OrderByDescending(f => f.Pinned).ThenBy(f => f.Group).ThenBy(f => f.Path))
        {
            var path = folder.Path;
            var hasData = snapshots.TryGetValue(path, out var data);
            var branch = hasData ? data.GetProperty("branch").ToString() : "";
            var origin = hasData ? data.GetProperty("slug").ToString() : "";
            int count = hasData ? data.GetProperty("count").GetInt32() : 0;
            int conflicts = hasData ? data.GetProperty("conflicts").GetInt32() : 0;
            int behind = hasData ? data.GetProperty("behind").GetInt32() : 0;
            int ahead = hasData ? data.GetProperty("ahead").GetInt32() : 0;
            string ci = "";
            if (remote.TryGetValue(path, out var originData))
            {
                var runs = originData.GetProperty("runs");
                ci = runs.GetArrayLength() > 0 ? runs[0].GetProperty("state").ToString()
                    : originData.GetProperty("errors").GetArrayLength() > 0 ? "Unavailable" : "No runs";
            }
            bool built = lastBuild.TryGetValue(path, out var task);
            bool unavailable = errors.ContainsKey(path);
            if (!$"{path} {folder.Group} {branch} {origin}".Contains(query, StringComparison.OrdinalIgnoreCase)) continue;
            if (filter.SelectedIndex switch
                { 1 => !folder.Pinned, 2 => count == 0, 3 => behind == 0, 4 => conflicts == 0, 5 => !unavailable,
                    6 => !built || task.Passed, 7 => ci is not ("failure" or "timed_out"), _ => false }) continue;
            var state = unavailable ? "Unavailable" : !hasData ? "Not checked" :
                conflicts > 0 ? $"{conflicts} conflicts" : count > 0 ? $"{count} changed" : "Clean";
            var text = new StackPanel { Spacing = 3, Children =
            {
                Label(Path.GetFileName(path) + (folder.Group.Length == 0 ? "" : $"  ·  {folder.Group}") +
                    (drafts.ContainsKey(path) ? "  ·  Unsaved" : "")),
                Caption(path), Caption($"{branch}  {origin}")
            }};
            var status = new StackPanel { Children = { Label(state),
                Caption(hasData && data.GetProperty("upstream").ToString().Length > 0 ? $"{ahead} ahead   ·   {behind} behind" : "No tracking data") } };
            if (built || ci.Length > 0) status.Children.Add(Caption(string.Join("   ·   ", new[]
                { built ? task.Passed ? "Build passed" : "Build failed" : "", ci.Length > 0 ? $"CI {ci}" : "" }.Where(s => s.Length != 0))));
            var item = new ListViewItem
            {
                Tag = folder, Content = Row(new FontIcon { Glyph = folder.Pinned ? "\uE718" : "\uE8B7" }, text, status),
                HorizontalContentAlignment = HorizontalAlignment.Stretch, Padding = new(12, 9, 12, 9)
            };
            AutomationProperties.SetName(item, $"{path}, {branch}, {state}");
            ToolTipService.SetToolTip(item, errors.GetValueOrDefault(path) ??
                (hasData ? $"Local status checked {LocalTime(data)}\n{path}" : path));
            overview.Items.Add(item);
        }
        var changes = snapshots.Values.Count(s => s.GetProperty("count").GetInt32() > 0);
        var behindCount = snapshots.Values.Count(s => s.GetProperty("behind").GetInt32() > 0);
        var conflictCount = snapshots.Values.Count(s => s.GetProperty("conflicts").GetInt32() > 0);
        counters.Text = folders.Count == 0 ? "Drop repositories or parent folders. Options controls discovery depth; 0 checks only the selected folders." :
            $"{overview.Items.Count} shown  ·  {folders.Count} trusted  ·  {snapshots.Count} checked  ·  {changes} changed  ·  {behindCount} behind  ·  {conflictCount} conflicts";
    }

    private Task RefreshAllAsync() => RefreshAsync(folders.Select(f => f.Path).ToArray());
    private Task RefreshOneAsync() => selected == null ? ChooseAsync() : RefreshAsync([selected]);

    private Task RefreshAsync(string[] paths) => BatchAsync(paths.Select(path => new FleetTask("inspect", path)).ToArray());

    private async Task ShowRepositoryAsync()
    {
        await LoadAsync();
        RenderSelection();
        if (!working && selected != null && !snapshots.ContainsKey(selected) && !errors.ContainsKey(selected))
            await RunAsync("Reading worktree…", RefreshOneAsync);
    }

    private void RenderSelection()
    {
        var folder = folders.FirstOrDefault(f => f.Path == selected);
        foreach (var panel in new[] { tree, builds, github, branches })
        {
            panel.Children.Clear();
            if (folder == null)
                panel.Children.Add(Card(ActionButton("Add or choose a repository", ChooseAsync, true)));
            else panel.Children.Add(RepositorySelector(folder));
        }
        if (folder == null) return;
        var path = folder.Path;
        var draft = drafts.GetValueOrDefault(path, (folder.Group, folder.Pinned));
        var group = new TextBox { Text = draft.Group, PlaceholderText = "Group", MaxLength = 48 };
        AutomationProperties.SetName(group, "Repository group");
        var pinned = new CheckBox { Content = "Pinned", IsChecked = draft.Pinned };
        var save = ActionButton("Save", () => RunAsync("Saving…", async () =>
        {
            if (!drafts.TryGetValue(path, out var pending)) return;
            var saved = await CallAsync(new { op = "edit", path, group = pending.Group, pinned = pending.Pinned });
            if (drafts.TryGetValue(path, out var latest) && latest == pending) drafts.Remove(path);
            Workspace(saved);
            RenderSelection();
        }));
        void TrackDraft()
        {
            var edit = (group.Text, pinned.IsChecked == true);
            if (edit == (folder.Group, folder.Pinned)) drafts.Remove(path);
            else drafts[path] = edit;
            save.IsEnabled = drafts.ContainsKey(path);
        }
        save.IsEnabled = drafts.ContainsKey(path);
        group.TextChanged += (_, _) => TrackDraft();
        pinned.Checked += (_, _) => TrackDraft();
        pinned.Unchecked += (_, _) => TrackDraft();
        var forget = ActionButton("Forget", () => RunAsync("Removing from Fleet…", async () =>
        {
            if (!await ConfirmAsync("Forget this folder?", $"{path}\n\nRemove its entry, unsaved drafts and pending build choices from Fleet. Files and Git history are not changed.", "Forget")) return;
            var remaining = await CallAsync(new { op = "forget", path });
            drafts.Remove(path);
            snapshots.Remove(path);
            errors.Remove(path);
            remote.Remove(path);
            branchNames.Remove(path);
            releaseDrafts.Remove(path);
            lastBuild.Remove(path);
            buildPlan.RemoveAll(task => task.path == path);
            Workspace(remaining);
            GoTo(0);
        }));
        tree.Children.Add(Row(pinned, group, Line(save, forget)));
        if (!snapshots.TryGetValue(path, out var snapshot))
        {
            foreach (var panel in new[] { tree, builds, github, branches })
                panel.Children.Add(Card(Note(errors.GetValueOrDefault(path) ?? "Use Refresh local in Worktree to load repository details.")));
            if (buildPlan.Count > 0) ShowBuildPlan();
            return;
        }
        var tracked = snapshot.GetProperty("upstream").ToString();
        var oid = snapshot.GetProperty("oid").ToString();
        var branch = snapshot.GetProperty("branch").ToString();
        var stats = tracked.Length == 0 ? "No upstream set" :
            $"{tracked}  ·  {snapshot.GetProperty("ahead")} ahead  ·  {snapshot.GetProperty("behind")} behind (local refs)";
        tree.Children.Add(Card(new StackPanel { Spacing = 8, Children = { Heading(branch), Note(stats), Note(oid),
            Caption($"Local status   ·   {LocalTime(snapshot)}"), Line(
                ActionButton("Fetch origin…", () => RunAsync("Review origin", () => RemoteAsync([path], false))),
                ActionButton("Branches", () => Navigate(5)), ActionButton("Builds", () => Navigate(2)),
                ActionButton("GitHub", () => Navigate(3))) } }));
        if (snapshot.GetProperty("slug").GetString() is string slug)
            tree.Children.Add(OpenLink(slug, $"https://github.com/{slug}"));
        var changes = snapshot.GetProperty("files").EnumerateArray().ToArray();
        tree.Children.Add(Heading($"Working changes  ·  {snapshot.GetProperty("count")}  ·  {snapshot.GetProperty("conflicts")} conflicts"));
        if (changes.Length == 0) tree.Children.Add(Caption("Clean worktree"));
        else
        {
            tree.Children.Add(Caption("Index / worktree  ·  ?? untracked  ·  U unresolved  ·  First 2,000 paths"));
            var files = new ListView { MaxHeight = 260, IsItemClickEnabled = true,
                ItemsSource = changes.Select(f => $"{f[0]}   {f[1]}").ToArray() };
            AutomationProperties.SetName(files, "Changed files");
            files.ItemClick += async (_, args) =>
            {
                int index = files.Items.IndexOf(args.ClickedItem);
                if (index >= 0) await GuardAsync(() => CopyAsync(changes[index][1].ToString()));
            };
            var copy = ActionButton("Copy relative path", async () =>
            {
                if (files.SelectedIndex >= 0) await CopyAsync(changes[files.SelectedIndex][1].ToString());
            });
            files.SelectedIndex = 0;
            tree.Children.Add(Card(new StackPanel { Spacing = 8, Children = { files, copy } }));
        }
        ShowBranches(path, snapshot);
        tree.Children.Add(Heading("Recent commits"));
        if (snapshot.GetProperty("commits").GetArrayLength() == 0)
            tree.Children.Add(Caption("No commits yet."));
        foreach (var commit in snapshot.GetProperty("commits").EnumerateArray())
        {
            var hash = commit[0].ToString();
            var action = ActionButton("Inspect", () => RunAsync("Reading commit…", () =>
                ReportAsync(path, hash[..Math.Min(10, hash.Length)], new { op = "commit", path, oid = hash })));
            tree.Children.Add(Row(new FontIcon { Glyph = "\uE8AB", FontSize = 15 },
                new StackPanel { Children = { Label(commit[2].ToString()), Caption($"{hash[..Math.Min(10, hash.Length)]}   ·   {commit[1]}") } }, action));
        }
        ShowBuilds(path, snapshot, oid);
        ShowGitHub(path, snapshot);
    }

    private void ShowBuilds(string path, JsonElement snapshot, string oid)
    {
        builds.Children.Add(Note("Tasks use the working files, including local edits. Each run asks for approval. Output stays in Activity for this session."));
        if (lastBuild.TryGetValue(path, out var prior)) builds.Children.Add(Label($"Last task: {prior.Task}   ·   {(prior.Passed ? "Passed" : "Failed")}"));
        var tasks = snapshot.GetProperty("builds");
        if (tasks.GetArrayLength() == 0) builds.Children.Add(Card(Note("No Cargo, .NET, Go or npm build tasks detected at the repository root.")));
        foreach (var task in tasks.EnumerateArray().Select(t => t.ToString()))
        {
            var proposed = new FleetTask("build", path, oid, task);
            var run = ActionButton("Run…", () => RunAsync($"Review {task}", () => ReviewBuildsAsync([proposed])), true);
            var add = ActionButton("Add to plan", () =>
            {
                if (working) { Notify("Wait for active work to finish."); return Task.CompletedTask; }
                if (buildPlan.Count >= 500) { Notify("Review up to 500 tasks in one plan."); return Task.CompletedTask; }
                buildPlan.RemoveAll(item => item.path == path && item.task == task);
                buildPlan.Add(proposed);
                RenderSelection();
                return Task.CompletedTask;
            });
            AutomationProperties.SetName(run, $"Run {task}");
            AutomationProperties.SetName(add, $"Add {task} to plan");
            builds.Children.Add(Card(Row(new FontIcon { Glyph = "\uE943" }, Note(task), Line(add, run))));
        }
        ShowBuildPlan();
        builds.Children.Add(ActionButton("Show activity", () => Navigate(4)));
    }

    private async Task ReportAsync(string path, string title, object request)
    {
        string output, state;
        try { output = (await JobAsync(request)).ToString(); state = "Completed"; }
        catch (PreviewException error) when (!error.Disconnected)
        {
            output = error.Message;
            state = stopping ? "Stopped" : "Failed";
        }
        AddReport(path, title, state, output);
        GoTo(4);
    }

    private void AddReport(string path, string title, string state, string output)
    {
        var label = $"{DateTime.Now:t}  ·  {Path.GetFileName(path)}  ·  {title}  ·  {state}";
        if (history.Items.Count >= 160) history.Items.RemoveAt(history.Items.Count - 1);
        history.Items.Insert(0, new ListViewItem { Content = label, Tag = $"{path}\n{title}\n\n{output}" });
        history.SelectedIndex = 0;
    }

    private void ShowGitHub(string path, JsonElement snapshot)
    {
        var slug = snapshot.GetProperty("slug").GetString();
        if (slug == null)
        {
            github.Children.Add(Card(Note("This worktree does not have a supported github.com origin.")));
            return;
        }
        github.Children.Add(Card(Row(new FontIcon { Glyph = "\uE753" }, Label(slug),
            ActionButton("Check GitHub", () => RunAsync("Review GitHub origin", () => RemoteAsync([path], true)), true))));
        var address = $"https://github.com/{slug}";
        github.Children.Add(Line(OpenLink("Pull requests", address + "/pulls"), OpenLink("Pipelines", address + "/actions"),
            OpenLink("Releases", address + "/releases")));
        if (!remote.TryGetValue(path, out var cloud))
        {
            github.Children.Add(Note("Check GitHub to load pull requests, runs and releases using GitHub CLI. Nothing is posted by a check."));
            return;
        }
        github.Children.Add(Caption($"Last checked   ·   {LocalTime(cloud)}"));
        foreach (var error in cloud.GetProperty("errors").EnumerateArray()) github.Children.Add(Note(error.ToString()));
        var feeds = new ComboBox { Items = { "Pull requests", "Pipelines", "Releases" }, SelectedIndex = selectedFeed };
        AutomationProperties.SetName(feeds, "GitHub activity");
        feeds.SelectionChanged += (_, _) =>
        {
            if (feeds.SelectedIndex < 0) return;
            selectedFeed = feeds.SelectedIndex;
            RenderSelection();
        };
        var category = selectedFeed switch { 0 => "reviews", 1 => "runs", _ => "releases" };
        var items = cloud.GetProperty(category);
        github.Children.Add(Line(feeds, Caption($"{items.GetArrayLength()} items")));
        if (selectedFeed == 2) ShowReleaseDraft(path, slug, snapshot, cloud);
        if (items.GetArrayLength() == 0 && cloud.GetProperty("complete").GetBoolean())
            github.Children.Add(Caption($"No {feeds.SelectedItem.ToString()?.ToLowerInvariant()} found."));
        foreach (var item in items.EnumerateArray())
        {
            string Field(string name) => item.GetProperty(name).ToString();
            string ReviewStatus() => item.GetProperty("draft").GetBoolean() ? "Draft" :
                Field("decision") is { Length: > 0 } decision ? decision : "No review decision";
            var description = category switch
            {
                "reviews" => $"#{Field("number")}  {Field("title")}\n{Field("source")} → {Field("target")}  ·  {ReviewStatus()}",
                "runs" => $"{Field("name")}  ·  {Field("state")}\n{Field("branch")}  ·  {Field("event")}  ·  {Field("created")}",
                _ => $"{Field("tag")}  ·  {Field("title")}\n{Field("date")}  ·  {item.GetProperty("files").GetArrayLength()} assets" +
                    (item.GetProperty("draft").GetBoolean() ? "  ·  Draft" : item.GetProperty("prerelease").GetBoolean() ? "  ·  Prerelease" : "")
            };
            var link = category switch
            {
                "reviews" => $"{address}/pull/{Field("number")}",
                "runs" => $"{address}/actions/runs/{Field("id")}",
                _ => item.GetProperty("url").GetString() ?? $"{address}/releases"
            };
            var commands = Line(OpenLink("View on GitHub", link));
            var card = new StackPanel { Spacing = 6, Children = { Note(description), commands } };
            if (category == "runs" && item.GetProperty("retry").GetBoolean())
                commands.Children.Add(ActionButton("Retry failed jobs…", () => RetryAsync(path, slug, item)));
            if (category == "releases" && item.GetProperty("files").GetArrayLength() > 0)
            {
                var files = string.Join(Environment.NewLine, item.GetProperty("files").EnumerateArray().Select(f => f.ToString()));
                card.Children.Add(new Expander { Header = "Release assets", Content = Note(files) });
            }
            github.Children.Add(Card(card));
        }
    }
}
