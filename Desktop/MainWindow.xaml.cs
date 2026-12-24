using Microsoft.Win32;
using Orbit.Core;
using System.ComponentModel;
using System.IO;
using System.Runtime.InteropServices;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Interop;
using System.Windows.Media;
using System.Windows.Threading;

namespace Orbit.Desktop;

public partial class MainWindow : Window
{
    private static readonly string[] Palette = ["#488DFF", "#39C5BC", "#9678FF", "#63C781", "#FFA45B", "#E46899", "#47B6F2", "#E0C45C"];
    private sealed record Place(string Volume, long Id = 5);
    private Place _place = new("C:");
    private readonly Stack<Place> _back = new(), _forward = new();
    private IReadOnlyList<Summary> _summaries = [];
    private Summary? _summary;
    private Item? _focus, _selected;
    private readonly Dictionary<long, Item> _items = [];
    private readonly Dictionary<long, string> _colors = [];
    private IReadOnlyDictionary<long, IReadOnlyList<Item>> _tree = new Dictionary<long, IReadOnlyList<Item>>();
    private IReadOnlyList<Item> _contents = [];
    private int _navigation, _lookup;
    private CancellationTokenSource? _scan;
    private string? _monitor;
    private bool _closing;
    private readonly DispatcherTimer _searchTimer = new() { Interval = TimeSpan.FromMilliseconds(300) };
    private readonly BrushConverter _converter = new();
    private Brush Color(string value) => (Brush)_converter.ConvertFromString(value)!;
    private Style StyleOf(string name) => (Style)FindResource(name);
    private static bool Same(string a, string b) => string.Equals(a, b, StringComparison.Ordinal);
    private static string Absolute(string root) => root.Length == 2 ? root + "\\" : root;

    [DllImport("dwmapi.dll")]
    private static extern int DwmSetWindowAttribute(IntPtr hwnd, int attr, ref int value, int size);

    public MainWindow()
    {
        InitializeComponent();
        SourceInitialized += (_, _) => { int enabled = 1; DwmSetWindowAttribute(new WindowInteropHelper(this).Handle, 20, ref enabled, 4); };
        Width = Math.Min(Width, SystemParameters.WorkArea.Width * .95);
        Height = Math.Min(Height, SystemParameters.WorkArea.Height * .94);
        SizeChanged += (_, _) => FitPanels();
        Map.Hovered += ShowHover;
        Map.Selected += item =>
        {
            if (!_items.TryGetValue(item.Id, out var hit)) return;
            var row = GridList.Items.OfType<Row>().FirstOrDefault(r => r.Item.Id == hit.Id);
            GridList.SelectedItem = row;
            if (row != null) GridList.ScrollIntoView(row);
            Inspect(hit);
        };
        Map.Activated += item =>
        {
            if (_focus == null) return;
            if (item.Id == _focus.Id) GoUp(this, new());
            else if (_items.TryGetValue(item.Id, out var hit)) Enter(hit);
        };
        _searchTimer.Tick += (_, _) => { _searchTimer.Stop(); Populate(); };
        GridList.SizeChanged += (_, _) =>
        {
            GridList.Columns[4].Visibility = GridList.ActualWidth >= 625 ? Visibility.Visible : Visibility.Collapsed;
            GridList.Columns[2].Visibility = GridList.ActualWidth >= 480 ? Visibility.Visible : Visibility.Collapsed;
        };
    }

    private async void OnLoaded(object sender, RoutedEventArgs e)
    {
        try
        {
            _summaries = await Task.Run(Catalog.Volumes);
            var initial = _summaries.MaxBy(s => s.Scanned)?.Volume ?? Path.GetPathRoot(Environment.SystemDirectory)![..2];
            await Navigate(new(initial), false);
        }
        catch (Exception ex) { Message(ex.Message); }
    }

