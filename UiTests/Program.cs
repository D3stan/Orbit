using Orbit.Core;
using Orbit.Desktop;
using System.Diagnostics;
using System.IO;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using System.Windows.Threading;

namespace Orbit.UiTests;

internal static class Program
{
    private const long Root = 5;

    [STAThread]
    private static int Main(string[] args)
    {
        var temp = Path.Combine(Path.GetTempPath(), "opencode");
        var output = Directory.CreateDirectory(args.FirstOrDefault() ?? Path.Combine(temp, "Orbit-Previews"));
        var sandbox = Directory.CreateDirectory(Path.Combine(temp, $"Orbit-{Guid.NewGuid():N}"));
        var previous = Environment.GetEnvironmentVariable("ORBIT_INDEX_DIR");
        try
        {
            Environment.SetEnvironmentVariable("ORBIT_INDEX_DIR", sandbox.CreateSubdirectory("Index").FullName);
            var app = new Application { ShutdownMode = ShutdownMode.OnExplicitShutdown };
            app.Startup += async (_, _) =>
            {
                try
                {
                    await CheckOverview(output);
                    var folder = sandbox.CreateSubdirectory("Studio").FullName;
                    IndexWriter.Replace(folder, Fixture(), null, () => 0, _ => { }, CancellationToken.None);
                    await CheckIndex(output, folder);
                    await ComparisonChecks.Run(folder, output);
                    await ScanChecks.Run(sandbox.CreateSubdirectory("Refresh").FullName);
                    Console.WriteLine("PASS: overview, charts, search, selection, navigation, comparisons and standard rescans");
                    app.Shutdown(0);
                }
                catch (Exception ex)
                {
                    Console.Error.WriteLine($"FAIL: {ex}");
                    app.Shutdown(1);
                }
            };
            return app.Run();
        }
        finally
        {
            Environment.SetEnvironmentVariable("ORBIT_INDEX_DIR", previous);
            sandbox.Delete(recursive: true);
        }
    }

    private static MainWindow ShowWindow()
    {
        var window = new MainWindow
        {
            ShowActivated = false, ShowInTaskbar = false,
            WindowStartupLocation = WindowStartupLocation.Manual,
            Left = SystemParameters.VirtualScreenLeft - 2400, Top = SystemParameters.VirtualScreenTop - 1600,
            // Exclude native chrome so the requested size is the WPF client area.
            WindowStyle = WindowStyle.None, ResizeMode = ResizeMode.NoResize,
            Width = 1420, Height = 900
        };
        window.Show();
        return window;
    }

    private static T Find<T>(Window window, string name) where T : FrameworkElement =>
        window.FindName(name) as T ?? throw new InvalidOperationException($"Missing {typeof(T).Name} '{name}'");

    private static void Check(bool condition, string message)
    {
        if (!condition) throw new InvalidOperationException(message);
    }

    private static async Task Until(Window window, Func<bool> ready, string stage)
    {
        var timer = Stopwatch.StartNew();
        while (!ready())
        {
            if (timer.Elapsed.TotalSeconds > 15)
                throw new TimeoutException($"Waiting for {stage}. Status: {Find<TextBlock>(window, "Status").Text}");
            await Task.Delay(20); // Resume on the WPF dispatcher while loading and debounce timers run.
        }
        await Dispatcher.Yield(DispatcherPriority.ApplicationIdle);
        window.UpdateLayout();
    }

    private static async Task CheckOverview(DirectoryInfo output)
    {
        var window = ShowWindow();
        try
        {
            var map = Find<DiskMap>(window, "Map");
            await Until(window, () => map.Root is { Bytes: > 0 } && Find<Panel>(window, "Actions").Children.Count > 0,
                "drive capacity overview");
            Check(!Find<TextBox>(window, "Query").IsEnabled && Find<DataGrid>(window, "GridList").Items.Count == 0,
                "Expected an unscanned drive with search disabled");
            Capture(window, map, output, "initial.png");
        }
        finally { window.Close(); }
    }

