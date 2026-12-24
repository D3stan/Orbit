using Orbit.Core;
using System.Globalization;
using System.IO;

namespace Orbit.Desktop;

public sealed record MapItem(long Id, string Name, long Bytes, bool IsDirectory, string ColorHex, IReadOnlyList<MapItem> Children);

internal static class Format
{
    public static string Bytes(long bytes)
    {
        string[] units = ["B", "KB", "MB", "GB", "TB", "PB", "EB"];
        double size = bytes;
        int i = 0;
        while (size >= 1024 && i < units.Length - 1) { size /= 1024; i++; }
        return $"{size.ToString(i == 0 ? "N0" : "N2", CultureInfo.CurrentCulture)} {units[i]}";
    }
    public static string Date(long unix) => unix is > 0 and <= 253402300799
        ? DateTimeOffset.FromUnixTimeSeconds(unix).ToLocalTime().ToString("MMM d, yyyy  HH:mm") : "—";
    public static string Share(long n, long total) => total == 0 ? "—" : ((double)n / total).ToString("P1");
    public static string Title(string volume) => volume.Length == 2 ? $"Local Disk ({volume})" : Path.GetFileName(volume);
    public static string Kind(Item item) => item.Reparse ? "Reparse point" : item.IsDirectory ? "Folder" :
        Path.GetExtension(item.Name) is { Length: > 1 and < 12 } ext ? $"{ext[1..].ToUpperInvariant()} file" : "File";
}

internal sealed record Row(Item Item, string Color)
{
    public string Glyph => Item.IsDirectory ? "\uE8D5" : "\uE8A5";
    public string Size => Format.Bytes(Item.Bytes);
    public string Kind => Format.Kind(Item);
    public string Files => Item.IsDirectory ? Item.Files.ToString("N0") : "—";
    public string Modified => Format.Date(Item.ModifiedUtc);
}
