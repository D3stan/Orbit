using System.Security.Cryptography;
using System.Text;
using Microsoft.Data.Sqlite;

namespace Orbit.Core;

public static class Storage
{
    public static string Location => Environment.GetEnvironmentVariable("ORBIT_INDEX_DIR") is { Length: > 0 } dir
        ? Path.GetFullPath(dir)
        : Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "Orbit", "Indexes");

    public static string Normalize(string volume)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(volume);
        if (volume.Length == 2 && volume[1] == ':') volume += @"\";
        if (!Path.IsPathFullyQualified(volume) || !char.IsAsciiLetter(volume[0]) || volume[1] != ':')
            throw new ArgumentException("Choose a local drive or an absolute folder path.");
        string path = Path.GetFullPath(volume);
        return char.ToUpperInvariant(path[0]) + path[1..].TrimEnd('\\');
    }

    public static string FileFor(string volume)
    {
        // NTFS can enable case-sensitive names on individual directories.
        // Preserve folder spelling so distinct roots can never share a database.
        string key = Normalize(volume);
        var hash = Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes(key)));
        return Path.Combine(Location, $"{key[0]}-{hash[..24]}.sqlite");
    }

    public static SqliteConnection Open(string volume, bool writable)
    {
        string file = FileFor(volume);
        if (writable) Directory.CreateDirectory(Location);
        else if (!File.Exists(file)) throw new FileNotFoundException("Scan this location first.", file);
        return Connect(file, writable);
    }

    private static SqliteConnection Connect(string file, bool writable)
    {
        var connection = new SqliteConnection(new SqliteConnectionStringBuilder
        {
            DataSource = file,
            Mode = writable ? SqliteOpenMode.ReadWriteCreate : SqliteOpenMode.ReadOnly,
            Pooling = false,
            DefaultTimeout = 5
        }.ToString());
        try
        {
            connection.Open();
            using var settings = connection.CreateCommand();
            settings.CommandText = "PRAGMA trusted_schema=OFF;" + (writable
                ? "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA cache_size=-98304; PRAGMA temp_store=MEMORY;"
                : "PRAGMA query_only=ON; PRAGMA cache_size=-16384;");
            settings.ExecuteNonQuery();
            return connection;
        }
        catch { connection.Dispose(); throw; }
    }

    public static IEnumerable<string> Roots()
    {
        if (!Directory.Exists(Location)) yield break;
        foreach (var file in Directory.EnumerateFiles(Location, "?-????????????????????????.sqlite"))
        {
            string? root;
            try
            {
                using var db = Connect(file, false);
                using var cmd = db.CreateCommand();
                cmd.CommandText = "SELECT root FROM meta LIMIT 1";
                root = cmd.ExecuteScalar() as string;
                if (root == null || !StringComparer.OrdinalIgnoreCase.Equals(FileFor(root), file)) continue;
            }
            catch (Exception e) when (e is SqliteException or ArgumentException or IOException or UnauthorizedAccessException)
            {
                // A cancelled first scan can leave an empty database with no committed metadata.
                continue;
            }
            yield return root;
        }
    }
}