    private async Task Navigate(Place target, bool remember = true, bool preserveQuery = false)
    {
        int generation = ++_navigation;
        try
        {
            if (remember && target != _place) { _back.Push(_place); _forward.Clear(); }
            _place = target;
            _summary = _summaries.FirstOrDefault(s => Same(s.Volume, target.Volume));
            _focus = _selected = null;
            _items.Clear(); _colors.Clear(); _contents = [];
            _tree = new Dictionary<long, IReadOnlyList<Item>>();
            if (preserveQuery) { ++_lookup; _offset = 0; } else ResetQuery();
            BeforeScan.Visibility = _summary == null && _scan == null ? Visibility.Visible : Visibility.Collapsed;
            Paging.Visibility = Visibility.Collapsed;
            GridList.ItemsSource = null;
            Map.Root = null; Map.HighlightId = null; HoverBox.Visibility = Visibility.Collapsed;
            Crumbs.Children.Clear(); Stats.Children.Clear(); Info.Children.Clear(); Actions.Children.Clear();
            Empty.Visibility = Visibility.Collapsed;
            if (_scan == null) StatusBox.Visibility = Visibility.Collapsed;
            Back.IsEnabled = _back.Count > 0; Forward.IsEnabled = _forward.Count > 0;
            Up.IsEnabled = target.Id != 5;
            Compare.IsEnabled = Scope.IsEnabled = Query.IsEnabled = Filters.IsEnabled = _summary != null;
            Heading.Text = Format.Title(target.Volume); Subheading.Text = Absolute(target.Volume); Subheading.ToolTip = Subheading.Text;
            WhenLabel.Text = ""; When.Text = ""; Footer.Text = "";
            Sidebar();
            if (_summary == null) { Overview(target.Volume); return; }
            Footer.Text = "Reading index…";
            var page = await Task.Run(() =>
            {
                var item = Catalog.Get(target.Volume, target.Id);
                var parents = new List<Item> { item };
                var visited = new HashSet<long> { item.Id };
                while (item.Id != 5 && item.ParentId != 0 && visited.Add(item.ParentId) && parents.Count < 40)
                {
                    item = Catalog.Get(target.Volume, item.ParentId);
                    parents.Add(item);
                }
                return (parents, children: Catalog.Browse(target.Volume, target.Id, PageSize + 1), tree: Catalog.Tree(target.Volume, target.Id));
            });
            if (generation != _navigation) return;
            _focus = page.parents[0]; _contents = page.children; _tree = page.tree;
            Heading.Text = target.Id == 5 ? Format.Title(target.Volume) : _focus.Name;
            Subheading.Text = _focus.Path; Subheading.ToolTip = _focus.Path;
            WhenLabel.Text = _summary.Journal ? "NTFS journal  ·  Last updated" : "Last updated";
            When.Text = Format.Date(_summary.Scanned);
            Metric("Scanned", Format.Bytes(_focus.Bytes)); Metric("Files", $"{_focus.Files:N0}"); Metric("Skipped", $"{_summary.Skipped:N0}");
            page.parents.Reverse();
            foreach (var ancestor in page.parents.Take(1).Concat(page.parents.Skip(1).TakeLast(2)))
            {
                if (Crumbs.Children.Count > 0) Crumbs.Children.Add(Label("›", 14, "#818895"));
                var chip = ActionButton(ancestor.Id == 5 ? Format.Title(target.Volume) : ancestor.Name, () => _ = Navigate(new(target.Volume, ancestor.Id)), flat:true);
                chip.MaxWidth = 118; chip.ToolTip = ancestor.Path; chip.FontSize = 12;
                chip.Foreground = Color(ancestor.Id == target.Id ? "#F1F3F9" : "#A2A6B1");
                Crumbs.Children.Add(chip);
            }
            Map.Root = Branch(_focus, 0, "#448DFF");
            if (_focus.Bytes == 0) ShowEmpty("No measured data", "This folder is empty or its contents could not be read.");
            Inspect(_focus);
            Populate();
        }
        catch (Exception ex)
        {
            if (generation != _navigation) return;
            if (target.Id != 5) await Navigate(new(target.Volume), false);
            Message(ex.Message);
        }
    }

    private MapItem Branch(Item item, int depth, string color)
    {
        _items[item.Id] = item; _colors[item.Id] = color;
        var parts = new List<MapItem>();
        if (depth < 8 && _tree.TryGetValue(item.Id, out var children))
            foreach (var child in children)
                if (!_items.ContainsKey(child.Id)) parts.Add(Branch(child, depth + 1, depth == 0 ? Palette[parts.Count % Palette.Length] : color));
        return new(item.Id, depth == 0 ? Heading.Text : item.Name, item.Bytes, item.IsDirectory, color, parts);
    }

