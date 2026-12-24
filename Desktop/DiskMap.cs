using System.Globalization;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Automation.Peers;
using System.Windows.Automation.Provider;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Media.Animation;

namespace Orbit.Desktop;

/// <summary>A retained drawing of the current folder. The host owns navigation and file selection.</summary>
public sealed partial class DiskMap : FrameworkElement
{
    public static readonly DependencyProperty RootProperty = DependencyProperty.Register(
        nameof(Root), typeof(MapItem), typeof(DiskMap), new FrameworkPropertyMetadata(null, ResetMap));
    public static readonly DependencyProperty TreemapProperty = DependencyProperty.Register(
        nameof(Treemap), typeof(bool), typeof(DiskMap), new FrameworkPropertyMetadata(false, ResetMap));
    public static readonly DependencyProperty HighlightIdProperty = DependencyProperty.Register(
        nameof(HighlightId), typeof(long?), typeof(DiskMap),
        new FrameworkPropertyMetadata(null, FrameworkPropertyMetadataOptions.AffectsRender));

    public MapItem? Root { get => (MapItem?)GetValue(RootProperty); set => SetValue(RootProperty, value); }
    public bool Treemap { get => (bool)GetValue(TreemapProperty); set => SetValue(TreemapProperty, value); }
    public long? HighlightId { get => (long?)GetValue(HighlightIdProperty); set => SetValue(HighlightIdProperty, value); }
    public event Action<MapItem?>? Hovered;
    public event Action<MapItem>? Selected;
    public event Action<MapItem>? Activated;

    private readonly record struct Sector(double Inner, double Outer, double Start, double Sweep)
    {
        public bool Contains(double radius, double angle) =>
            radius >= Inner && radius <= Outer && angle >= Start && angle < Start + Sweep;
    }

    private sealed record Region(MapItem Item, Geometry Shape, int Parent, Sector Sector)
    {
        public Rect Bounds { get; } = Shape.Bounds;
    }

    private readonly List<Region> _regions = [];
    private readonly Dictionary<long, int> _byId = [];
    private DrawingGroup? _drawing, _hover, _fade;
    private int _pointed = -1;
    private Point _pointer;
    private long? _keyboardId, _lastClick;
    private double _pixelsPerDip;

    private static readonly SolidColorBrush BackgroundInk = Ink(0x17181C);
    private static readonly SolidColorBrush Primary = Ink(0xF5F6FA);
    private static readonly SolidColorBrush Secondary = Ink(0xA9AEBB);
    private static readonly Pen Outline = Frozen(new Pen(Primary, 1.8) { LineJoin = PenLineJoin.Round });
    private static readonly Pen Contrast = Frozen(new Pen(Ink(0x08090F, 145), 3.2) { LineJoin = PenLineJoin.Round });
    private static readonly Brush Shine = Ink(0xFFFFFF, 36);
    private static readonly Brush CardFill = Ink(0x26272C, 250);
    private static readonly Pen CardEdge = Frozen(new Pen(Ink(0xFFFFFF, 36), 1));
    private static readonly Typeface LabelFace = new("Segoe UI Variable Text, Segoe UI");
    private static readonly Typeface StrongFace = new(new FontFamily("Segoe UI Variable Display, Segoe UI"),
        FontStyles.Normal, FontWeights.SemiBold, FontStretches.Normal);

    public DiskMap()
    {
        ClipToBounds = true;
        Focusable = true;
        TextOptions.SetTextFormattingMode(this, TextFormattingMode.Ideal);
        AutomationProperties.SetLiveSetting(this, AutomationLiveSetting.Polite);
    }

    private static void ResetMap(DependencyObject sender, DependencyPropertyChangedEventArgs e)
    {
        var map = (DiskMap)sender;
        if (e.Property == RootProperty && map._keyboardId.HasValue && map.Root is { } root)
            map._keyboardId = root.Id;
        map._lastClick = null;
        map.DropDrawing();
        map.Announce();
    }

    protected override Size MeasureOverride(Size availableSize) =>
        new(Math.Min(availableSize.Width, 420), Math.Min(availableSize.Height, 320));

