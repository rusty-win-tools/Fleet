using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using System.Text.Json;

namespace RustyPreview;

public sealed partial class MainWindow
{
    private sealed record FleetTask(string op, string path, string? oid = null, string? task = null, string? slug = null, bool approved = false);
    private readonly List<FleetTask> buildPlan = [];
    private readonly Dictionary<string, (string Task, bool Passed, string Oid)> lastBuild = [];
    private readonly StackPanel queue = new() { Spacing = 8 };
    private readonly DispatcherTimer localRefresh = new();
    private readonly ComboBox slots = new();
    private readonly ComboBox minutes = new();
    private readonly TextBlock refreshStatus = Hint("");
    private int savedDepth = 2, savedSlots = 3, savedMinutes;
    private bool SettingsDirty => loaded && (depth.SelectedIndex != savedDepth || slots.SelectedIndex != savedSlots - 1 ||
        minutes.SelectedIndex != savedMinutes);

    private void BuildSettings()
    {
        for (int n = 1; n <= 6; n++) slots.Items.Add(n == 1 ? "1 repository" : $"{n} repositories");
        for (int n = 0; n <= 120; n++) minutes.Items.Add(n == 0 ? "Off" : n == 1 ? "1 minute" : $"{n} minutes");
        AutomationProperties.SetName(slots, "Maximum simultaneous repositories");
        AutomationProperties.SetName(minutes, "Local refresh interval");
        static Border Setting(string title, string explanation, ComboBox editor)
        {
            editor.HorizontalAlignment = HorizontalAlignment.Stretch;
            return Card(Stack(Heading(title), editor, Hint(explanation)));
        }
        var editor = new StackPanel { Spacing = 12, Children =
        {
            RustyUi.Tiles(new[]
            {
                Setting("Discovery depth", "Search levels under folders you add. Zero checks just the selected folders.", depth),
                Setting("Concurrent jobs", "Choose how many repositories can run at once. Tasks in one folder always run in order.", slots),
                Setting("Local refresh", "Check trusted worktrees while Fleet is open. No fetch, pull, GitHub check or build.", minutes)
            }, 215, 3),
            refreshStatus,
            RustyUi.Toolbar(ActionButton("Save options", () => RunAsync("Saving options…", SaveSettingsAsync), true),
                ActionButton("Restore saved", () =>
                {
                    depth.SelectedIndex = savedDepth;
                    slots.SelectedIndex = savedSlots - 1;
                    minutes.SelectedIndex = savedMinutes;
                    return Task.CompletedTask;
                }))
        }};
        AddPage("Options", "\uE713", WithStatus(new ScrollViewer { Content = editor }), LoadAsync);
        localRefresh.Tick += async (_, _) =>
        {
            if (hostClosing || hostCheckingClose || hostDialog || working || savedMinutes == 0 || folders.Count == 0 ||
                candidates.Items.Count > 0 || drafts.Count > 0 || branchNames.Count > 0 || releaseDrafts.Count > 0) return;
            await GuardAsync(() => RunAsync("Refreshing local status…", RefreshAllAsync));
        };
    }

    private void ApplySettings(JsonElement saved)
    {
        depth.SelectedIndex = savedDepth = saved.GetProperty("depth").GetInt32();
        savedSlots = saved.GetProperty("slots").GetInt32();
        slots.SelectedIndex = savedSlots - 1;
        minutes.SelectedIndex = savedMinutes = saved.GetProperty("minutes").GetInt32();
        localRefresh.Stop();
        refreshStatus.Text = savedMinutes == 0 ? "Automatic local refresh is off. Use F5 for a manual check." :
            $"On startup and every {savedMinutes} min while open. Pauses during jobs, folder review and unsaved repository edits.";
        if (savedMinutes > 0)
        {
            localRefresh.Interval = TimeSpan.FromMinutes(savedMinutes);
            localRefresh.Start();
        }
    }