    private void ShowEmpty(string title, string text)
    {
        Map.Root = null; EmptyTitle.Text = title; EmptyNote.Text = text; Empty.Visibility = Visibility.Visible;
    }

    private void ShowHover(MapItem? item)
    {
        HoverBox.Visibility = item == null || Map.Treemap ? Visibility.Collapsed : Visibility.Visible;
        if (item == null) return;
        HoverTitle.Text = item.Name;
        HoverSize.Text = $"{Format.Bytes(item.Bytes)}  ·  {Format.Share(item.Bytes, Map.Root?.Bytes ?? 0)}";
    }

    private void Enter(Item item)
    {
        if (item.IsDirectory) _ = Navigate(new(_place.Volume, item.Id));
        else Inspect(item);
    }

    private void GoBack(object sender, RoutedEventArgs e)
    {
        if (!_back.TryPop(out var target)) return;
        _forward.Push(_place); _ = Navigate(target, false);
    }
    private void GoForward(object sender, RoutedEventArgs e)
    {
        if (!_forward.TryPop(out var target)) return;
        _back.Push(_place); _ = Navigate(target, false);
    }
    private void GoUp(object sender, RoutedEventArgs e)
    {
        if (_focus is { Id: not 5, ParentId: > 0 }) _ = Navigate(new(_place.Volume, _focus.ParentId));
    }
    private void SetMap(object sender, RoutedEventArgs e)
    {
        Map.Treemap = sender == Tiles;
        Sun.Background = Map.Treemap ? Brushes.Transparent : Color("#424650");
        Tiles.Background = !Map.Treemap ? Brushes.Transparent : Color("#424650");
    }
    private void CompareClick(object sender, RoutedEventArgs e)
    {
        if (_summary != null) new CompareWindow(_place.Volume) { Owner = this }.ShowDialog();
    }
    private void ChooseFolder(object sender, RoutedEventArgs e)
    {
        var picker = new OpenFolderDialog { Title = "Choose a folder to scan", Multiselect = false };
        if (picker.ShowDialog(this) != true) return;
        try
        {
            var path = Storage.Normalize(picker.FolderName);
            _ = Navigate(new(path));
            if (_summary == null && path.Length > 2) Scan(false);
        }
        catch (Exception ex) { Message(ex.Message); }
    }

    private void OnKey(object sender, KeyEventArgs e)
    {
        var key = e.Key == Key.System ? e.SystemKey : e.Key;
        switch (key, Keyboard.Modifiers)
        {
            case (Key.Left, ModifierKeys.Alt): GoBack(this, e); break;
            case (Key.Right, ModifierKeys.Alt): GoForward(this, e); break;
            case (Key.Up, ModifierKeys.Alt): GoUp(this, e); break;
            case (Key.F, ModifierKeys.Control): Query.Focus(); Query.SelectAll(); break;
            case (Key.O, ModifierKeys.Control) when _scan == null: ChooseFolder(this, e); break;
            case (Key.F5, ModifierKeys.None) when _scan == null: RefreshClick(this, e); break;
            case (Key.Escape, ModifierKeys.None): ResetQuery(); Populate(); break;
            default: return;
        }
        e.Handled = true;
    }

    private bool _showLeft = true, _showRight = true;
    private void ToggleLeft(object sender, RoutedEventArgs e) { _showLeft = !_showLeft; FitPanels(); }
    private void ToggleRight(object sender, RoutedEventArgs e) { _showRight = !_showRight; FitPanels(); }
    private void FitPanels()
    {
        LeftColumn.Width = new(_showLeft ? Math.Clamp(ActualWidth * .174, 184, 265) : 0);
        RightColumn.Width = new(_showRight ? Math.Clamp(ActualWidth * .222, 235, 350) : 0);
    }
    private void OnClosing(object? sender, CancelEventArgs e)
    {
        _closing = true; _scan?.Cancel(); _searchTimer.Stop();
    }
}