    protected override void OnRenderSizeChanged(SizeChangedInfo sizeInfo)
    {
        base.OnRenderSizeChanged(sizeInfo);
        DropDrawing();
    }

    protected override void OnDpiChanged(DpiScale oldDpi, DpiScale newDpi)
    {
        base.OnDpiChanged(oldDpi, newDpi);
        DropDrawing();
    }

    private void DropDrawing()
    {
        _drawing = _hover = _fade = null;
        _regions.Clear();
        _byId.Clear();
        if (_pointed >= 0)
        {
            _pointed = -1;
            Cursor = null;
            Hovered?.Invoke(null);
        }
        InvalidateVisual();
    }

    private int AddRegion(MapItem item, Geometry shape, int parent, Sector sector = default)
    {
        int index = _regions.Count;
        _byId[item.Id] = index;
        _regions.Add(new Region(item, Frozen(shape), parent, sector));
        return index;
    }

    protected override void OnRender(DrawingContext dc)
    {
        base.OnRender(dc);
        dc.DrawRectangle(BackgroundInk, null, new Rect(RenderSize));
        if (Root is not { } root || Math.Min(ActualWidth, ActualHeight) < 16) return;

        if (_drawing == null)
        {
            _pixelsPerDip = VisualTreeHelper.GetDpi(this).PixelsPerDip;
            _drawing = new DrawingGroup();
            using (var content = _drawing.Open())
            {
                if (Treemap)
                    DrawTreemap(content, root);
                else
                    DrawSunburst(content, root);
            }
            _drawing.Freeze();
        }
        dc.DrawDrawing(_drawing);

        int highlighted = IndexOf(HighlightId);
        // The inspector defaults to the entire focused folder. Its treemap
        // region encloses every tile; only accent an explicit child selection.
        if (highlighted > 0 && highlighted != _pointed) Mark(dc, _regions[highlighted].Shape, true);
        if (_fade != null) dc.DrawDrawing(_fade);
        if (_hover != null) dc.DrawDrawing(_hover);
        int key = IndexOf(_keyboardId);
        if (IsKeyboardFocused && key >= 0)
        {
            Mark(dc, _regions[key].Shape, false);
            DrawReadout(dc, key, _regions[key].Bounds.TopLeft);
        }
    }

    private int IndexOf(long? id) => id.HasValue && _byId.TryGetValue(id.Value, out int i) ? i : -1;

    private int Hit(Point point)
    {
        if (_regions.Count == 0) return -1;
        if (_regions[0].Shape is EllipseGeometry hub)
        {
            // Divide each narrow seam between its neighbors. Crossing one should
            // never cause a spurious leave/re-enter or a flash of the readout.
            Vector delta = point - hub.Center;
            double radius = delta.Length;
            if (radius <= hub.RadiusX) return 0;
            double angle = Math.Atan2(delta.X, -delta.Y);
            if (angle < 0) angle += Math.Tau;
            for (int i = 1; i < _regions.Count; i++)
                if (_regions[i].Sector.Contains(radius, angle)) return i;
            return -1;
        }

        // A treemap child's drawing covers part of its parent's hit area.
        // The treemap root is only a keyboard target. Its narrow gutters should
        // never accidentally navigate up when the user misses a tile by a pixel.
        for (int i = _regions.Count - 1; i >= 1; i--)
        {
            var region = _regions[i];
            if (region.Bounds.Contains(point) && region.Shape.FillContains(point)) return i;
        }
        return -1;
    }

    private static void Mark(DrawingContext dc, Geometry shape, bool brighten)
    {
        dc.DrawGeometry(null, Contrast, shape);
        dc.DrawGeometry(brighten ? Shine : null, Outline, shape);
    }