    private async Task SaveSettingsAsync()
    {
        var refresh = minutes.SelectedIndex;
        if (refresh > 0 && refresh != savedMinutes && !await ConfirmAsync("Enable automatic local checks?",
            $"At startup and every {refresh} min while Fleet is open, read local status for all trusted folders. Git may run project-specific filters. No fetch, checkout, GitHub request or build is scheduled.",
            "Enable")) return;
        ApplySettings(await CallAsync(new { op = "saveSettings", depth = depth.SelectedIndex, slots = slots.SelectedIndex + 1,
            minutes = refresh, approved = true }));
        Notify("Workspace options saved.", InfoBarSeverity.Success);
    }

    partial void OnPreviewClosed() => localRefresh.Stop();

    private async Task<bool> ConfirmListAsync(string title, string message, IEnumerable<string> items, string accept)
    {
        if (hostDialog || hostClosing || stopping) return false;
        var details = new StackPanel { Spacing = 12, Children = { Note(message) } };
        foreach (var item in items) details.Children.Add(Note(item));
        var prompt = new ContentDialog
        {
            XamlRoot = Root.XamlRoot, RequestedTheme = Root.RequestedTheme, Title = title,
            Content = new ScrollViewer { Content = details, MaxHeight = 305 },
            PrimaryButtonText = accept, CloseButtonText = "Cancel", DefaultButton = ContentDialogButton.Close
        };
        hostDialog = true;
        try { return await prompt.ShowAsync() == ContentDialogResult.Primary; }
        finally { hostDialog = false; }
    }

    private string[] VisiblePaths() => overview.Items.Cast<ListViewItem>().Select(row => ((Folder)row.Tag).Path).ToArray();

    private async Task RemoteAsync(string[] paths, bool checkGitHub)
    {
        if (paths.Length == 0) { Notify("There are no visible repositories."); return; }
        var missing = paths.Where(p => !snapshots.ContainsKey(p)).ToArray();
        if (missing.Length > 0) await RefreshAsync(missing);
        if (stopping) return;
        var tasks = new List<FleetTask>();
        foreach (var path in paths)
        {
            if (!snapshots.TryGetValue(path, out var data)) continue;
            var slug = data.GetProperty("slug").GetString();
            if (checkGitHub && slug == null) continue;
            tasks.Add(new FleetTask(checkGitHub ? "github" : "fetch", path, slug: slug));
        }
        if (tasks.Count == 0) { Notify("No checked repositories support this operation."); return; }
        var skipped = tasks.Count == paths.Length ? "" : $"\n{paths.Length - tasks.Count} unavailable or unsupported folders will be skipped.";
        if (!await ConfirmListAsync(checkGitHub ? $"Check {tasks.Count} GitHub origins?" : $"Fetch {tasks.Count} origins?",
            (checkGitHub ? "Read pull requests, recent runs and releases using your GitHub CLI sign-in. This won't post or change anything." :
                "Git will contact the configured origin, download objects and update remote refs. No pull or merge. An active fetch will finish even if you stop queued work.") + skipped,
            tasks.Select(t => $"{t.path}\n{t.slug ?? "Git remote: origin"}"), checkGitHub ? "Check GitHub" : "Fetch")) return;
        await BatchAsync(tasks.Select(t => t with { approved = true }).ToArray());
        if (!checkGitHub && !stopping) await RefreshAsync(tasks.Select(t => t.path).ToArray());
    }

