using Orbit.Core;
using Orbit.Desktop;
using System.IO;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using System.Windows.Threading;

namespace Orbit.UiTests;

public static class ComparisonChecks
{
    public static async Task Run(string folder, DirectoryInfo output)
    {
        var sandbox = Directory.GetParent(folder)?.FullName;
        Check(sandbox != null && Path.GetFileName(folder) == "Studio" &&
            Storage.Location.Equals(Path.Combine(sandbox, "Index"), StringComparison.OrdinalIgnoreCase),
            "Comparison checks require the isolated Studio fixture and its sibling Index directory.");
        var history = Catalog.Growth(folder);
        Check(history.CurrentDay > 0 && history.BaselineDay == 0, "Expected one snapshot before comparison");
        string latest = DateTime.UnixEpoch.AddDays(history.CurrentDay).ToString("MMM d, yyyy");
        string earlier = DateTime.UnixEpoch.AddDays(history.CurrentDay - 7).ToString("MMM d, yyyy");

        var window = Open(folder);
        try
        {
            await Loaded(window);
            Check(Find<TextBlock>(window, "MessageTitle") is { IsVisible: true, Text: "One more scan day needed" } &&
                Find<TextBlock>(window, "Detail").Text.Contains(latest) && !Find<ListBox>(window, "Rows").IsVisible,
                "Expected the one-day guidance with the latest scan date");
        }
        finally { window.Close(); }

        AddBaseline(folder, history.CurrentDay);
        window = Open(folder);
        try
        {
            await Loaded(window);
            var rows = Find<ListBox>(window, "Rows");
            var search = Find<TextBox>(window, "SearchBox");
            Check(Find<TextBlock>(window, "Earlier") is { IsVisible: true } start && start.Text == earlier &&
                Find<TextBlock>(window, "Latest") is { IsVisible: true } end && end.Text == latest,
                $"Expected comparison dates {earlier} and {latest}");
            Check(Find<TextBlock>(window, "Summary").Text.EndsWith("+3 GiB") &&
                rows.IsVisible && rows.Items.Count == 8 && search.IsVisible && search.IsEnabled,
                "Expected eight changes, a +3 GiB root total and a visible search box");
            CheckFirstRow(rows, Path.Combine(folder, "Footage"));
            Capture(window, output);

            Find<RadioButton>(window, "Grew").IsChecked = true;
            Check(rows.Items.Count == 5, "Expected five growing folders including the root");
            search.Text = "pHoTo";
            Check(rows.Items.Count == 1, "Expected one growing folder matching pHoTo");
            CheckFirstRow(rows, Path.Combine(folder, "Photography"));
            Find<RadioButton>(window, "Shrank").IsChecked = true;
            Check(rows.Items.Count == 0 && !rows.IsVisible &&
                Find<TextBlock>(window, "MessageTitle") is { IsVisible: true, Text: "No matching changes" },
                "Expected no shrinking folders matching pHoTo");
            search.Clear();
            Check(rows.IsVisible && rows.Items.Count == 3, "Expected three shrinking folders after clearing search");
            CheckFirstRow(rows, Path.Combine(folder, "Archive"));
        }
        finally { window.Close(); }
    }

    private static void AddBaseline(string folder, long day)
    {
        using var db = Storage.Open(folder, writable: true);
        using var cmd = db.CreateCommand();
        // Reuse every recorded path. The seven changed children sum to the root's +3 GiB.
        cmd.CommandText = """
            INSERT INTO history(day,id,path,bytes)
            SELECT day-7,id,path,bytes - 1048576 * CASE path
                WHEN $root THEN 3072
                WHEN $root || '\Footage' THEN 4096
                WHEN $root || '\Photography' THEN 2048
                WHEN $root || '\Projects' THEN 1024
                WHEN $root || '\Design' THEN 512
                WHEN $root || '\Archive' THEN -3072
                WHEN $root || '\Exports' THEN -1024
                WHEN $root || '\Audio' THEN -512
                ELSE 0 END
            FROM history WHERE day=$day
            """;
        cmd.Parameters.AddWithValue("$root", folder);
        cmd.Parameters.AddWithValue("$day", day);
        Check(cmd.ExecuteNonQuery() >= 8, "Missing Studio history rows");
    }

    private static CompareWindow Open(string folder)
    {
        var window = new CompareWindow(folder)
        {
            ShowActivated = false, ShowInTaskbar = false,
            WindowStartupLocation = WindowStartupLocation.Manual,
            Left = SystemParameters.VirtualScreenLeft - 2400, Top = SystemParameters.VirtualScreenTop - 1600,
            WindowStyle = WindowStyle.None, ResizeMode = ResizeMode.NoResize
        };
        window.Show();
        return window;
    }

    private static async Task Loaded(CompareWindow window)
    {
        var title = Find<TextBlock>(window, "MessageTitle");
        var table = Find<ListBox>(window, "Rows");
        long deadline = Environment.TickCount64 + 15000;
        while (!table.IsVisible && title.Text == "Reading scan history…")
        {
            if (Environment.TickCount64 >= deadline) throw new TimeoutException(title.Text);
            await Task.Delay(20);
        }
        await Dispatcher.Yield(DispatcherPriority.ApplicationIdle);
        window.UpdateLayout();
        Check(!Find<Button>(window, "Retry").IsVisible, Find<TextBlock>(window, "Detail").Text);
    }

    private static void CheckFirstRow(ListBox rows, string path)
    {
        rows.UpdateLayout();
        Check(rows.ItemContainerGenerator.ContainerFromIndex(0) is ListBoxItem { IsVisible: true, ActualHeight: > 0 } row &&
            AutomationProperties.GetName(row) == path, $"Expected a rendered first row for {path}");
    }

    private static void Capture(CompareWindow window, DirectoryInfo output)
    {
        var bitmap = new RenderTargetBitmap((int)window.ActualWidth, (int)window.ActualHeight, 96, 96, PixelFormats.Pbgra32);
        bitmap.Render(window);
        var encoder = new PngBitmapEncoder();
        encoder.Frames.Add(BitmapFrame.Create(bitmap));
        using var file = File.Create(Path.Combine(output.FullName, "comparison.png"));
        encoder.Save(file);
        Console.WriteLine(file.Name);
    }

    private static T Find<T>(Window window, string name) where T : FrameworkElement =>
        window.FindName(name) as T ?? throw new InvalidOperationException($"Missing {typeof(T).Name} '{name}'");

    private static void Check(bool condition, string message)
    {
        if (!condition) throw new InvalidOperationException(message);
    }
}