    private void DrawReadout(DrawingContext dc, int index, Point anchor)
    {
        if (ActualWidth < 205 || ActualHeight < 165 || Root is not { } root) return;
        var item = _regions[index].Item;
        double width = Math.Clamp(ActualWidth * 0.26, 178, 236);
        const double height = 77, margin = 12;
        double x = margin, y = margin;
        if (anchor.X < width + 2 * margin && anchor.Y < height + 2 * margin)
        {
            if (ActualWidth >= 2 * width + 3 * margin) x = ActualWidth - width - margin;
            else y = ActualHeight - height - margin;
        }
        var card = new Rect(x, y, width, height);
        dc.DrawRoundedRectangle(CardFill, CardEdge, card, 9, 9);
        var kind = index == 0 ? "Current folder" : item.IsDirectory ? "Folder" : "File";
        dc.DrawText(Text(kind, LabelFace, 11, Secondary, width - 24), new Point(x + 12, y + 8));
        var name = Text(item.Name, StrongFace, 13, Primary, width - 24);
        dc.DrawText(name, new Point(x + 12, y + 26));
        string details = index == 0 ? "Go up one level" : FormatSize(item.Bytes);
        if (index > 0 && root.Bytes > 0)
        {
            double percentage = 100d * item.Bytes / root.Bytes;
            if (percentage <= 100) details += percentage < 0.1 ? "   ·   <0.1%" : $"   ·   {percentage:0.#}%";
        }
        dc.DrawText(Text(details, LabelFace, 12, Secondary, width - 24), new Point(x + 12, y + 48));
    }

    private static void Fade(DrawingGroup layer, double to)
    {
        if (!SystemParameters.ClientAreaAnimation)
        {
            layer.Opacity = to;
            return;
        }
        layer.BeginAnimation(DrawingGroup.OpacityProperty, new DoubleAnimation(layer.Opacity, to,
            TimeSpan.FromMilliseconds(115)) { DecelerationRatio = 0.85 });
    }

    private void PointAt(int index)
    {
        if (index == _pointed) return;
        _pointed = index;
        _fade = _hover;
        if (_fade != null) Fade(_fade, 0);
        _hover = null;
        if (index >= 0)
        {
            _hover = new DrawingGroup { Opacity = 0 };
            using (var dc = _hover.Open())
            {
                Mark(dc, _regions[index].Shape, true);
                // Orbit presents the radial readout beside the chart via Hovered.
                // The treemap and standalone controls supply their own readout.
                if (Treemap || Hovered == null) DrawReadout(dc, index, _pointer);
            }
            Fade(_hover, 1);
        }
        Cursor = index >= 0 ? Cursors.Hand : null;
        InvalidateVisual();
        Hovered?.Invoke(index >= 0 ? _regions[index].Item : null);
    }

    protected override void OnMouseMove(MouseEventArgs e)
    {
        base.OnMouseMove(e);
        if (_keyboardId.HasValue)
        {
            _keyboardId = null;
            InvalidateVisual();
        }
        _pointer = e.GetPosition(this);
        PointAt(Hit(_pointer));
    }

    protected override void OnMouseLeave(MouseEventArgs e)
    {
        base.OnMouseLeave(e);
        PointAt(-1);
    }

    protected override void OnMouseLeftButtonDown(MouseButtonEventArgs e)
    {
        base.OnMouseLeftButtonDown(e);
        int index = Hit(e.GetPosition(this));
        if (index < 0) return;
        e.Handled = true;
        Click(_regions[index].Item, e.ClickCount);
    }

    private void Click(MapItem item, int count)
    {
        Focus();
        _keyboardId = null;
        bool twice = count == 2 && _lastClick == item.Id;
        _lastClick = item.Id;
        if (item.Id == Root?.Id)
        {
            if (count == 1) Activated?.Invoke(item);
        }
        else if (twice)
        {
            if (item.IsDirectory) Activated?.Invoke(item);
        }
        else SelectItem(item);
    }

    private void SelectItem(MapItem item)
    {
        SetCurrentValue(HighlightIdProperty, item.Id);
        Selected?.Invoke(item);
    }

    private int KeyboardIndex => Math.Max(0, IndexOf(_keyboardId ?? HighlightId));

    protected override void OnGotKeyboardFocus(KeyboardFocusChangedEventArgs e)
    {
        base.OnGotKeyboardFocus(e);
        if (_regions.Count > 0 && Mouse.LeftButton != MouseButtonState.Pressed)
            ShowFocus(KeyboardIndex);
    }

