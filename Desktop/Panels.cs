using Orbit.Core;
using System.Diagnostics;
using System.IO;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;

namespace Orbit.Desktop;

public partial class MainWindow
{
    private readonly Dictionary<string, (string Volume, Item Item)> _review = new(StringComparer.Ordinal);
    private TextBlock Label(string text, double size = 13, string foreground = "#EAECF3", bool bold = false) => new()
    {
        Text = text, FontSize = size, Foreground = Color(foreground), FontWeight = bold ? FontWeights.SemiBold : FontWeights.Normal,
        VerticalAlignment = VerticalAlignment.Center, TextTrimming = TextTrimming.CharacterEllipsis
    };

    private Button ActionButton(string text, Action action, bool primary = false, bool flat = false)
    {
        var button = new Button { Content = text };
        if (primary) button.Background = (Brush)FindResource("Primary");
        if (flat) button.Style = StyleOf("Flat");
        button.Click += (_, _) => action();
        return button;
    }

    private Button Location(Panel container, string icon, string title, string subtitle, Action action, bool current = false)
    {
        var button = ActionButton(title, action);
        button.Style = StyleOf("Nav");
        var row = new DockPanel();
        var glyph = Label(icon, 17, current ? "#64A9FF" : "#A2A6B1");
        glyph.Style = StyleOf("Glyph"); glyph.Margin = new(0,0,11,0);
        row.Children.Add(glyph);
        var text = new StackPanel();
        text.Children.Add(Label(title, 13, bold:current));
        text.Children.Add(Label(subtitle, 11, "#9FA4B0"));
        row.Children.Add(text); button.Content = row; button.ToolTip = subtitle;
        if (current) button.Background = Color("#373A42");
        container.Children.Add(button);
        return button;
    }

    private void Metric(string caption, string value)
    {
        var metric = new StackPanel { Margin = new(15,0,0,0) };
        metric.Children.Add(Label(caption, 11, "#A2A6B1"));
        metric.Children.Add(Label(value, 12, bold:true));
        Stats.Children.Add(metric);
    }