    private Border BuildPlanPanel()
    {
        if (buildPlan.Count == 0)
            return RustyUi.Empty("\uE943", "Build plan is empty",
                "Use Add to plan on tasks across trusted repositories, then review and run them together.");
        var tools = RustyUi.Toolbar(ActionButton("Review plan…", () => RunAsync("Review builds", () => ReviewBuildsAsync(buildPlan.ToArray())), true),
            ActionButton("Clear plan", () =>
            {
                if (!working) { buildPlan.Clear(); RenderSelection(); }
                return Task.CompletedTask;
            }));
        var planned = new ListView { SelectionMode = ListViewSelectionMode.None, MaxHeight = 400 };
        AutomationProperties.SetName(planned, "Planned tasks in run order");
        foreach (var item in buildPlan)
        {
            var remove = ActionButton("Remove", () =>
            {
                if (!working) { buildPlan.Remove(item); RenderSelection(); }
                return Task.CompletedTask;
            });
            AutomationProperties.SetName(remove, $"Remove {item.task} in {item.path} from build plan");
            var details = Detail($"{Path.GetFileName(item.path)}  ·  {item.task}", item.path);
            details.Children.Add(RustyUi.Cell(item.oid ?? "", muted: true));
            planned.Items.Add(Entry(Row(new FontIcon { Glyph = "\uE943", FontSize = 15 }, details, remove),
                $"{item.task}\n{item.path}\nHEAD: {item.oid}"));
        }
        return Card(Stack(Row(Heading("Build plan"), new Grid(), RustyUi.Badge($"{buildPlan.Count:N0} tasks")), tools, planned));
    }

    private async Task ReviewBuildsAsync(FleetTask[] tasks)
    {
        if (tasks.Length == 0) return;
        foreach (var job in tasks)
            if (!snapshots.TryGetValue(job.path, out var snapshot) || snapshot.GetProperty("oid").ToString() != job.oid ||
                !snapshot.GetProperty("builds").EnumerateArray().Any(task => task.ToString() == job.task))
                throw new InvalidOperationException($"Refresh and re-add this task before running: {job.path} · {job.task}");
        if (!await ConfirmListAsync($"Run {tasks.Length} local tasks?",
            $"Build scripts run as you with your working files, including local edits. They can use the network and change files. Run only trusted projects. Up to {savedSlots} repositories at once. Fleet will refresh local status afterward.",
            tasks.Select(t => $"{t.task}\n{t.path}\nHEAD: {t.oid}"), "Run tasks")) return;
        await BatchAsync(tasks.Select(t => t with { approved = true }).ToArray());
        if (!stopping) await RefreshAsync(tasks.Select(task => task.path).Distinct().ToArray());
    }

    private async Task BatchAsync(FleetTask[] tasks)
    {
        if (tasks.Length == 0 || stopping) return;
        await CallAsync(new { op = "batch", tasks });
        if (tasks[0].op == "build")
        {
            foreach (var task in tasks) buildPlan.Remove(task with { approved = false });
            GoTo(4);
        }
        var currentQueue = "";
        var elapsed = new Dictionary<ulong, TextBlock>();
        int finished = 0, failed = 0;
        try
        {
            while (true)
            {
                var batch = await CallAsync(new { op = "pollBatch" });
                var waiting = batch.GetProperty("waiting");
                var active = batch.GetProperty("active");
                var results = batch.GetProperty("results");
                foreach (var result in results.EnumerateArray())
                {
                    finished++;
                    if (!RecordResult(result)) failed++;
                }
                if (batch.GetProperty("done").GetBoolean()) break;
                var summary = $"{finished} of {tasks.Length} completed   ·   {active.GetArrayLength()} running   ·   {waiting.GetArrayLength()} queued";
                if (currentQueue != summary)
                {
                    currentQueue = summary;
                    Status(stopping ? "Stopping pending tasks…" : summary);
                    queue.Children.Clear();
                    elapsed.Clear();
                    queue.Children.Add(Heading("In progress"));
                    foreach (var job in active.EnumerateArray())
                        elapsed.Add(job.GetProperty("job").GetUInt64(), ShowActiveJob(job));
                    if (waiting.GetArrayLength() > 0)
                    {
                        var pending = waiting.EnumerateArray().ToArray();
                        var list = new ListView { MaxHeight = 165, ItemsSource = pending.Select(job =>
                        {
                            var req = job.GetProperty("request");
                            return $"{req.GetProperty("task").GetString() ?? req.GetProperty("op").ToString()}   ·   {req.GetProperty("path")}";
                        }).ToArray() };
                        AutomationProperties.SetName(list, "Queued jobs");
                        var remove = ActionButton("Remove selected", async () =>
                        {
                            if (list.SelectedIndex < 0) { Notify("Choose a queued job first."); return; }
                            await CallAsync(new { op = "cancel", job = pending[list.SelectedIndex].GetProperty("job").GetUInt64() });
                        });
                        queue.Children.Add(RustyUi.Toolbar(Heading($"Queued  ·  {pending.Length:N0}"), remove));
                        queue.Children.Add(list);
                    }
                }
                foreach (var job in active.EnumerateArray())
                    if (elapsed.TryGetValue(job.GetProperty("job").GetUInt64(), out var timer))
                        timer.Text = $"{job.GetProperty("seconds")} s";
                await Task.Delay(220);
            }
        }
        finally
        {
            queue.Children.Clear();
            ShowOverview();
            RenderSelection();
        }
        if (failed > 0 || finished < tasks.Length || stopping)
            Notify($"{finished} finished  ·  {failed} failed  ·  {tasks.Length - finished} removed from queue. See Activity for details.",
                failed > 0 ? InfoBarSeverity.Warning : InfoBarSeverity.Informational);
    }

