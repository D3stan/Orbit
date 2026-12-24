using System.IO;
using System.Runtime.InteropServices;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Interop;
using System.Windows.Media;
using Orbit.Core;

namespace Orbit.Desktop;

public partial class CompareWindow : Window
{
    private const int Limit = 100;
    private readonly string _volume;
    private int _days = 7;
    private int _request;
    private ChangeRow[] _changes = [];

    public CompareWindow(string volume)
    {
        _volume = volume;
        InitializeComponent();
        Location.Text = volume.Length == 2 && volume[1] == ':' ? volume + @"\" : volume;
    }

    [DllImport("dwmapi.dll")]
    private static extern int DwmSetWindowAttribute(nint hwnd, int attribute, ref int value, int size);

    protected override void OnSourceInitialized(EventArgs e)
    {
        base.OnSourceInitialized(e);
        if (!OperatingSystem.IsWindowsVersionAtLeast(10, 0, 17763)) return;
        int enable = 1;
        int darkMode = OperatingSystem.IsWindowsVersionAtLeast(10, 0, 18985) ? 20 : 19;
        DwmSetWindowAttribute(new WindowInteropHelper(this).Handle, darkMode, ref enable, sizeof(int));
    }

    protected override void OnClosed(EventArgs e)
    {
        ++_request;
        base.OnClosed(e);
    }

    private async void OnLoaded(object sender, RoutedEventArgs e) => await LoadHistoryAsync();
    private async void RetryClicked(object sender, RoutedEventArgs e) => await LoadHistoryAsync();

    private async void IntervalChanged(object sender, RoutedEventArgs e)
    {
        if (!IsLoaded || sender is not RadioButton { Tag: string tag }) return;
        if (!int.TryParse(tag, out int days) || _days == days) return;
        _days = days;
        await LoadHistoryAsync();
    }

    private async Task LoadHistoryAsync()
    {
        // Growth is synchronous. Ignore results from an earlier interval or a closed dialog.
        int request = ++_request;
        int days = _days;
        _changes = [];
        Rows.ItemsSource = null;
        Dates.Visibility = Visibility.Collapsed;
        Note.Text = "";
        ShowMessage("Reading scan history…", "");
        try
        {
            var history = await Task.Run(() => Catalog.Growth(_volume, days, Limit));
            if (request != _request) return;

            if (history.CurrentDay <= 0)
            {
                ShowNoHistory();
                return;
            }
            if (history.BaselineDay <= 0 || history.BaselineDay >= history.CurrentDay)
            {
                ShowMessage("One more scan day needed",
                    $"Latest scan: {DateLabel(history.CurrentDay)} UTC. Scan this location again on a later UTC day to compare folder sizes. Orbit keeps one snapshot per day.");
                return;
            }

            Earlier.Text = DateLabel(history.BaselineDay);
            Latest.Text = DateLabel(history.CurrentDay);
            Dates.Visibility = Options.Visibility = SearchPanel.Visibility = Visibility.Visible;

            // Nested folders overlap. Only the root's own delta is a storage total.
            var root = history.Changes.FirstOrDefault(change => IsRoot(change.Path));
            Summary.Text = root is null ? "" : $"Overall change  {SignedSize(root.Delta)}";
            Summary.Foreground = Ink(root?.Delta ?? 0);

            var changes = history.Changes;
            if (changes.Count == 0)
            {
                ShowMessage("No size changes", "The recorded folder sizes were the same on both scan days.");
                return;
            }

            double largest = Math.Max(1, changes.Max(change => Math.Abs((double)change.Delta)));
            _changes = changes.Select(change => MakeRow(change, largest)).ToArray();
            ApplyFilter();
        }
        catch (FileNotFoundException) when (request == _request)
        {
            ShowNoHistory();
        }
        catch (Exception ex)
        {
            if (request != _request) return;
            ShowMessage("Couldn’t read scan history", ex.Message, retry: true);
        }
    }

