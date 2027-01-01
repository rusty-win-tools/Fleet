using System.Text.Json;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Windows.Storage;
using Windows.System;

namespace RustyPreview;

public sealed partial class MainWindow
{
    private sealed record Draft(string Slug, string Oid, string Tag, string Title, string Notes);
    private readonly Dictionary<string, Draft> releaseDrafts = [];
    private readonly Dictionary<string, string> branchNames = [];
    private int selectedFeed;

    private static string LocalTime(JsonElement snapshot) =>
        DateTimeOffset.FromUnixTimeSeconds(snapshot.GetProperty("at").GetInt64()).LocalDateTime.ToString("g");

    private Grid RepositorySelector(Folder folder)
    {
        var choice = new ComboBox
        {
            ItemsSource = folders.Select(item => item.Path).ToArray(),
            SelectedItem = folder.Path,
            HorizontalAlignment = HorizontalAlignment.Stretch
        };
        AutomationProperties.SetName(choice, "Active trusted repository");
        ToolTipService.SetToolTip(choice, folder.Path);
        choice.SelectionChanged += async (_, _) =>
        {
            if (choice.SelectedItem is not string value || value == selected) return;
            selected = value;
            await GuardAsync(ShowRepositoryAsync);
        };
        return Row(new FontIcon { Glyph = "\uE8B7", FontSize = 18 }, choice, ActionButton("Open folder", async () =>
        {
            var location = await CallAsync(new { op = "folder", path = folder.Path });
            if (!await Launcher.LaunchFolderAsync(await StorageFolder.GetFolderFromPathAsync(location.ToString())))
                throw new InvalidOperationException("Windows couldn't open this folder.");
        }));
    }

    private Button OpenLink(string label, string url) => ActionButton(label, async () =>
    {
        if (!Uri.TryCreate(url, UriKind.Absolute, out var address) || address.Scheme != Uri.UriSchemeHttps ||
            address.Host != "github.com" || address.UserInfo.Length != 0 || !await Launcher.LaunchUriAsync(address))
            throw new InvalidOperationException("Unable to open this GitHub page.");
    });

    private void ShowBranches(string path, JsonElement snapshot)
    {
        var current = snapshot.GetProperty("branch").ToString();
        var oid = snapshot.GetProperty("oid").ToString();
        var local = snapshot.GetProperty("branches");
        var clean = snapshot.GetProperty("count").GetInt32() == 0 && oid != "(initial)";
        var name = new TextBox { PlaceholderText = "New topic branch", Text = branchNames.GetValueOrDefault(path, ""), MaxLength = 220 };
        AutomationProperties.SetName(name, "New local topic branch name");
        name.TextChanged += (_, _) =>
        {
            if (name.Text.Length > 0) branchNames[path] = name.Text;
            else branchNames.Remove(path);
        };
        var create = ActionButton("Create and switch…", () => SwitchAsync(path, current, oid, name.Text, true), true);
        create.IsEnabled = clean;
        var head = Heading(current);
        head.TextWrapping = TextWrapping.Wrap;
        branches.Children.Add(Card(Stack(Row(RustyUi.Badge("Checked out"), head, new Grid()), Note(oid),
            Hint(clean ? "Fleet checks HEAD and the working tree again before switching." :
                "Start from a clean, committed worktree. Save or stash local changes outside Fleet and refresh."),
            Row(new FontIcon { Glyph = "\uE710", FontSize = 15 }, name, create))));
        var filterBox = new TextBox { PlaceholderText = "Filter branch, upstream or last commit" };
        AutomationProperties.SetName(filterBox, "Filter local branches");
        var count = Caption("");
        var list = new ListView { MaxHeight = 490, SelectionMode = ListViewSelectionMode.None };
        AutomationProperties.SetName(list, "Local branches by last commit");
        Grid BranchRow(FrameworkElement branch, FrameworkElement tip, FrameworkElement action) =>
            RustyUi.Cells((branch, 2), (tip, 2.4), (action, 1));
        var columns = TableHead(BranchRow(RustyUi.Cell("Branch / upstream", muted: true),
            RustyUi.Cell("Last commit", muted: true), RustyUi.Cell("Checkout", muted: true)));
        var empty = Hint("");
        void Filter()
        {
            list.Items.Clear();
            foreach (var branch in local.EnumerateArray())
            {
                var target = branch.GetProperty("name").ToString();
                var upstream = branch.GetProperty("upstream").ToString();
                var tip = branch.GetProperty("tip").ToString();
                if (!$"{target} {upstream} {tip}".Contains(filterBox.Text.Trim(), StringComparison.OrdinalIgnoreCase)) continue;
                var change = ActionButton(target == current ? "Current" : "Switch…", () => SwitchAsync(path, current, oid, target, false));
                change.IsEnabled = target != current && clean;
                AutomationProperties.SetName(change, target == current ? "Current branch" : $"Switch to {target}");
                var title = Detail(target, upstream.Length > 0 ? $"Tracks {upstream}" : "No upstream");
                list.Items.Add(Entry(BranchRow(title, RustyUi.Cell(tip), change), $"{target}\n{upstream}\n{tip}"));
            }
            count.Text = $"{list.Items.Count:N0} of {local.GetArrayLength():N0}";
            columns.Visibility = list.Visibility = ShowIf(list.Items.Count != 0);
            empty.Visibility = ShowIf(list.Items.Count == 0);
            empty.Text = local.GetArrayLength() == 0 ? "No local branches found." :
                "No matching branches. Try another branch, upstream or commit.";
        }
        filterBox.TextChanged += (_, _) => Filter();
        Filter();
        branches.Children.Add(Stack(Row(Heading("Local branches"), filterBox, count), columns, list, empty));
    }

