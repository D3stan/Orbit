using Orbit.Core;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Input;

namespace Orbit.Desktop;

public partial class MainWindow
{
    private bool _all;
    private int _filter;
    private const int PageSize = 500;
    private int _offset;
    private readonly SemaphoreSlim _searchLock = new(1);
    private readonly string[] _filterNames = ["All items", "Folders", "Files", "Over 1 GB", "Stale folders · 180 days"];

    private void ResetQuery()
    {
        _filter = 0; _offset = 0; _all = false; Query.Clear(); _searchTimer.Stop(); ++_lookup;
        UpdateLabels();
    }
    private void UpdateLabels()
    {
        Scope.Content = _all ? "Entire scan  ▾" : "Current folder  ▾";
        Placeholder.Text = _all ? "Search all indexed names" : "Search this folder";
        Placeholder.Visibility = Query.Text.Length == 0 ? Visibility.Visible : Visibility.Collapsed;
        Filters.Content = _filter == 0 ? "Filters  ▾" : _filterNames[_filter] + "  ▾";
    }
    private void ToggleSearch(object sender, RoutedEventArgs e)
    {
        _all = !_all; _offset = 0; UpdateLabels(); Populate(); Query.Focus();
    }
    private void FilterClick(object sender, RoutedEventArgs e)
    {
        var menu = new ContextMenu { PlacementTarget = Filters, Placement = PlacementMode.Bottom };
        for (int index = 0; index < _filterNames.Length; index++)
        {
            int i = index;
            var option = new MenuItem { Header = _filterNames[i], IsCheckable = true, IsChecked = _filter == i };
            option.Click += (_, _) => { _offset = 0; _filter = i; UpdateLabels(); Populate(); };
            menu.Items.Add(option);
        }
        menu.IsOpen = true;
    }
    private void OnQuery(object sender, TextChangedEventArgs e)
    {
        if (!IsLoaded) return;
        ++_lookup; _offset = 0; UpdateLabels(); _searchTimer.Stop(); _searchTimer.Start();
    }
    private void PageClick(object sender, RoutedEventArgs e)
    {
        _offset = Math.Max(0, _offset + (sender == NextPage ? PageSize : -PageSize));
        Populate();
    }
    private async void Populate()
    {
        if (_focus == null) return;
        var generation = ++_lookup;
        var volume = _place.Volume;
        var text = Query.Text.Trim();
        long min = _filter == 3 ? 1L << 30 : 0;
        long before = _filter == 4 ? DateTimeOffset.UtcNow.AddDays(-180).ToUnixTimeSeconds() : 0;
        bool folders = _filter is 1 or 4;
        var source = _contents;
        try
        {
            Paging.Visibility = Visibility.Collapsed;
            bool browsing = !_all && text.Length == 0 && _filter == 0;
            if (_all || _offset != 0 || (source.Count > PageSize && !browsing))
            {
                Footer.Text = "Searching index…";
                await _searchLock.WaitAsync();
                try
                {
                    if (generation != _lookup) return;
                    var parent = _place.Id; bool files = _filter == 2, entire = _all;
                    int start = _offset;
                    source = await Task.Run(() => browsing
                        ? Catalog.Browse(volume, parent, PageSize + 1, start)
                        : entire ? Catalog.Find(volume, text, PageSize + 1, min, before, folders, files)
                        : Catalog.InFolder(volume, parent, text, PageSize + 1, min, before, folders, files));
                }
                finally { _searchLock.Release(); }
                if (generation != _lookup) return;
            }
            var rows = source.Where(item => (text.Length == 0 || item.Name.Contains(text, StringComparison.OrdinalIgnoreCase)) &&
                (item.IsDirectory || !folders) && (_filter != 2 || !item.IsDirectory) && item.Bytes >= min &&
                (before == 0 || (item.ModifiedUtc > 0 && item.ModifiedUtc < before))).Take(PageSize).Select(item => new Row(item,
                    _colors.GetValueOrDefault(item.Id, item.IsDirectory ? "#62ACFF" : "#A7ABBA"))).ToList();
            var previous = _selected?.Id;
            foreach (var column in GridList.Columns) column.SortDirection = null;
            GridList.ItemsSource = rows;
            GridList.SelectedItem = rows.FirstOrDefault(r => r.Item.Id == previous) ?? rows.FirstOrDefault();
            if (rows.Count == 0) Inspect(_focus);
            GridList.Columns[1].SortDirection = System.ComponentModel.ListSortDirection.Descending;
            if (rows.Count != 0) GridList.ScrollIntoView(GridList.SelectedItem ?? rows[0]);
            bool paged = browsing && (source.Count > PageSize || _offset > 0);
            Paging.Visibility = paged ? Visibility.Visible : Visibility.Collapsed;
            PrevPage.IsEnabled = _offset > 0; NextPage.IsEnabled = source.Count > PageSize;
            Footer.Text = paged ? $"Items {_offset + 1:N0}–{_offset + rows.Count:N0} by size" :
                source.Count > PageSize ? "Showing the largest 500 matches  ·  Refine your search to see more" :
                $"{rows.Count:N0} items  ·  Double-click a folder to explore";
        }
        catch (Exception ex) { if (generation == _lookup) { Footer.Text = "Search unavailable"; Message(ex.Message); } }
    }
    private void ListSelection(object sender, SelectionChangedEventArgs e)
    {
        if (GridList.SelectedItem is Row row) Inspect(row.Item);
    }
    private void OpenSelected(object sender, MouseButtonEventArgs e)
    {
        if (e.OriginalSource is DependencyObject element && ItemsControl.ContainerFromElement(GridList, element) is DataGridRow { Item: Row row }) Enter(row.Item);
    }
    private void ListKey(object sender, KeyEventArgs e)
    {
        if (e.Key == Key.Enter && GridList.SelectedItem is Row row) { Enter(row.Item); e.Handled = true; }
    }
}