    private void ShowNoHistory() => ShowMessage("No scan history yet",
        "Scan this location on two different UTC days to compare folder sizes.");

    private void ShowMessage(string title, string detail, bool retry = false)
    {
        Table.Visibility = Visibility.Collapsed;
        MessageTitle.Text = title;
        Detail.Text = detail;
        Retry.Visibility = retry ? Visibility.Visible : Visibility.Collapsed;
        Message.Visibility = Visibility.Visible;
    }

    private void FilterChanged(object sender, RoutedEventArgs e)
    {
        if (IsLoaded) ApplyFilter();
    }

    private void SearchChanged(object sender, TextChangedEventArgs e)
    {
        if (!IsLoaded) return;
        Hint.Visibility = SearchBox.Text.Length == 0 ? Visibility.Visible : Visibility.Collapsed;
        ApplyFilter();
    }

    private void OnPreviewKeyDown(object sender, KeyEventArgs e)
    {
        if (e.Key != Key.F || Keyboard.Modifiers != ModifierKeys.Control || !SearchBox.IsVisible) return;
        SearchBox.Focus();
        SearchBox.SelectAll();
        e.Handled = true;
    }

    private void ApplyFilter()
    {
        if (_changes.Length == 0) return;
        string query = SearchBox.Text.Trim();
        var results = _changes.Where(row =>
            (Grew.IsChecked != true || row.Side == 1) && (Shrank.IsChecked != true || row.Side == 0) &&
            row.Path.Contains(query, StringComparison.OrdinalIgnoreCase)).ToArray();
        Rows.ItemsSource = results;
        string scope = _changes.Length == Limit ? $"top {Limit}" : _changes.Length.ToString();
        Note.Text = $"{results.Length} of {scope} shown  ·  History includes the root and folders ≥ 1 MiB. A missing size may be below this threshold.";
        if (results.Length == 0)
        {
            ShowMessage("No matching changes", "Try another path or choose All changes.");
            return;
        }
        Message.Visibility = Visibility.Collapsed;
        Table.Visibility = Visibility.Visible;
        Rows.ScrollIntoView(results[0]);
    }

    private bool IsRoot(string path) => string.Equals(path.TrimEnd('\\', '/'), _volume.TrimEnd('\\', '/'),
        StringComparison.OrdinalIgnoreCase);

    private static string DateLabel(long day) => DateTime.UnixEpoch.AddDays(day).ToString("MMM d, yyyy");

    private Brush Ink(long delta) => (Brush)FindResource(delta > 0 ? "Increase" : delta < 0 ? "Decrease" : "Muted");

    private static string SignedSize(long value) => (value > 0 ? "+" : value < 0 ? "−" : "") + SizeText(value);

    private static string SizeText(long value)
    {
        string[] units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
        double size = Math.Abs((double)value);
        int unit = 0;
        while (size >= 1024) { size /= 1024; ++unit; }
        return $"{size:0.##} {units[unit]}";
    }

    private ChangeRow MakeRow(Change change, double largest)
    {
        bool grew = change.Delta > 0;
        bool root = IsRoot(change.Path);
        string path = change.Path.TrimEnd('\\', '/');
        string Size(long bytes) => !root && bytes == 0 ? "—" : SizeText(bytes);
        return new ChangeRow(change.Path, root ? Location.Text : Path.GetFileName(path),
            root ? "Scan root" : Path.GetDirectoryName(path) ?? "", Size(change.Previous), Size(change.Current),
            SignedSize(change.Delta), Ink(change.Delta), grew ? 1 : 0,
            grew ? HorizontalAlignment.Left : HorizontalAlignment.Right,
            Math.Max(2, 65 * Math.Abs((double)change.Delta) / largest));
    }

    private sealed record ChangeRow(string Path, string Name, string Parent, string Previous, string Current,
        string Net, Brush Ink, int Side, HorizontalAlignment Alignment, double BarWidth);
}