    protected override void OnLostKeyboardFocus(KeyboardFocusChangedEventArgs e)
    {
        base.OnLostKeyboardFocus(e);
        _keyboardId = null;
        InvalidateVisual();
    }

    private void ShowFocus(int index)
    {
        _keyboardId = _regions[index].Item.Id;
        PointAt(-1);
        InvalidateVisual();
        Announce();
    }

    protected override void OnKeyDown(KeyEventArgs e)
    {
        base.OnKeyDown(e);
        if (_regions.Count == 0 || Root is not { } root || Keyboard.Modifiers != ModifierKeys.None) return;
        int i = KeyboardIndex;
        var current = _regions[i];
        switch (e.Key)
        {
            case Key.Home: ShowFocus(0); break;
            case Key.End: ShowFocus(_regions.Count - 1); break;
            case Key.Left: ShowFocus(Math.Max(0, i - 1)); break;
            case Key.Right: ShowFocus(Math.Min(_regions.Count - 1, i + 1)); break;
            case Key.Up: ShowFocus(Math.Max(0, current.Parent)); break;
            case Key.Down:
                if (i + 1 < _regions.Count && _regions[i + 1].Parent == i) ShowFocus(i + 1);
                break;
            case Key.Space: SelectItem(current.Item); break;
            case Key.Enter: InvokeCurrent(); break;
            case Key.Back: Activated?.Invoke(root); break;
            default: return;
        }
        e.Handled = true;
    }

    private void InvokeCurrent()
    {
        if (_regions.Count == 0) return;
        var item = _regions[KeyboardIndex].Item;
        if (item.IsDirectory || item.Id == Root?.Id) Activated?.Invoke(item);
        else SelectItem(item);
    }

    private void Announce() => UIElementAutomationPeer.FromElement(this)?.RaiseAutomationEvent(AutomationEvents.LiveRegionChanged);
    protected override AutomationPeer OnCreateAutomationPeer() => new MapPeer(this);

    private sealed class MapPeer(DiskMap map) : FrameworkElementAutomationPeer(map), IInvokeProvider
    {
        protected override string GetClassNameCore() => nameof(DiskMap);
        protected override string GetNameCore()
        {
            var item = map._regions.Count > 0 ? map._regions[map.KeyboardIndex].Item : map.Root;
            var view = map.Treemap ? "Disk treemap" : "Disk sunburst";
            return item == null ? view : $"{view}: {item.Name}, {FormatSize(item.Bytes)}";
        }
        protected override string GetHelpTextCore() =>
            "Left and right move between items. Up and down move to a parent or child. Space selects. Enter opens. Backspace goes up.";
        public override object? GetPattern(PatternInterface pattern) => pattern == PatternInterface.Invoke ? this : base.GetPattern(pattern);
        public void Invoke() => map.Dispatcher.InvokeAsync(map.InvokeCurrent);
    }

    private static T Frozen<T>(T value) where T : Freezable
    {
        value.Freeze();
        return value;
    }

    private static SolidColorBrush Ink(int rgb, byte alpha = 255) => Frozen(new SolidColorBrush(
        Color.FromArgb(alpha, (byte)(rgb >> 16), (byte)(rgb >> 8), (byte)rgb)));

    private static readonly string[] Units = ["B", "KB", "MB", "GB", "TB", "PB", "EB"];
    private static string FormatSize(double bytes)
    {
        double size = Math.Max(0, bytes);
        int unit = 0;
        while (size >= 1024 && unit < Units.Length - 1) { size /= 1024; unit++; }
        return $"{size:0.##} {Units[unit]}";
    }

    private FormattedText Text(string text, Typeface font, double size, Brush ink, double width) => new(
        text.ReplaceLineEndings(" "), CultureInfo.CurrentCulture, FlowDirection.LeftToRight, font, size, ink, _pixelsPerDip)
    {
        MaxLineCount = 1,
        MaxTextWidth = Math.Max(1, width),
        Trimming = TextTrimming.CharacterEllipsis
    };
}