    private TextBlock ShowActiveJob(JsonElement job)
    {
        var details = job.GetProperty("request");
        var id = job.GetProperty("job").GetUInt64();
        var action = details.GetProperty("task").GetString() ?? details.GetProperty("op").ToString();
        var cancel = ActionButton("Cancel", async () => await CallAsync(new { op = "cancel", job = id }));
        cancel.IsEnabled = action != "fetch";
        var timer = RustyUi.Cell("", numeric: true, muted: true);
        timer.MinWidth = 54;
        timer.VerticalAlignment = VerticalAlignment.Center;
        queue.Children.Add(Row(new FontIcon { Glyph = "\uE768", FontSize = 14 },
            Note($"{action}   ·   {details.GetProperty("path")}"), RustyUi.Toolbar(timer, cancel)));
        return timer;
    }

    private bool RecordResult(JsonElement result)
    {
        var request = result.GetProperty("request");
        var operation = request.GetProperty("op").ToString();
        var path = request.GetProperty("path").ToString();
        var action = request.GetProperty("task").GetString() ?? operation;
        var cancelled = result.GetProperty("cancelled").GetBoolean();
        var error = result.GetProperty("error").GetString();
        var success = error == null && !cancelled;
        var partial = operation == "github" && success && !result.GetProperty("result").GetProperty("complete").GetBoolean();
        var status = cancelled ? "Cancelled" : partial ? "Incomplete" : success ? "Completed" : "Failed";
        if (operation != "inspect" || !success)
        {
            var output = partial
                ? string.Join(Environment.NewLine, result.GetProperty("result").GetProperty("errors").EnumerateArray().Select(e => e.ToString()))
                : error ?? (operation == "github" ? "See GitHub for pull requests, runs and releases." : result.GetProperty("result").ToString());
            AddReport(path, action, $"{status}  ·  {result.GetProperty("seconds").GetDouble():F1} s", output);
        }
        if (cancelled) return true;
        if (operation == "inspect")
        {
            if (success)
            {
                snapshots[path] = result.GetProperty("result").Clone();
                errors.Remove(path);
                if (lastBuild.TryGetValue(path, out var latest) &&
                    latest.Oid != snapshots[path].GetProperty("oid").ToString()) lastBuild.Remove(path);
                if (remote.TryGetValue(path, out var previous) &&
                    previous.GetProperty("slug").ToString() != snapshots[path].GetProperty("slug").ToString()) remote.Remove(path);
            }
            else
            {
                snapshots.Remove(path);
                remote.Remove(path);
                errors[path] = error ?? "Could not read local status.";
            }
        }
        else if (operation == "github")
        {
            if (success) remote[path] = result.GetProperty("result").Clone();
            else remote.Remove(path);
        }
        else if (operation == "build") lastBuild[path] = (action, success, request.GetProperty("oid").ToString());
        return success && !partial;
    }
}
