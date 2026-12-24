using System.Text.Json;
using Orbit.Core;

namespace Orbit.Mcp;

internal sealed class InvalidArguments(string message) : Exception(message);

internal static class Tools
{
    private sealed record Parameter(string Name, string Type, string Description, object? Default = null,
        long Min = 0, long Max = long.MaxValue)
    {
        public object Schema()
        {
            var schema = new Dictionary<string, object> { ["type"] = Type, ["description"] = Description };
            if (Default != null) schema["default"] = Default;
            if (Type == "integer") { schema["minimum"] = Min; schema["maximum"] = Max; }
            if (Type == "string") { schema["minLength"] = Min; schema["maxLength"] = Max; }
            return schema;
        }

        public object Read(JsonElement args)
        {
            if (args.ValueKind == JsonValueKind.Undefined || !args.TryGetProperty(Name, out var v))
                return Default ?? throw new InvalidArguments($"Missing required argument: {Name}.");
            switch (Type)
            {
                case "integer":
                    if (v.ValueKind == JsonValueKind.Number && v.TryGetInt64(out var n) && n >= Min && n <= Max)
                        return n;
                    throw new InvalidArguments($"{Name} must be an integer from {Min} through {Max}.");
                case "boolean":
                    if (v.ValueKind is JsonValueKind.True or JsonValueKind.False) return v.GetBoolean();
                    throw new InvalidArguments($"{Name} must be a boolean.");
                default:
                    if (v.ValueKind == JsonValueKind.String && v.GetString() is { } s &&
                        s.Length >= Min && s.Length <= Max && !string.IsNullOrWhiteSpace(s) && !s.Any(char.IsControl))
                        return s;
                    throw new InvalidArguments($"{Name} must be nonblank text of at most {Max} characters without control characters.");
            }
        }
    }

    private sealed record Tool(string Name, string Description, Parameter[] Parameters,
        Func<Dictionary<string, object>, object> Run);

    private static readonly Parameter Volume = new("volume", "string",
        "Indexed drive (e.g. C:) or absolute local folder path from orbit_volumes.", Min: 2, Max: 32767);
    private static readonly Parameter Limit = new("limit", "integer", "Maximum entries to return.", 100L, 1, 500);
    private static readonly Parameter MinBytes = new("minBytes", "integer", "Minimum size in bytes.", 0L);
    private static readonly Parameter Folders = new("foldersOnly", "boolean", "Exclude individual files.", false);
    private static readonly Tool[] Definitions =
    [
        new("orbit_volumes", "List Orbit's indexed drives and folder roots. Use these volume identifiers in the other tools.",
            [], _ => Catalog.Volumes()),
        new("orbit_browse", "List direct children of an indexed folder. Omit parent for the root; pass a returned folder ID to descend. Increase offset by limit to read the next page.",
            [Volume, new("parent", "integer", "Indexed folder ID, not a path. The root ID is 5.", 5L, 0), Limit,
             new("offset", "integer", "Number of children to skip.", 0L, 0, int.MaxValue)],
            a => Catalog.Browse((string)a["volume"], (long)a["parent"], (int)(long)a["limit"], (int)(long)a["offset"])),
        new("orbit_find", "Search indexed names across a volume. Optionally restrict size, modification time and entry type.",
            [Volume, new("query", "string", "Text to find in indexed names.", Min: 1, Max: 512), Limit, MinBytes,
             new("beforeUtc", "integer", "Modified before this UTC Unix timestamp in seconds. Zero disables the cutoff.", 0L, 0, 253402300799), Folders],
            a => Find(a, (string)a["query"], (long)a["beforeUtc"], (bool)a["foldersOnly"])),
        new("orbit_largest", "Return the largest indexed entries across a volume by size. Folder totals can overlap with descendants.",
            [Volume, Limit, MinBytes, Folders, new("filesOnly", "boolean", "Exclude folders. Cannot be combined with foldersOnly.", false)],
            a => (bool)a["filesOnly"] && (bool)a["foldersOnly"] ? throw new InvalidArguments("Choose either filesOnly or foldersOnly.") :
                Catalog.Find((string)a["volume"], "", (int)(long)a["limit"], (long)a["minBytes"], 0, (bool)a["foldersOnly"], (bool)a["filesOnly"])),
        new("orbit_stale_folders", "List large folders whose indexed modification time predates the cutoff. Age alone does not establish that a folder is unused.",
            [Volume, new("days", "integer", "Minimum age in 24-hour days relative to now (UTC).", 180L, 1, 18250), Limit, MinBytes],
            a => Find(a, "", DateTimeOffset.UtcNow.AddDays(-(long)a["days"]).ToUnixTimeSeconds(), true)),
        new("orbit_growth", "Compare indexed space usage against recorded history for a volume. Results depend on the snapshots available.",
            [Volume, new("days", "integer", "How many days back to compare.", 7L, 1, 3650), Limit],
            a => Catalog.Growth((string)a["volume"], (int)(long)a["days"], (int)(long)a["limit"]))
    ];

    private static object Find(Dictionary<string, object> a, string query, long before, bool folders) =>
        Catalog.Find((string)a["volume"], query, (int)(long)a["limit"], (long)a["minBytes"], before, folders);

    public static readonly object[] List = Definitions.Select(t => new
    {
        name = t.Name,
        description = t.Description,
        inputSchema = new
        {
            type = "object",
            properties = t.Parameters.ToDictionary(p => p.Name, p => p.Schema()),
            required = t.Parameters.Where(p => p.Default == null).Select(p => p.Name).ToArray(),
            additionalProperties = false
        },
        annotations = new { readOnlyHint = true, destructiveHint = false, idempotentHint = true, openWorldHint = false }
    }).ToArray();

    public static bool Exists(string name) => Definitions.Any(t => t.Name == name);

    public static object Call(string name, JsonElement args)
    {
        var tool = Definitions.Single(t => t.Name == name);
        var values = tool.Parameters.ToDictionary(p => p.Name, p => p.Read(args));
        if (args.ValueKind == JsonValueKind.Object && args.EnumerateObject().Any(p => !values.ContainsKey(p.Name)))
            throw new InvalidArguments("Unexpected argument. See tools/list for supported parameters.");
        if (values.TryGetValue("volume", out var volume))
        {
            var path = (string)volume;
            if (!char.IsAsciiLetter(path[0]) || path[1] != ':' || path.Length > 2 && !Path.IsPathFullyQualified(path))
                throw new InvalidArguments("Use an indexed drive (C:) or absolute local folder path from orbit_volumes.");
        }
        return tool.Run(values);
    }
}
