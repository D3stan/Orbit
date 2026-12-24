using System.Globalization;
using System.Windows;
using System.Windows.Media;

namespace Orbit.Desktop;

public sealed partial class DiskMap
{
    private const int MaxRegions = 5000;
    private readonly record struct Slice(MapItem? Item, double Weight, double Bytes);

    // Preserve the area of omitted children. A scanner may return only the largest N
    // entries, or a parent total that has changed since its children were measured.
    private static List<Slice> Slices(MapItem parent, double minimumFraction, int budget)
    {
        double known = 0;
        foreach (var item in parent.Children) known += Math.Max(0, item.Bytes);
        double total = Math.Max(known, parent.Bytes);
        var slices = new List<Slice>();
        if (total <= 0) return slices;
        double remaining = total;
        foreach (var item in parent.Children)
        {
            if (item.Bytes <= 0 || item.Bytes < total * minimumFraction) continue;
            slices.Add(new Slice(item, item.Bytes / total, item.Bytes));
            remaining -= item.Bytes;
        }
        slices = slices.OrderByDescending(s => s.Weight).ToList();
        if (slices.Count > budget)
        {
            for (int i = budget; i < slices.Count; i++) remaining += slices[i].Bytes;
            slices.RemoveRange(budget, slices.Count - budget);
        }
        if (remaining > total * 1e-10)
        {
            // The omitted files can outweigh even the largest visible folder. Keep
            // them in size order too, as required by the squarified layout.
            var other = new Slice(null, remaining / total, remaining);
            int before = slices.FindIndex(s => s.Weight < other.Weight);
            slices.Insert(before < 0 ? slices.Count : before, other);
        }
        return slices;
    }

    private static Color ParseColor(string hex)
    {
        var value = hex.AsSpan().Trim().TrimStart('#');
        if (value.Length == 3 && uint.TryParse(value, NumberStyles.HexNumber, CultureInfo.InvariantCulture, out var shortRgb))
            return Color.FromRgb((byte)((shortRgb >> 8) * 17), (byte)(((shortRgb >> 4) & 15) * 17), (byte)((shortRgb & 15) * 17));
        if ((value.Length == 6 || value.Length == 8) &&
            uint.TryParse(value, NumberStyles.HexNumber, CultureInfo.InvariantCulture, out var rgb))
            return Color.FromRgb((byte)(rgb >> 16), (byte)(rgb >> 8), (byte)rgb);
        return Color.FromRgb(93, 146, 248);
    }

    private static Color Mix(Color from, Color to, double fraction)
    {
        byte Blend(byte a, byte b) => (byte)Math.Round(a + (b - a) * fraction);
        return Color.FromRgb(Blend(from.R, to.R), Blend(from.G, to.G), Blend(from.B, to.B));
    }

    // Siblings retain a recognizable common hue, even with thousands of small files.
    private static Color Tint(Color family, int depth, int sibling)
    {
        if (depth == 1) return family;
        double variation = (sibling * 0.618034 + 0.25) % 1;
        double lift = (depth - 1) * 0.05 + variation * 0.115;
        var light = Mix(family, Colors.White, lift);
        // Shift each sibling slightly toward a neighboring hue without losing
        // its top-level color, including when there are many tiles at one depth.
        var neighbor = variation < 0.5 ? Color.FromRgb(light.G, light.B, light.R)
            : Color.FromRgb(light.B, light.R, light.G);
        return Mix(light, neighbor, Math.Abs(variation - 0.5) * 0.24);
    }

    private static Brush Gradient(Color color) => Frozen(new LinearGradientBrush(
        Mix(color, Colors.White, 0.074), Mix(color, BackgroundInk.Color, 0.06), new Point(0.21, 0), new Point(0.79, 1)));