    private void Sidebar()
    {
        Drives.Children.Clear(); Locations.Children.Clear(); Recents.Children.Clear();
        var seen = new HashSet<string>(StringComparer.Ordinal);
        foreach (var drive in DriveInfo.GetDrives().Where(d => d.DriveType is DriveType.Fixed or DriveType.Removable))
        {
            try
            {
                if (!drive.IsReady) continue;
                var root = drive.Name[..2]; seen.Add(root);
                string name = string.IsNullOrWhiteSpace(drive.VolumeLabel) ? "Local Disk" : drive.VolumeLabel;
                var line = $"{Format.Bytes(drive.AvailableFreeSpace)} free of {Format.Bytes(drive.TotalSize)}";
                Location(Drives, "\uEDA2", $"{name} ({root})", line, () => _ = Navigate(new(root)), Same(root, _place.Volume));
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException) { }
        }
        var home = Environment.GetFolderPath(Environment.SpecialFolder.UserProfile);
        (string icon,string title,string path)[] choices = [
            ("\uE80F","Home",home), ("\uE7F4","Desktop",Environment.GetFolderPath(Environment.SpecialFolder.DesktopDirectory)),
            ("\uE8A5","Documents",Environment.GetFolderPath(Environment.SpecialFolder.MyDocuments)),
            ("\uE896","Downloads",Path.Combine(home, "Downloads")),
            ("\uE8B9","Pictures",Environment.GetFolderPath(Environment.SpecialFolder.MyPictures)),
            ("\uE71D","Applications",Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles))];
        foreach (var (icon, title, path) in choices)
        {
            if (!Directory.Exists(path) || !seen.Add(path)) continue;
            Location(Locations, icon, title, path, () => _ = Navigate(new(path)), Same(path, _place.Volume));
        }
        foreach (var scan in _summaries.OrderByDescending(s => s.Scanned))
            if (seen.Add(scan.Volume)) Location(Recents, "\uE8D5", Format.Title(scan.Volume), scan.Volume,
                () => _ = Navigate(new(scan.Volume)), Same(scan.Volume, _place.Volume));
        RecentHeading.Visibility = Recents.Children.Count > 0 ? Visibility.Visible : Visibility.Collapsed;
    }

    private void Card(params UIElement[] children)
    {
        var group = new StackPanel();
        foreach (var child in children) group.Children.Add(child);
        Info.Children.Add(new Border { Style = StyleOf("Card"), Child = group });
    }
    private void Section(string title) => Info.Children.Add(new TextBlock { Text = title, Style = StyleOf("Section"), Margin = new(5,8,0,7) });
    private DockPanel Pair(string title, string value)
    {
        var pair = new DockPanel { Margin = new(0,4,0,4) };
        var right = Label(value, 12, "#B4B9C5"); DockPanel.SetDock(right, Dock.Right);
        pair.Children.Add(right); pair.Children.Add(Label(title));
        return pair;
    }
    private TextBlock Note(string text)
    {
        var label = Label(text, 12, "#ADB2BF");
        label.TextWrapping = TextWrapping.Wrap; label.Margin = new(0,5,0,0); label.ToolTip = text;
        return label;
    }
    private void ActionRow(string text, Action click, bool primary = false, string? tip = null, bool enabled = true)
    {
        var button = ActionButton(text, click, primary);
        button.Margin = new(0,7,0,0); button.IsEnabled = enabled; button.ToolTip = tip;
        Actions.Children.Add(button);
    }

    private bool SupportsNtfs(string volume)
    {
        try { return volume.Length == 2 && new DriveInfo(volume).DriveFormat == "NTFS"; }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException) { return false; }
    }
    private void Overview(string volume)
    {
        InspectorHeading.Text = "Scan options";
        bool drive = volume.Length == 2;
        bool ntfs = SupportsNtfs(volume);
        var info = new DriveInfo(volume[..2]);
        if (drive && info.IsReady)
        {
            var capacity = info.TotalSize; var free = info.AvailableFreeSpace;
            long used = capacity - free;
            WhenLabel.Text = info.DriveFormat; When.Text = $"{Format.Share(used, capacity)} used";
            Metric("Capacity", Format.Bytes(capacity)); Metric("Free", Format.Bytes(free));
            var bar = new Grid { Height = 6, Margin = new(0,12,0,8) };
            bar.ColumnDefinitions.Add(new() { Width = new(used, GridUnitType.Star) });
            bar.ColumnDefinitions.Add(new() { Width = new(free, GridUnitType.Star) });
            var bg = new Border { CornerRadius = new(3), Background = Color("#363941") };
            Grid.SetColumnSpan(bg, 2); bar.Children.Add(bg);
            bar.Children.Add(new Border { CornerRadius = new(3), Background = Color(free < capacity / 10 ? "#FFA45B" : "#398BFF") });
            Card(Label($"{Format.Bytes(free)} free", 18, bold:true), bar, Pair("Used", Format.Bytes(used)), Pair("Capacity", Format.Bytes(capacity)));
            Map.Root = new MapItem(5, "Capacity", capacity, true, "#378FFF", [new(1,"Used",used,false,"#478FFF",[]), new(2,"Free",free,false,"#434854",[])]);
            Crumbs.Children.Add(Label($"{Format.Bytes(used)} used", 13, "#8BBEFF", true));
            Footer.Text = "Drive capacity only. Scan to see files and folders.";
        }
        else
        {
            ShowEmpty("Ready to scan", "Browse file sizes, search this folder and inspect its largest items.");
            Footer.Text = "Select Scan folder to build a local index.";
        }
        if (ntfs) Card(Label("Fast NTFS scan", 14, bold:true), Note("Reads the file table and uses the change journal for future updates. Windows will ask for administrator approval."));
        Card(Label(drive ? "Standard scan" : "Folder scan", 14, bold:true), Note("Uses your current permissions. Inaccessible locations are skipped. No elevation required."));
        Card(Label("Stored locally", 14, bold:true), Note("Orbit indexes names, paths, dates and sizes. It never moves or deletes your files."));
        if (ntfs) ActionRow("Fast NTFS scan…", () => Scan(true), true, enabled:_scan == null);
        ActionRow(drive ? "Standard scan" : "Scan folder", () => Scan(false), !ntfs, enabled:_scan == null);
        if (_scan == null && drive && ntfs) ActionRow("Scan and monitor…", () => Scan(true, watch:true), tip:"Updates from the NTFS journal every minute until stopped or Orbit closes.");
        if (_scan != null) ActionRow("Stop scan", Stop);
        if (!_showRight) { _showRight = true; FitPanels(); }
    }

    private void Inspect(Item item)
    {
        if (_summary == null || _focus == null) return;
        _selected = item;
        Map.HighlightId = item.Id;
        InspectorHeading.Text = "Inspector";
        Info.Children.Clear(); Actions.Children.Clear();
        var title = Label(item.Id == 5 ? Format.Title(_place.Volume) : item.Name, 15, bold:true);
        title.ToolTip = item.Name;
        var path = Note(item.Path); path.MaxHeight = 64;
        Card(title, path);
        Card(Label(Format.Bytes(item.Bytes), 21, bold:true), Pair("On disk", Format.Bytes(item.Allocated)), Pair("Of scan", Format.Share(item.Bytes, _summary.Bytes)));
        if (_summary.Skipped > 0) Card(Label("Limited access", 13, "#FFBB70", true), Note($"{_summary.Skipped:N0} locations skipped during this scan."));
        if (_tree.TryGetValue(item.Id, out var list) && list.Count > 0)
        {
            Section("Largest Children");
            var children = new StackPanel();
            foreach (var child in list.Take(3))
            {
                var row = ActionButton(child.Name, () => Enter(child), flat:true);
                row.HorizontalContentAlignment = HorizontalAlignment.Stretch; row.Padding = new(3,4,3,4);
                row.Content = Pair(child.Name + "  ", Format.Bytes(child.Bytes)); row.ToolTip = child.Path;
                children.Children.Add(row);
            }
            Card(children);
        }
        Section("Details");
        Card(Pair("Kind", Format.Kind(item)), Pair("Files", $"{item.Files:N0}"), Pair("Modified", Format.Date(item.ModifiedUtc)));
        if (item.IsDirectory && item.Id != _focus.Id) ActionRow("Open in map", () => Enter(item));
        ActionRow("Reveal in Explorer", () => Reveal(item));
        ActionRow(_review.ContainsKey(item.Path) ? "Remove from review list" : "Add to review list", () => ToggleReview(item), true);
        if (_place.Volume.Length == 2 && SupportsNtfs(_place.Volume))
        {
            if (_scan == null)
            {
                if (!_summary.Journal) ActionRow("Fast NTFS scan…", () => Scan(true));
                else ActionRow("Standard rescan…", () =>
                {
                    if (MessageBox.Show(this, "Replace this NTFS index with a standard scan? Protected folders will be skipped. This resets drive history and the journal checkpoint.", "Standard rescan", MessageBoxButton.OKCancel, MessageBoxImage.Information, MessageBoxResult.Cancel) == MessageBoxResult.OK) Scan(false);
                });
                ActionRow("Monitor changes…", () => Scan(true, watch:true), tip:"Refresh every minute while Orbit is open. Requires administrator approval.");
            }
            else ActionRow(_monitor != null ? "Stop monitoring" : "Stop scan", Stop);
        }
    }

    private void Reveal(Item item)
    {
        try
        {
            if (!File.Exists(item.Path) && !Directory.Exists(item.Path)) { Message("This item is missing or access is restricted."); return; }
            var explorer = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Windows), "explorer.exe");
            var args = item.Id == 5 ? $"\"{item.Path}\"" : $"/select,\"{item.Path}\"";
            Process.Start(new ProcessStartInfo(explorer, args) { UseShellExecute = false });
        }
        catch (Exception e) { Message(e.Message); }
    }

    private void ToggleReview(Item item)
    {
        if (!_review.Remove(item.Path)) _review[item.Path] = (_place.Volume, item);
        ReviewCount.Text = _review.Count == 0 ? "No items saved" : $"{_review.Count} saved for this session";
        Inspect(item);
    }
    private void ShowReview(object sender, RoutedEventArgs e)
    {
        var panel = new StackPanel { Margin = new(15) };
        panel.Children.Add(Note("Saved for this session only. Choose a path to inspect its folder. Orbit cannot delete files."));
        if (_review.Count == 0) panel.Children.Add(Note("Nothing saved yet. Select an item and choose Add to review list."));
        var dialog = new Window { Title = "Review list", Owner = this, WindowStartupLocation = WindowStartupLocation.CenterOwner,
            Width = 620, Height = 440, Background = Background, Foreground = Foreground,
            Content = new ScrollViewer { Content = panel, VerticalScrollBarVisibility = ScrollBarVisibility.Auto } };
        foreach (var (root, item) in _review.Values)
        {
            var row = ActionButton(item.Name, async () =>
            {
                dialog.Close();
                await Navigate(new(root, item.Id == 5 ? 5 : item.ParentId));
                int generation = _navigation;
                try
                {
                    var hit = await Task.Run(() => Catalog.Get(root, item.Id));
                    if (generation != _navigation) return;
                    if (!Same(hit.Path, item.Path)) { Message("The saved path has changed since it was added."); return; }
                    GridList.SelectedItem = GridList.Items.OfType<Row>().FirstOrDefault(r => r.Item.Id == hit.Id);
                    Inspect(hit);
                }
                catch (Exception err) { Message(err.Message); }
            }, flat:true);
            row.ToolTip = item.Path; row.Margin = new(0,6,0,0);
            row.HorizontalContentAlignment = HorizontalAlignment.Stretch; row.Content = Pair(item.Path, Format.Bytes(item.Bytes));
            panel.Children.Add(row);
        }
        dialog.ShowDialog();
    }
}
