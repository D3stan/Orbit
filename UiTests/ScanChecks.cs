using Orbit.Core;
using Orbit.Desktop;
using System.IO;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Threading;

namespace Orbit.UiTests;

public static class ScanChecks
{
    public static async Task Run(string folder)
    {
        Application.Current.Dispatcher.VerifyAccess();
        folder = Storage.Normalize(folder);
        var root = new DirectoryInfo(folder);
        var sandbox = root.Parent;
        Check(sandbox != null && sandbox.Parent?.FullName == Path.Combine(Path.GetTempPath(), "opencode") &&
            sandbox.Name.StartsWith("Orbit-", StringComparison.Ordinal) && Guid.TryParseExact(sandbox.Name[6..], "N", out _) &&
            Storage.Location == Path.Combine(sandbox.FullName, "Index") &&
            !folder.Equals(Storage.Location, StringComparison.OrdinalIgnoreCase) &&
            !sandbox.Attributes.HasFlag(FileAttributes.ReparsePoint) && !root.Attributes.HasFlag(FileAttributes.ReparsePoint) &&
            !root.EnumerateFileSystemInfos().Any(), "Scan checks require an empty folder beside the isolated sandbox Index.");

        await Task.Run(() => Scanner.Scan(folder, false, false, (_, _) => { }, default));
        // MainWindow picks the most recent index; scans can share the same Unix second.
        var latest = Catalog.Volumes().Max(s => s.Scanned);
        using (var db = Storage.Open(folder, writable: true))
        using (var cmd = db.CreateCommand())
        {
            cmd.CommandText = "UPDATE meta SET scanned=$latest WHERE root=$root AND journal IS NULL";
            cmd.Parameters.AddWithValue("$latest", latest + 1);
            cmd.Parameters.AddWithValue("$root", folder);
            Check(cmd.ExecuteNonQuery() == 1, "Expected one standard folder index");
        }

        var window = new MainWindow
        {
            ShowActivated = false, ShowInTaskbar = false, WindowStartupLocation = WindowStartupLocation.Manual,
            Left = SystemParameters.VirtualScreenLeft - 2400, Top = SystemParameters.VirtualScreenTop - 1600,
            WindowStyle = WindowStyle.None, ResizeMode = ResizeMode.NoResize
        };
        try
        {
            window.Show();
            T Find<T>(string name) where T : FrameworkElement => window.FindName(name) as T ??
                throw new InvalidOperationException($"Missing {typeof(T).Name} '{name}'");
            var map = Find<DiskMap>("Map");
            var grid = Find<DataGrid>("GridList");
            var path = Find<TextBlock>("Subheading");
            var crumbs = Find<Panel>("Crumbs");
            var choose = Find<Button>("Choose");
            var refresh = Find<Button>("Rescan");

            void VerifyTarget(string current)
            {
                Check(path.Text == current && crumbs.Children.OfType<Button>().FirstOrDefault()?.ToolTip as string == folder &&
                    Find<TextBlock>("WhenLabel").Text == "Last updated" && choose.IsEnabled && refresh.IsEnabled && refresh.IsVisible,
                    $"Expected standard scan of {folder} while browsing {current}; displayed path: {path.Text}");
            }

            async Task Loaded(string current, int bytes, int files, int rows)
            {
                long deadline = Environment.TickCount64 + 15000;
                while (!choose.IsEnabled || crumbs.Children.Count == 0 || path.Text != current ||
                    (bytes == 0 ? !Find<Panel>("Empty").IsVisible : map.Root?.Bytes != bytes))
                {
                    if (Environment.TickCount64 >= deadline)
                        throw new TimeoutException($"Waiting for {current} ({bytes} B). Status: {Find<TextBlock>("Status").Text}");
                    await Task.Delay(20);
                }
                await Dispatcher.Yield(DispatcherPriority.ApplicationIdle);
                window.UpdateLayout();
                VerifyTarget(current);
                var metrics = Find<Panel>("Stats").Children.OfType<Panel>()
                    .SelectMany(p => p.Children.OfType<TextBlock>()).Select(t => t.Text);
                Check(metrics.SequenceEqual(["Scanned", $"{bytes:N0} B", "Files", $"{files:N0}", "Skipped", "0"]) &&
                    grid.Items.Count == rows && !Find<Border>("StatusBox").IsVisible,
                    $"Unexpected scan results for {current}: {string.Join(", ", metrics)}, {grid.Items.Count} rows");
            }

            void Press(Key key)
            {
                var args = new KeyEventArgs(Keyboard.PrimaryDevice, PresentationSource.FromVisual(grid)!,
                    Environment.TickCount, key) { RoutedEvent = Keyboard.PreviewKeyDownEvent };
                grid.RaiseEvent(args);
                Check(args.Handled, $"{key} was not handled");
            }

            await Loaded(folder, 0, 0, 0);
            var nested = root.CreateSubdirectory("Samples").FullName;
            File.WriteAllBytes(Path.Combine(folder, "root.bin"), new byte[100]);
            File.WriteAllBytes(Path.Combine(nested, "first.bin"), new byte[200]);
            VerifyTarget(folder);
            refresh.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
            await Loaded(folder, 300, 2, 2);

            var samples = map.Root!.Children.Single(c => c.IsDirectory && c.Name == "Samples");
            grid.SelectedIndex = 0; // The larger folder sorts ahead of root.bin.
            Check(map.HighlightId == samples.Id, "Expected Samples to be selected");
            Press(Key.Enter);
            await Loaded(nested, 200, 1, 1);

            File.WriteAllBytes(Path.Combine(nested, "second.bin"), new byte[300]);
            VerifyTarget(nested);
            Press(Key.F5);
            await Loaded(nested, 500, 2, 2);
            Check(map.Root!.Id == samples.Id && map.Root.Children.Any(c => c.Name == "second.bin" && c.Bytes == 300),
                "Refresh should retain Samples and display the new file");
            Find<Button>("Up").RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
            await Loaded(folder, 600, 3, 2);
        }
        finally { window.Close(); }
    }

    private static void Check(bool condition, string message)
    {
        if (!condition) throw new InvalidOperationException(message);
    }
}