    private void DrawSunburst(DrawingContext dc, MapItem root)
    {
        Point center = new(ActualWidth / 2, ActualHeight / 2);
        double radius = Math.Min(center.X, center.Y) * 0.935;
        int capacity = Math.Clamp((int)(radius / 24), 2, 6);
        int levels = Math.Max(1, VisibleDepth(root, capacity, Math.Max(1, root.Bytes / (radius * 4))));
        double hole = Math.Clamp(Math.Max(48, radius * (levels < 3 ? 0.37 : 0.262)), radius * 0.25, radius * 0.52);
        double step = (radius - hole) / levels;
        double gap = Math.Min(step * 0.11, Math.Clamp(radius * 0.0105, 1.4, 2.5));
        int hub = AddRegion(root, new EllipseGeometry(center, hole, hole), -1);
        if (root.Bytes > 0 || root.Children.Any(item => item.Bytes > 0))
            Ring(hub, 1, 0, Math.Tau, default);
        else
            dc.DrawGeometry(Ink(0x25272E), null, Arc(center, hole + gap, Math.Min(radius, hole + 12), 0, Math.Tau, 0));

        DrawTotal(dc, root, center, hole);

        void Ring(int parent, int depth, double start, double sweep, Color family)
        {
            double inner = hole + step * (depth - 1) + gap * 0.5;
            double outer = hole + step * depth - gap * 0.5;
            int budget = (int)(sweep / Math.Tau * (MaxRegions - 1) / levels);
            var slices = Slices(_regions[parent].Item, (gap + 0.8) / (sweep * outer), budget);
            int sibling = 0;
            foreach (var slice in slices)
            {
                double angle = sweep * slice.Weight;
                if (angle * outer > 0.65)
                {
                    var arc = Arc(center, inner, outer, start, angle, gap * 0.86);
                    if (slice.Item is { } item)
                    {
                        Color hue = depth == 1 ? ParseColor(item.ColorHex) : family;
                        int index = AddRegion(item, arc, parent, new Sector(inner - gap / 2, outer + gap / 2, start, angle));
                        dc.DrawGeometry(Gradient(Tint(hue, depth, sibling++)), null, arc);
                        if (depth < levels && item.Children.Count > 0)
                            Ring(index, depth + 1, start, angle, hue);
                    }
                    else
                    {
                        var muted = depth == 1 ? Secondary.Color : family;
                        dc.DrawGeometry(Gradient(Mix(BackgroundInk.Color, muted, 0.31)), null, arc);
                    }
                }
                start += angle;
            }
        }
    }

    private void DrawTotal(DrawingContext dc, MapItem root, Point center, double radius)
    {
        if (radius < 23) return;
        double width = radius * 1.8;
        double typeSize = Math.Clamp(radius * 0.32, 9, 26);
        var number = Text(FormatSize(root.Bytes), StrongFace, typeSize, Primary, 1000);
        if (number.Width > width) number.SetFontSize(typeSize * 0.99 * width / number.Width);
        number.MaxTextWidth = width;
        number.TextAlignment = TextAlignment.Center;
        var name = Text(root.Name, LabelFace, Math.Clamp(radius * 0.215, 8, 15), Secondary, width * 0.9);
        name.TextAlignment = TextAlignment.Center;
        double y = center.Y - (number.Height + name.Height) / 2;
        dc.DrawText(number, new Point(center.X - width / 2, y));
        dc.DrawText(name, new Point(center.X - name.MaxTextWidth / 2, y + number.Height));
    }

    private static int VisibleDepth(MapItem parent, int limit, double minimum)
    {
        int depth = 0;
        foreach (var child in parent.Children)
        {
            if (child.Bytes < minimum) continue;
            depth = Math.Max(depth, 1 + (limit == 1 ? 0 : VisibleDepth(child, limit - 1, minimum)));
            if (depth >= limit) break;
        }
        return depth;
    }

    // Measure the angular inset separately at the inner and outer edge for an even seam.
    private static StreamGeometry Arc(Point center, double inner, double outer, double start, double sweep, double gap)
    {
        Point At(double r, double t) => new(center.X + r * Math.Sin(t), center.Y - r * Math.Cos(t));
        var path = new StreamGeometry();
        using var context = path.Open();
        if (sweep >= Math.Tau - 1e-9)
        {
            // Two semicircles avoid a hairline at twelve o'clock for single-child directories.
            foreach (double radius in new[] { outer, inner })
            {
                Size size = new(radius, radius);
                context.BeginFigure(At(radius, 0), true, true);
                context.ArcTo(At(radius, Math.PI), size, 0, false, SweepDirection.Clockwise, true, true);
                context.ArcTo(At(radius, 0), size, 0, false, SweepDirection.Clockwise, true, true);
            }
            return path;
        }
        double a = Math.Min(sweep * 0.27, gap / (2 * inner));
        double b = Math.Min(sweep * 0.27, gap / (2 * outer));
        double end = start + sweep;
        context.BeginFigure(At(outer, start + b), true, true);
        context.ArcTo(At(outer, end - b), new Size(outer, outer), 0, sweep - 2 * b > Math.PI,
            SweepDirection.Clockwise, true, true);
        context.LineTo(At(inner, end - a), true, false);
        context.ArcTo(At(inner, start + a), new Size(inner, inner), 0, sweep - 2 * a > Math.PI,
            SweepDirection.Counterclockwise, true, true);
        return path;
    }

    private static readonly Pen TileEdge = Frozen(new Pen(Ink(0x121318, 110), 0.9));