    private static async Task CheckIndex(DirectoryInfo output, string folder)
    {
        var window = ShowWindow();
        try
        {
            var map = Find<DiskMap>(window, "Map");
            var grid = Find<DataGrid>(window, "GridList");
            var query = Find<TextBox>(window, "Query");
            void Click(string name)
            {
                var button = Find<Button>(window, name);
                Check(button.IsVisible && button.IsEnabled, $"{name} unavailable");
                button.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
            }
            Task Loaded(long id, int rows) => Until(window, () => map.Root?.Id == id && grid.Items.Count == rows,
                $"folder {id} with {rows} rows");

            await Loaded(Root, 8);
            Check(Find<TextBlock>(window, "Subheading").Text == folder && query.IsEnabled && !map.Treemap,
                "Expected the indexed Studio folder in sunburst mode");
            var root = map.Root!;
            var target = root.Children.Single(c => c.Name == "Photography");
            var rings = Capture(window, map, output, "sunburst.png");
            Click("Tiles");
            await Until(window, () => map.Treemap, "treemap");
            var tiles = Capture(window, map, output, "treemap.png");
            Check(rings.Length == tiles.Length && rings.Where((pixel, i) => pixel != tiles[i]).Count() > rings.Length / 10,
                "Switching to Tiles did not significantly change the chart");

            query.Text = "pHoTo";
            await Until(window, () => grid.Items.Count == 1, "one matching folder");
            grid.SelectedIndex = -1;
            grid.SelectedIndex = 0;
            Check(map.HighlightId == target.Id, "The filtered row did not highlight Photography on the chart");
            grid.RaiseEvent(new KeyEventArgs(Keyboard.PrimaryDevice, PresentationSource.FromVisual(grid)!,
                Environment.TickCount, Key.Enter) { RoutedEvent = Keyboard.PreviewKeyDownEvent });
            await Loaded(target.Id, target.Children.Count);
            Check(query.Text.Length == 0 && Find<TextBlock>(window, "Heading").Text == target.Name,
                "Opening the folder should clear the filter and show Photography");
            Click("Back");
            await Loaded(Root, root.Children.Count);
            Click("Forward");
            await Loaded(target.Id, target.Children.Count);
            Click("Up");
            await Loaded(Root, root.Children.Count);

            Click("Sun");
            window.Width = 1050;
            window.Height = 700;
            await Until(window, () => !map.Treemap && Math.Abs(window.ActualWidth - 1050) < 1 &&
                Math.Abs(window.ActualHeight - 700) < 1, "compact sunburst");
            Capture(window, map, output, "1050x700.png");
        }
        finally { window.Close(); }
    }

    private static int[] Capture(Window window, DiskMap map, DirectoryInfo output, string name)
    {
        var client = (FrameworkElement)window.Content;
        Check(Math.Abs(client.ActualWidth - window.Width) < 1 && Math.Abs(client.ActualHeight - window.Height) < 1,
            $"Unexpected client size: {client.RenderSize}");
        var bitmap = new RenderTargetBitmap((int)window.Width, (int)window.Height, 96, 96, PixelFormats.Pbgra32);
        bitmap.Render(client);
        var encoder = new PngBitmapEncoder();
        encoder.Frames.Add(BitmapFrame.Create(bitmap));
        var path = Path.Combine(output.FullName, name);
        using (var file = File.Create(path)) encoder.Save(file);
        Console.WriteLine(path);

        var origin = map.TranslatePoint(new Point(), client);
        var area = new Int32Rect((int)origin.X, (int)origin.Y, (int)map.ActualWidth, (int)map.ActualHeight);
        Check(area.Width >= 200 && area.Height >= 150, $"Chart too small in {name}: {area}");
        var pixels = new int[area.Width * area.Height];
        bitmap.CopyPixels(area, pixels, area.Width * sizeof(int), 0);
        Check(pixels.Count(p => p != pixels[0]) > pixels.Length / 20, $"Blank chart in {name}");
        return pixels;
    }

    private static IEnumerable<Entry> Fixture()
    {
        (string name, int megabytes, string ext, string[] groups)[] folders =
        [
            ("Footage", 980, "mov", ["Coastline", "City lights", "Interviews", "Aerial", "Timelapse"]),
            ("Photography", 460, "tif", ["Iceland", "Portraits", "Wildlife", "Studio sessions"]),
            ("Projects", 310, "blend", ["Riverbank", "Lighthouse", "Winter campaign", "Showreel"]),
            ("Exports", 215, "mp4", ["Final cuts", "Previews", "Social"]),
            ("Archive", 160, "zip", ["Client work", "Personal", "Backups"]),
            ("Audio", 85, "wav", ["Soundtracks", "Voiceover", "Field recordings", "Effects"]),
            ("Design", 72, "psd", ["Brand kit", "Posters", "Illustrations"]),
            ("Documents", 9, "pdf", ["Briefs", "Proposals", "Contracts"])
        ];
        var random = new Random(2026);
        long id = Root;
        static Entry DirectoryEntry(long id, long parent, string name) => new(id, parent, name, true, 0, 0, 0, false);
        yield return DirectoryEntry(Root, 0, "Studio");
        foreach (var (name, megabytes, ext, groups) in folders)
        {
            long folder = ++id;
            yield return DirectoryEntry(folder, Root, name);
            foreach (var group in groups)
            {
                long project = ++id;
                yield return DirectoryEntry(project, folder, group);
                int years = random.Next(1, 5);
                for (int year = 2025; year > 2025 - years; year--)
                {
                    long parent = project;
                    if (years > 1) yield return DirectoryEntry(parent = ++id, project, year.ToString());
                    int files = random.Next(4, 13);
                    for (int n = 1; n <= files; n++)
                    {
                        long size = (long)(megabytes * 1048576d * (0.1 + random.NextDouble() * 1.9));
                        long modified = new DateTimeOffset(year, 1, 1, 0, 0, 0, TimeSpan.Zero).ToUnixTimeSeconds() + random.Next(31536000);
                        yield return new Entry(++id, parent, $"{group} {n:000}.{ext}", false, size, (size + 4095) & ~4095L, modified, false);
                    }
                }
            }
        }
    }
}