    private Task SwitchAsync(string path, string current, string oid, string branch, bool create) =>
        RunAsync("Review the local change", async () =>
        {
            if (string.IsNullOrWhiteSpace(branch) || branch != branch.Trim())
                throw new InvalidOperationException("Enter a literal topic name without leading or trailing whitespace.");
            if (!await ConfirmAsync(create ? "Create and check out this branch?" : "Switch local branches?",
                $"{path}\n{current} → {branch}\nCurrent HEAD: {oid}\n\nGit will update this working folder. No changes are stashed, discarded, committed or pushed.",
                create ? "Create and switch" : "Switch")) return;
            await WriteAsync(path, $"Switch to {branch}", new { op = "switch", path, current, branch, oid, create, approved = true });
            if (create && branchNames.GetValueOrDefault(path) == branch) branchNames.Remove(path);
            await RefreshAsync([path]);
        });

    private Task RetryAsync(string path, string slug, JsonElement item) => RunAsync("Review the failed run", async () =>
    {
        var id = item.GetProperty("id").GetUInt64();
        if (!await ConfirmAsync("Rerun failed PR jobs?",
            $"{slug}\n{item.GetProperty("name")}   ·   {item.GetProperty("branch")}\nRun {id}  ·  {item.GetProperty("state")}\n\nThis sends a request to GitHub Actions and refreshes the GitHub view. It may consume Actions minutes and cannot be recalled here.",
            "Rerun failed jobs")) return;
        await WriteAsync(path, $"Retry {slug} #{id}", new { op = "retry", path, slug, id, approved = true });
        await RefreshGitHubAsync(path, slug);
    });

    private Task RefreshGitHubAsync(string path, string slug)
    {
        remote.Remove(path);
        return BatchAsync([new FleetTask("github", path, slug: slug, approved: true)]);
    }