    private void DrawTreemap(DrawingContext dc, MapItem root)
    {
        Rect bounds = new(RenderSize);
        double margin = Math.Min(16, Math.Min(bounds.Width, bounds.Height) * 0.038);
        bounds.Inflate(-margin, -margin);
        int hub = AddRegion(root, new RectangleGeometry(bounds, 4, 4), -1);
        if (!root.Children.Any(child => child.Bytes > 0))
        {
            dc.DrawGeometry(Ink(0x22242A), CardEdge, _regions[hub].Shape);
            DrawTotal(dc, root, new Point(ActualWidth / 2, ActualHeight / 2),
                Math.Min(100, Math.Min(bounds.Width, bounds.Height) * 0.45));
            return;
        }
        Tiles(hub, bounds, 1, default);

        void Tiles(int parent, Rect area, int depth, Color family)
        {
            int budget = (int)((MaxRegions - 1) * (area.Width * area.Height) / (bounds.Width * bounds.Height) / 6);
            var slices = Slices(_regions[parent].Item, 36 / (area.Width * area.Height), budget);
            int sibling = 0;
            foreach (var (slice, rect) in Squarify(slices, area))
            {
                Rect tile = rect;
                double inset = depth == 1 ? 1 : 0.62;
                tile.Inflate(-inset, -inset);
                if (tile.Width < 1 || tile.Height < 1) continue;
                double round = Math.Min(4, Math.Min(tile.Width, tile.Height) * 0.16);
                var shape = new RectangleGeometry(tile, round, round);
                if (slice.Item is not { } item)
                {
                    Color muted = depth == 1 ? Secondary.Color : family;
                    dc.DrawGeometry(Gradient(Mix(BackgroundInk.Color, muted, 0.31)), TileEdge, shape);
                    if (tile.Width >= 70 && tile.Height >= 20)
                    {
                        dc.DrawText(Text("Other items", StrongFace, 11.5, Primary, tile.Width - 11), new Point(tile.X + 5.5, tile.Y + 2));
                        if (tile.Height >= 40)
                        {
                            dc.DrawText(Text(FormatSize(slice.Bytes), LabelFace, 11, Primary, tile.Width - 11), new Point(tile.X + 5.5, tile.Y + 20));
                        }
                    }
                    continue;
                }
                int index = AddRegion(item, shape, parent);
                Color hue = depth == 1 ? ParseColor(item.ColorHex) : family;
                Color color = Tint(hue, depth, sibling++);
                bool nest = depth < 6 && tile.Width >= 52 && tile.Height >= 47 && item.Children.Any(c => c.Bytes > 0);
                if (nest) color = Mix(color, BackgroundInk.Color, 0.18);
                dc.DrawGeometry(Gradient(color), TileEdge, shape);
                if (tile.Width >= 35 && tile.Height >= 18)
                {
                    double available = tile.Width - 11;
                    bool dark = Luminance(color) > 0.19;
                    var name = Text(item.Name, StrongFace, depth == 1 ? 12.5 : 11.5, dark ? BackgroundInk : Brushes.White, available);
                    dc.DrawText(name, new Point(tile.X + 5.5, tile.Y + Math.Min(3, (tile.Height - name.Height) / 2)));
                    if (!nest && tile.Height > 39 && tile.Width > 60)
                    {
                        var size = Text(FormatSize(item.Bytes), LabelFace, 11, dark ? BackgroundInk : Primary, available);
                        dc.DrawText(size, new Point(tile.X + 5.5, tile.Y + 20));
                    }
                }
                if (nest)
                    Tiles(index, new Rect(tile.X + 2, tile.Y + 21, tile.Width - 4, tile.Height - 23), depth + 1, hue);
            }
        }
    }

    private static double Luminance(Color c) => 0.2126 * c.ScR + 0.7152 * c.ScG + 0.0722 * c.ScB;

    // Grow a strip along the shorter side until another item would worsen its
    // worst aspect ratio. Weights are in descending order, so only the extremes matter.
    private static IEnumerable<(Slice Slice, Rect Rect)> Squarify(List<Slice> slices, Rect space)
    {
        double area = space.Width * space.Height;
        int first = 0;
        while (first < slices.Count && space.Width > 0.01 && space.Height > 0.01)
        {
            bool vertical = space.Width >= space.Height;
            double side = vertical ? space.Height : space.Width;
            double largest = slices[first].Weight * area;
            double sum = 0, worst = double.PositiveInfinity;
            int end = first;
            while (end < slices.Count)
            {
                double smallest = slices[end].Weight * area;
                double thickness = (sum + smallest) / side;
                double next = Math.Max(largest / (thickness * thickness), thickness * thickness / smallest);
                if (next > worst) break;
                worst = next;
                sum += smallest;
                end++;
            }
            double strip = Math.Min(sum / side, vertical ? space.Width : space.Height);
            double offset = 0;
            for (int j = first; j < end; j++)
            {
                double length = side * slices[j].Weight * area / sum;
                yield return (slices[j], vertical
                    ? new Rect(space.X, space.Y + offset, strip, length)
                    : new Rect(space.X + offset, space.Y, length, strip));
                offset += length;
            }
            space = vertical ? new Rect(space.X + strip, space.Y, space.Width - strip, space.Height)
                : new Rect(space.X, space.Y + strip, space.Width, space.Height - strip);
            first = end;
        }
    }
}
