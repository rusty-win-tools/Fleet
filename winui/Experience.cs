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
    private readonly TextBlock counters = Hint("Reading the workspace…");
    private readonly TextBlock trustCount = Caption("");
    private readonly Border overviewHead = new();
    private readonly ScrollViewer overviewEmpty = new();
    private readonly Border batchTools = new();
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
    private bool working, stopping, loaded, completingWrite, compactOverview;

    private static TextBlock Note(string text) => new() { Text = text, TextWrapping = TextWrapping.Wrap, IsTextSelectionEnabled = true };
    private static TextBlock Hint(string text)
    {
        var hint = Caption(text);
        hint.TextWrapping = TextWrapping.Wrap;
        hint.TextTrimming = TextTrimming.None;
        hint.VerticalAlignment = VerticalAlignment.Center;
        return hint;
    }

    private static StackPanel Stack(params UIElement[] items)
    {
        var panel = new StackPanel { Spacing = 8 };
        foreach (var item in items) panel.Children.Add(item);
        return panel;
    }

    private static StackPanel Detail(string value, string detail)
    {
        var title = RustyUi.Cell(value);
        title.FontWeight = Microsoft.UI.Text.FontWeights.SemiBold;
        var body = Stack(title);
        body.Spacing = 2;
        if (detail.Length != 0) body.Children.Add(RustyUi.Cell(detail, muted: true));
        return body;
    }

    private static ListViewItem Entry(FrameworkElement content, string description)
    {
        var item = new ListViewItem
        {
            Content = content, Style = StyleFor("ResultItem"), HorizontalContentAlignment = HorizontalAlignment.Stretch,
            Padding = new(10, 7, 10, 7), Margin = new(0)
        };
        AutomationProperties.SetName(item, description);
        ToolTipService.SetToolTip(item, description);
        return item;
    }

    private static Border TableHead(Grid columns)
    {
        var head = RustyUi.Inset(columns);
        head.Padding = new(10, 6, 10, 6);
        return head;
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
        var status = Hint("");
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
                RustyUi.Toolbar(ActionButton("Activity", () => Navigate(4)), stop))
        }};
        indicators.Add((panel, status));
        panel.Margin = new(0, 0, 0, 10);
        var content = Above(panel, body);
        content.RowSpacing = 0;
        return content;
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
        ToolTipService.SetToolTip(search, "Search repositories (Ctrl+F)");
        overview.SizeChanged += (_, args) =>
        {
            if (args.NewSize.Width <= 0 || compactOverview == (args.NewSize.Width < 680)) return;
            compactOverview = args.NewSize.Width < 680;
            ShowOverview();
        };
        var visibleActions = RustyUi.Toolbar(
            ActionButton("Fetch visible…", () => RunAsync("Review visible origins", () => RemoteAsync(VisiblePaths(), false))),
            ActionButton("Check GitHub for visible…", () => RunAsync("Review GitHub origins", () => RemoteAsync(VisiblePaths(), true))));
        batchTools.Child = visibleActions;
        overviewBar.Children.Add(Stack(Row(filter, search, ActionButton("Options", () => Navigate(6))),
            Row(new Grid(), counters, batchTools)));
        overviewBar.Children.Add(overviewHead);
        candidates.SelectionChanged += (_, _) => UpdateTrustCount();
        trustBar.Children.Add(Row(Heading("Review discovered worktrees"), new Grid(), trustCount));
        trustBar.Children.Add(Hint("Only select repositories you trust. Git may run project-specific filters. No Git command has run during discovery."));
        trustBar.Children.Add(RustyUi.Toolbar(
            ActionButton("Trust selected", () => RunAsync("Saving workspace…", TrustAsync), true),
            ActionButton("Select all", () => { candidates.SelectAll(); return Task.CompletedTask; }),
            ActionButton("Cancel", () => RunAsync("Leaving folder review…", async () =>
            {
                await CallAsync(new { op = "discardDiscovery" });
                ShowDiscovery(false);
            }))));
        ShowDiscovery(false);
        var bar = new StackPanel { Children = { overviewBar, trustBar } };
        var rows = new Grid { Children = { overview, candidates, overviewEmpty } };
        var workspace = Above(bar, rows);
        workspace.RowSpacing = 4;
        AddPage("Repositories", "\uE8B7", WithStatus(workspace), LoadAsync,
            RustyUi.Toolbar(ActionButton("Refresh all", () => RunAsync("Refreshing local status…", RefreshAllAsync)),
                ActionButton("Add folder", () => RunAsync("Choose a folder…", DiscoverAsync), true)));

        AddPage("Worktree", "\uE8AB", WithStatus(new ScrollViewer { Content = tree }), ShowRepositoryAsync,
            ActionButton("Refresh local", () => RunAsync("Reading local Git status…", RefreshOneAsync)));
        AddPage("Builds", "\uE943", WithStatus(new ScrollViewer { Content = builds }), ShowRepositoryAsync,
            ActionButton("Choose repository", ChooseAsync));
        AddPage("GitHub", "\uE753", WithStatus(new ScrollViewer { Content = github }), ShowRepositoryAsync,
            ActionButton("Choose repository", ChooseAsync));

        AutomationProperties.SetName(history, "Session reports");
        history.SelectionChanged += (_, _) =>
        {
            log.Text = (history.SelectedItem as ListViewItem)?.Tag as string ?? "Open a commit or run a detected build task. Reports stay in this session.";
        };
        log.Text = "Select a commit in Worktree or run a build to inspect its output.";
        var output = new ScrollViewer { Content = log };
        AutomationProperties.SetName(output, "Selected report output");
        history.SelectionChanged += (_, _) => output.ChangeView(null, 0, null);
        var activity = new ScrollViewer { Content = Stack(queue, RustyUi.Pair(
            Card(Stack(Heading("Session reports"), history)), Card(Stack(Heading("Output"), output)), 780, .7)) };
        activity.SizeChanged += (_, args) =>
        {
            output.MaxHeight = Math.Max(260, args.NewSize.Height - 90);
            history.MaxHeight = args.NewSize.Width >= 780 ? output.MaxHeight : 186;
        };
        AddPage("Activity", "\uE9D9", WithStatus(activity),
            commands: RustyUi.Toolbar(ActionButton("Copy output", () => CopyAsync(log.Text)), ActionButton("Clear reports", () =>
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
        overviewEmpty.Visibility = ShowIf(!visible && overview.Items.Count == 0 && loaded);
        if (!visible) candidates.Items.Clear();
        UpdateTrustCount();
    }

    private void UpdateTrustCount() => trustCount.Text = $"{candidates.SelectedItems.Count:N0} of {candidates.Items.Count:N0} selected";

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
            {
                var row = Entry(new TextBlock { Text = candidate, TextWrapping = TextWrapping.Wrap }, candidate);
                row.Tag = candidate;
                candidates.Items.Add(row);
            }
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
            "Fleet will remember these folders in its workspace and read their local status. Git filters can execute project code. Only trust folders you recognize.", "Trust folders")) return;
        Workspace(await CallAsync(new { op = "trust", paths, approved = true }));
        ShowDiscovery(false);
        selected = paths[0];
        await RefreshAsync(paths);
    }

    private Grid RepositoryColumns(FrameworkElement name, FrameworkElement revision, FrameworkElement state,
        FrameworkElement ahead, FrameworkElement behind, FrameworkElement checks)
    {
        if (compactOverview)
            return RustyUi.Cells((name, 2.5), (state, 1.5), (ahead, .9), (behind, .95));
        return RustyUi.Cells((name, 2.6), (revision, 1.8), (state, 1.38), (ahead, .8), (behind, .9), (checks, 1.3));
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
            var name = Path.GetFileName(path) + (folder.Group.Length == 0 ? "" : $"  ·  {folder.Group}") +
                (drafts.ContainsKey(path) ? "  ·  Unsaved" : "");
            var tracked = hasData && data.GetProperty("upstream").ToString().Length > 0;
            var local = tracked ? $"{ahead:N0} ahead, {behind:N0} behind" : "No tracking data";
            var build = built ? task.Passed ? "Build passed" : "Build failed" : "";
            var check = ci.Length > 0 ? $"CI {ci}" : "";
            var title = Detail(name, path);
            var status = Detail(state, conflicts > 0 ? $"{count:N0} changed" : "");
            if (compactOverview)
            {
                if (hasData) title.Children.Add(RustyUi.Cell($"{branch}  {origin}", muted: true));
                if (built) status.Children.Add(RustyUi.Cell(build, muted: true));
                if (check.Length > 0) status.Children.Add(RustyUi.Cell(check, muted: true));
            }
            var repository = Row(new FontIcon { Glyph = folder.Pinned ? "\uE718" : "\uE8B7", FontSize = 15 }, title, new Grid());
            var cells = RepositoryColumns(repository, Detail(hasData ? branch : "—", origin), status,
                RustyUi.Cell(tracked ? ahead.ToString("N0") : "—", numeric: true, muted: !tracked || ahead == 0),
                RustyUi.Cell(tracked ? behind.ToString("N0") : "—", numeric: true, muted: !tracked || behind == 0),
                built ? Detail(build, check) : RustyUi.Cell(check.Length > 0 ? check : "—", muted: check.Length == 0));
            var description = string.Join("\n", new[] { (folder.Pinned ? "Pinned · " : "") + name, path, branch, origin,
                $"{state} · {local}", build, check, hasData ? $"Local status checked {LocalTime(data)}" : errors.GetValueOrDefault(path) }
                .Where(line => !string.IsNullOrEmpty(line)));
            var item = Entry(cells, description);
            item.Tag = folder;
            overview.Items.Add(item);
        }
        var any = overview.Items.Count != 0;
        overviewHead.Visibility = batchTools.Visibility = ShowIf(any);
        overviewEmpty.Visibility = ShowIf(!any && candidates.Items.Count == 0);
        if (any)
        {
            overviewHead.Child = TableHead(RepositoryColumns(RustyUi.Cell("Repository", muted: true),
                RustyUi.Cell("Branch / origin", muted: true), RustyUi.Cell("Worktree", muted: true),
                RustyUi.Cell("Ahead", numeric: true, muted: true), RustyUi.Cell("Behind", numeric: true, muted: true),
                RustyUi.Cell("Build / CI", muted: true)));
        }
        else if (folders.Count == 0)
            overviewEmpty.Content = RustyUi.Empty("\uE8B7", "Add your first repository",
                $"Use Add folder or drop local folders here. Fleet searches to depth {savedDepth} and lets you review each worktree before trusting it.");
        else
            overviewEmpty.Content = Stack(RustyUi.Empty("\uE721", "No matching repositories",
                "Try a different search or filter. Refresh all (F5) to update local status."), ActionButton("Clear filters", () =>
            {
                filter.SelectedIndex = 0;
                search.Text = "";
                search.Focus(FocusState.Keyboard);
                return Task.CompletedTask;
            }));
        var changes = snapshots.Values.Count(s => s.GetProperty("count").GetInt32() > 0);
        var behindCount = snapshots.Values.Count(s => s.GetProperty("behind").GetInt32() > 0);
        var conflictCount = snapshots.Values.Count(s => s.GetProperty("conflicts").GetInt32() > 0);
        counters.Text = folders.Count == 0 ? "Change discovery depth in Options. Depth 0 checks only the folders you choose." :
            $"{overview.Items.Count:N0} shown of {folders.Count:N0} trusted  ·  {snapshots.Count:N0} checked\n" +
            $"{changes:N0} changed  ·  {behindCount:N0} behind  ·  {conflictCount:N0} with conflicts";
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
                panel.Children.Add(Stack(RustyUi.Empty("\uE8B7", "No active repository",
                    "Choose a trusted working folder to inspect its local status, branches and tasks."),
                    ActionButton("Go to repositories", ChooseAsync, true)));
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
        tree.Children.Add(Row(pinned, group, RustyUi.Toolbar(save, forget)));
        if (!snapshots.TryGetValue(path, out var snapshot))
        {
            foreach (var panel in new[] { tree, builds, github, branches })
                panel.Children.Add(errors.TryGetValue(path, out var error)
                    ? Card(Stack(Heading("Local status unavailable"), Note(error)))
                    : RustyUi.Empty("\uE72C", "Local status not loaded", "Use Refresh local in Worktree to load repository details."));
            if (buildPlan.Count > 0) builds.Children.Add(BuildPlanPanel());
            return;
        }
        var tracked = snapshot.GetProperty("upstream").ToString();
        var oid = snapshot.GetProperty("oid").ToString();
        var branch = snapshot.GetProperty("branch").ToString();
        var stats = tracked.Length == 0 ? "No upstream set" :
            $"{tracked}  ·  {snapshot.GetProperty("ahead")} ahead  ·  {snapshot.GetProperty("behind")} behind (local refs)";
        var current = Heading(branch);
        current.TextWrapping = TextWrapping.Wrap;
        var commands = RustyUi.Toolbar(
            ActionButton("Fetch origin…", () => RunAsync("Review origin", () => RemoteAsync([path], false))),
            ActionButton("Branches", () => Navigate(5)), ActionButton("Builds", () => Navigate(2)),
            ActionButton("GitHub", () => Navigate(3)));
        if (snapshot.GetProperty("slug").GetString() is string slug)
        {
            var open = OpenLink("Open on GitHub", $"https://github.com/{slug}");
            AutomationProperties.SetName(open, $"Open {slug} on GitHub");
            ToolTipService.SetToolTip(open, slug);
            commands.Children.Add(open);
        }
        var head = Stack(Row(new FontIcon { Glyph = "\uE8AB", FontSize = 16 }, current, Caption(LocalTime(snapshot))),
            RustyUi.Pair(Note(stats), Note(oid), 780), commands);
        tree.Children.Add(Card(head));
        tree.Children.Add(RustyUi.Pair(ChangedFiles(snapshot), RecentCommits(path, snapshot), 830, 1.05));
        ShowBranches(path, snapshot);
        ShowBuilds(path, snapshot, oid);
        ShowGitHub(path, snapshot);
    }

    private Border ChangedFiles(JsonElement snapshot)
    {
        var changes = snapshot.GetProperty("files").EnumerateArray().ToArray();
        if (changes.Length == 0)
            return RustyUi.Empty("\uE73E", "Clean worktree", "No changes were found in the index or working files at the last local check.");
        var files = new ListView
        {
            MaxHeight = 330, IsItemClickEnabled = true, ItemContainerStyle = StyleFor("ResultItem"),
            FontFamily = new FontFamily("Consolas"), ItemsSource = changes.Select(f => $"{f[0]}   {f[1]}").ToArray()
        };
        AutomationProperties.SetName(files, "Changed files. Activate a file to copy its relative path.");
        files.ItemClick += async (_, args) =>
        {
            int index = files.Items.IndexOf(args.ClickedItem);
            if (index >= 0) await GuardAsync(() => CopyAsync(changes[index][1].ToString()));
        };
        var copy = ActionButton("Copy relative path", async () =>
        {
            if (files.SelectedIndex >= 0) await CopyAsync(changes[files.SelectedIndex][1].ToString());
        });
        var selectedPath = Hint("");
        files.SelectionChanged += (_, _) =>
            selectedPath.Text = files.SelectedIndex >= 0 ? changes[files.SelectedIndex][1].ToString() : "";
        files.SelectedIndex = 0;
        return Card(Stack(Row(Heading("Working changes"), new Grid(), RustyUi.Badge($"Files: {snapshot.GetProperty("count")}")),
            Hint($"Conflicts: {snapshot.GetProperty("conflicts")}  ·  Index / worktree  ·  ?? untracked  ·  U unresolved  ·  First 2,000 paths"),
            files, selectedPath, copy));
    }

    private Border RecentCommits(string path, JsonElement snapshot)
    {
        var commits = snapshot.GetProperty("commits");
        if (commits.GetArrayLength() == 0)
            return RustyUi.Empty("\uE8AB", "No commits yet", "Recent commits and their change summaries will appear after the first commit.");
        var list = new ListView { SelectionMode = ListViewSelectionMode.None, MaxHeight = 412 };
        AutomationProperties.SetName(list, "Recent commits");
        foreach (var commit in commits.EnumerateArray())
        {
            var hash = commit[0].ToString();
            var abbreviated = hash[..Math.Min(10, hash.Length)];
            var action = ActionButton("Inspect", () => RunAsync("Reading commit…", () =>
                ReportAsync(path, abbreviated, new { op = "commit", path, oid = hash })));
            AutomationProperties.SetName(action, $"Inspect commit {abbreviated}");
            list.Items.Add(Entry(Row(new FontIcon { Glyph = "\uE8AB", FontSize = 15 },
                Detail(commit[2].ToString(), $"{abbreviated}   ·   {commit[1]}"), action), $"{commit[2]}\n{hash}\n{commit[1]}"));
        }
        return Card(Stack(Heading("Recent commits"), list));
    }

    private void ShowBuilds(string path, JsonElement snapshot, string oid)
    {
        var available = Stack(Row(Heading("Detected tasks"), new Grid(), ActionButton("Show activity", () => Navigate(4))),
            Hint("Runs use working files, including local edits. Approve each run or review tasks together. Output stays in Activity for this session."));
        if (lastBuild.TryGetValue(path, out var prior))
            available.Children.Add(RustyUi.Inset(Note($"Last task: {prior.Task}   ·   {(prior.Passed ? "Passed" : "Failed")}")));
        var tasks = snapshot.GetProperty("builds");
        if (tasks.GetArrayLength() == 0) available.Children.Add(Hint("No Cargo, .NET, Go or npm build tasks detected at the repository root."));
        foreach (var task in tasks.EnumerateArray().Select(t => t.ToString()))
        {
            var proposed = new FleetTask("build", path, oid, task);
            var run = ActionButton("Run…", () => RunAsync($"Review {task}", () => ReviewBuildsAsync([proposed])));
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
            available.Children.Add(Row(new FontIcon { Glyph = "\uE943", FontSize = 15 }, Note(task), RustyUi.Toolbar(add, run)));
        }
        builds.Children.Add(RustyUi.Pair(Card(available), BuildPlanPanel(), 820, 1.1));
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
        var time = DateTime.Now.ToString("t");
        var entry = Entry(Detail($"{Path.GetFileName(path)}  ·  {title}", $"{time}  ·  {state}"),
            $"{path}\n{title}\n{time}  ·  {state}");
        entry.Tag = $"{path}\n{title}\n\n{output}";
        if (history.Items.Count >= 160) history.Items.RemoveAt(history.Items.Count - 1);
        history.Items.Insert(0, entry);
        history.SelectedIndex = 0;
    }

    private void ShowGitHub(string path, JsonElement snapshot)
    {
        var slug = snapshot.GetProperty("slug").GetString();
        if (slug == null)
        {
            github.Children.Add(RustyUi.Empty("\uE753", "No supported GitHub origin",
                "Select a worktree with a github.com origin to check pull requests, pipelines and releases."));
            return;
        }
        var address = $"https://github.com/{slug}";
        var checkedOrigin = remote.TryGetValue(path, out var cloud);
        var origin = Detail(slug, checkedOrigin ? $"Last checked   ·   {LocalTime(cloud)}" : "Not checked this session");
        ToolTipService.SetToolTip(origin, slug);
        var browse = RustyUi.Toolbar(Caption("Open on GitHub"), OpenLink("Pull requests", address + "/pulls"),
            OpenLink("Pipelines", address + "/actions"), OpenLink("Releases", address + "/releases"));
        github.Children.Add(Card(Stack(Row(new FontIcon { Glyph = "\uE753" }, origin,
            ActionButton("Check GitHub…", () => RunAsync("Review GitHub origin", () => RemoteAsync([path], true)), true)), browse)));
        if (!checkedOrigin)
        {
            github.Children.Add(RustyUi.Empty("\uE72C", "Load activity for this origin",
                "Check GitHub to load pull requests, runs and releases using GitHub CLI. Nothing is posted by a check."));
            return;
        }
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
        github.Children.Add(RustyUi.Toolbar(feeds, RustyUi.Badge($"{items.GetArrayLength():N0} items")));
        if (selectedFeed == 2) ShowReleaseDraft(path, slug, snapshot, cloud);
        if (items.GetArrayLength() == 0 && cloud.GetProperty("complete").GetBoolean())
        {
            github.Children.Add(Hint($"No {feeds.SelectedItem.ToString()?.ToLowerInvariant()} found for {slug}."));
            return;
        }
        if (items.GetArrayLength() == 0) return;
        var feed = Stack();
        string[] headers = category switch
        {
            "reviews" => ["Pull request", "Decision"],
            "runs" => ["Workflow", "Result"],
            _ => ["Version", "Release"]
        };
        Grid FeedRow(FrameworkElement title, FrameworkElement state, FrameworkElement commands) =>
            RustyUi.Cells((title, 2.5), (state, 1.3), (commands, 1.42));
        feed.Children.Add(TableHead(FeedRow(RustyUi.Cell(headers[0], muted: true),
            RustyUi.Cell(headers[1], muted: true), RustyUi.Cell("Actions", muted: true))));
        foreach (var item in items.EnumerateArray())
        {
            string Field(string name) => item.GetProperty(name).ToString();
            string ReviewStatus() => item.GetProperty("draft").GetBoolean() ? "Draft" :
                Field("decision") is { Length: > 0 } decision ? decision : "No review decision";
            var (title, subtitle, state) = category switch
            {
                "reviews" => ($"#{Field("number")}  {Field("title")}", $"{Field("source")} → {Field("target")}", ReviewStatus()),
                "runs" => (Field("name"), $"{Field("branch")}  ·  {Field("event")}  ·  {Field("created")}", Field("state")),
                _ => ($"{Field("tag")}  ·  {Field("title")}", $"{Field("date")}  ·  {item.GetProperty("files").GetArrayLength()} assets",
                    item.GetProperty("draft").GetBoolean() ? "Draft" : item.GetProperty("prerelease").GetBoolean() ? "Prerelease" : "Published")
            };
            var link = category switch
            {
                "reviews" => $"{address}/pull/{Field("number")}",
                "runs" => $"{address}/actions/runs/{Field("id")}",
                _ => item.GetProperty("url").GetString() ?? $"{address}/releases"
            };
            var open = OpenLink("View on GitHub", link);
            AutomationProperties.SetName(open, $"View {title} on GitHub");
            var commands = RustyUi.Toolbar(open);
            if (category == "runs" && item.GetProperty("retry").GetBoolean())
            {
                var retry = ActionButton("Retry failed jobs…", () => RetryAsync(path, slug, item));
                AutomationProperties.SetName(retry, $"Retry failed jobs for {title}");
                commands.Children.Add(retry);
            }
            var info = Stack(Note(title), Hint(subtitle));
            info.Spacing = 2;
            var row = FeedRow(info, Note(state), commands);
            row.Margin = new(10, 4, 10, 4);
            feed.Children.Add(row);
            if (category == "releases" && item.GetProperty("files").GetArrayLength() > 0)
            {
                var files = string.Join(Environment.NewLine, item.GetProperty("files").EnumerateArray().Select(f => f.ToString()));
                feed.Children.Add(new Expander { Header = $"Assets for {Field("tag")}", Content = Note(files),
                    HorizontalAlignment = HorizontalAlignment.Stretch });
            }
        }
        github.Children.Add(Card(feed));
    }
}