    private void ShowReleaseDraft(string path, string slug, JsonElement snapshot, JsonElement cloud)
    {
        var oid = snapshot.GetProperty("oid").ToString();
        var draft = releaseDrafts.GetValueOrDefault(path, new Draft(slug, oid, "", "", ""));
        var changed = draft.Oid != oid || draft.Slug != slug;
        var clean = snapshot.GetProperty("count").GetInt32() == 0 && oid.Length == 40;
        var complete = cloud.GetProperty("complete").GetBoolean();
        var tag = new TextBox { Header = "Unused version", PlaceholderText = "v1.2.3", MaxLength = 80, Text = draft.Tag };
        var title = new TextBox { Header = "Title", MaxLength = 200, Text = draft.Title };
        var notes = new TextBox { Header = "Release notes", AcceptsReturn = true, TextWrapping = TextWrapping.Wrap,
            MinHeight = 146, MaxHeight = 320, MaxLength = 8000, Text = draft.Notes };
        Draft Edits() => new(draft.Slug, draft.Oid, tag.Text, title.Text, notes.Text);
        void Track(object sender, TextChangedEventArgs e)
        {
            if (tag.Text.Length + title.Text.Length + notes.Text.Length == 0) releaseDrafts.Remove(path);
            else releaseDrafts[path] = Edits();
        }
        tag.TextChanged += Track;
        title.TextChanged += Track;
        notes.TextChanged += Track;
        var submit = ActionButton("Review draft…", () => RunAsync("Review the draft", async () =>
        {
            var proposal = Edits();
            if (string.IsNullOrWhiteSpace(proposal.Title) || proposal.Tag.Length == 0)
                throw new InvalidOperationException("Enter a version and a title.");
            if (System.Text.Encoding.UTF8.GetByteCount(proposal.Title) > 200 ||
                System.Text.Encoding.UTF8.GetByteCount(proposal.Notes) > 8000)
                throw new InvalidOperationException("Use a title up to 200 bytes and notes up to 8,000 bytes.");
            if (cloud.GetProperty("releases").EnumerateArray().Any(r => r.GetProperty("tag").ToString() == proposal.Tag))
                throw new InvalidOperationException("That tag is already in the release list. Choose a new version.");
            if (!await ConfirmListAsync("Create an unpublished GitHub draft?",
                "The notes and title will be sent to GitHub, then Fleet will refresh the GitHub view. The revision must be clean and already available remotely. No release will be published and no assets replaced.",
                new[] { $"{slug} at {oid}", $"Version: {proposal.Tag}\nTitle: {proposal.Title}", proposal.Notes }, "Create draft")) return;
            await WriteAsync(path, $"Draft {slug} {proposal.Tag}", new
            {
                op = "draft", path, slug, oid, tag = proposal.Tag, title = proposal.Title, notes = proposal.Notes, approved = true
            });
            if (releaseDrafts.GetValueOrDefault(path) == proposal) releaseDrafts.Remove(path);
            await RefreshGitHubAsync(path, slug);
        }), true);
        submit.IsEnabled = clean && complete && !changed;
        var discard = ActionButton("Discard edits", async () =>
        {
            if (working || !await ConfirmAsync("Discard local draft text?", "Only your unsent text is removed.", "Discard")) return;
            releaseDrafts.Remove(path);
            RenderSelection();
        });
        var editor = new StackPanel { Spacing = 8, Children =
        {
            Note($"{draft.Slug}   ·   {draft.Oid}"),
            Hint(changed ? "Checkout or origin changed. Save your text elsewhere and discard this draft to start a new one." :
                !complete ? "Refresh GitHub successfully before creating a draft." :
                clean ? "Unsent text stays in memory until you close Fleet." : "Drafts require a clean, committed revision."),
            RustyUi.Pair(tag, title, 560, .52), notes, RustyUi.Toolbar(submit, discard)
        }};
        github.Children.Add(new Expander { Header = "Prepare a release draft", Content = editor,
            HorizontalAlignment = HorizontalAlignment.Stretch, IsExpanded = releaseDrafts.ContainsKey(path) });
    }

    private async Task WriteAsync(string path, string label, object request)
    {
        completingWrite = true;
        Status($"{label}   ·   Waiting for the confirmed change to finish");
        try
        {
            var result = await JobAsync(request);
            AddReport(path, label, "Completed", result.ToString());
            Notify(result.ToString(), InfoBarSeverity.Success);
        }
        catch (PreviewException ex)
        {
            AddReport(path, label, "Check status before retrying", ex.Message);
            throw;
        }
        finally { completingWrite = false; }
    }
}
