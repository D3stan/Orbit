using Orbit.Core;
using System.Windows;

namespace Orbit.Desktop;

public partial class MainWindow
{
    private void Message(string text)
    {
        StatusBox.Visibility = Visibility.Visible;
        Status.Text = text;
        Dismiss.Content = _scan == null ? "Dismiss" : "Stop";
    }
    private void Stop() => _scan?.Cancel();
    private void DismissClick(object sender, RoutedEventArgs e)
    {
        if (_scan == null) StatusBox.Visibility = Visibility.Collapsed;
        else Stop();
    }
    private void RefreshClick(object sender, RoutedEventArgs e)
    {
        if (_scan != null) { Stop(); return; }
        if (_summary == null && SupportsNtfs(_place.Volume))
        {
            if (!_showRight) ToggleRight(this, e);
            Message("Choose Fast NTFS scan or Standard scan in the right panel.");
            return;
        }
        Scan(_summary?.Journal == true);
    }
    private async void Scan(bool fast, bool watch = false)
    {
        if (_scan != null) return;
        var root = _place.Volume;
        if (fast)
        {
            string mode = watch ? "Scan and monitor" : "Scan";
            string duration = watch ? "Orbit will keep the elevated reader open and refresh every minute until you stop monitoring or exit." : "The elevated reader will close when the scan finishes.";
            if (_summary is { Journal: false }) duration += " Switching from a standard scan will reset drive history.";
            if (MessageBox.Show(this, $"{mode} {root} with administrator access?\n\nOrbit will index names, paths, timestamps and sizes across this drive, including protected folders. The index is readable by your Windows account and any MCP client you connect.\n\n{duration}", mode, MessageBoxButton.OKCancel, MessageBoxImage.Information, MessageBoxResult.Cancel) != MessageBoxResult.OK) return;
        }
        using var cancel = new CancellationTokenSource();
        _scan = cancel; _monitor = watch ? root : null;
        Rescan.Content = "\uE71A"; Rescan.ToolTip = "Stop scan"; Choose.IsEnabled = false;
        var token = cancel.Token;
        string? result = null;
        long last = 0;
        Message(fast ? $"Waiting for permission to read {root}…" : "Starting scan…");
        void Report(string action, long count)
        {
            long now = Environment.TickCount64;
            if (count > 0 && now - last < 150) return;
            last = now;
            Dispatcher.InvokeAsync(() =>
            {
                if (_scan == cancel) Message($"{root}  ·  {action}" + (count > 0 ? $"  ·  {count:N0} entries" : "…"));
            });
        }
        try
        {
            UpdateActions();
            using var session = fast ? await Task.Run(() => ReaderClient.Start(root, token), token) : null;
            do
            {
                await Task.Run(() => Scanner.Scan(root, fast, false, Report, token, session), token);
                _summaries = await Task.Run(Catalog.Volumes, token);
                if (_closing) return;
                var latest = _summaries.FirstOrDefault(s => Same(s.Volume, root)) ?? throw new InvalidOperationException("Scan did not produce a readable index.");
                if (Same(root, _place.Volume))
                {
                    await Navigate(_place, false, preserveQuery:watch && _summary != null);
                }
                else Sidebar();
                if (fast && !latest.Journal) { result = "Full scan saved. The USN journal is unavailable; monitoring is off."; break; }
                if (!watch) break;
                Message($"Monitoring {root}  ·  Last checked {DateTime.Now:t}  ·  Refreshes every minute");
                await Task.Delay(TimeSpan.FromMinutes(1), token);
            } while (!token.IsCancellationRequested);
        }
        catch (Exception) when (token.IsCancellationRequested) { result = watch ? "Monitoring stopped." : "Scan stopped."; }
        catch (Exception ex) { result = ex.Message; }
        finally
        {
            _scan = null; _monitor = null;
            if (!_closing)
            {
                Rescan.Content = "\uE72C"; Rescan.ToolTip = "Refresh (F5)"; Choose.IsEnabled = true;
                StatusBox.Visibility = Visibility.Collapsed;
                try { UpdateActions(); }
                catch (Exception ex) { result ??= ex.Message; }
                if (result != null) Message(result);
            }
        }
    }
    private void UpdateActions()
    {
        BeforeScan.Visibility = _summary == null && _scan == null ? Visibility.Visible : Visibility.Collapsed;
        if (_selected != null) Inspect(_selected);
        else if (_summary == null) { Actions.Children.Clear(); Info.Children.Clear(); Stats.Children.Clear(); Crumbs.Children.Clear(); Overview(_place.Volume); }
    }
}
