using System.Collections;
using System.Globalization;
using System.Text.Json;
using System.Text.RegularExpressions;
using Neo4j.Driver;

/// <summary>Typed JSON (values.json) to driver values and back, and the normal form of errors and summaries. The rules
/// are those of ../python/norm.py. A dictionary, a list, a string, a bool, a long and null are the JSON values.</summary>
sealed class Norm
{
    static readonly Dictionary<string, Type> Vectors = new()
    {
        ["INTEGER8"] = typeof(sbyte), ["INTEGER16"] = typeof(short), ["INTEGER32"] = typeof(int),
        ["INTEGER64"] = typeof(long), ["FLOAT32"] = typeof(float), ["FLOAT64"] = typeof(double),
    };

    readonly Dictionary<string, string> ids = new();

    public static SortedDictionary<string, object> Sorted(IEnumerable<KeyValuePair<string, object>> all = null)
    {
        var o = new SortedDictionary<string, object>(StringComparer.Ordinal);
        foreach (var (k, v) in all ?? []) o[k] = v;
        return o;
    }

    static Dictionary<string, object> One(string kind, object v) => new() { [kind] = v };

    static long Whole(string s) => long.Parse(s, CultureInfo.InvariantCulture);

    static double Real(string s) => double.Parse(s, CultureInfo.InvariantCulture);

    static (int[] Day, int[] Clock, int? Offset, string Zone) Parts(string text)
    {
        var m = Regex.Match(text, @"^(?:(\d+)-(\d+)-(\d+)T)?(\d\d):(\d\d):(\d\d)(?:\.(\d+))?(?:([+-])(\d\d):(\d\d))?(?:\[(.*)\])?$");
        if (!m.Success) throw new FormatException(text);
        int I(int g) => int.Parse(m.Groups[g].Value, CultureInfo.InvariantCulture);
        return (m.Groups[1].Success ? [I(1), I(2), I(3)] : null,
            [I(4), I(5), I(6), int.Parse(m.Groups[7].Value.PadRight(9, '0'), CultureInfo.InvariantCulture)],
            m.Groups[8].Success ? (I(9) * 3600 + I(10) * 60) * (m.Groups[8].Value == "-" ? -1 : 1) : null,
            m.Groups[11].Success ? m.Groups[11].Value : null);
    }

    public static object ToDriver(JsonElement v)
    {
        switch (v.ValueKind)
        {
            case JsonValueKind.Array: return v.EnumerateArray().Select(ToDriver).ToList();
            case JsonValueKind.String: return v.GetString();
            case JsonValueKind.Null: return null;
            case JsonValueKind.True: return true;
            case JsonValueKind.False: return false;
            case JsonValueKind.Object: break;
            default: throw new FormatException(v.GetRawText());
        }
        var (kind, x) = v.EnumerateObject().Select(p => (p.Name, p.Value)).Single();
        switch (kind)
        {
            case "int": return Whole(x.GetString());
            case "float": return Real(x.GetString());
            case "bytes": return Convert.FromHexString(x.GetString());
            case "map": return x.EnumerateObject().ToDictionary(p => p.Name, p => ToDriver(p.Value));
            case "date":
                var d = x.GetString().Split('-').Select(int.Parse).ToArray();
                return new LocalDate(d[0], d[1], d[2]);
            case "local_time":
            case "time":
                var (_, c, offset, _) = Parts(x.GetString());
                return offset is { } o ? new OffsetTime(c[0], c[1], c[2], c[3], o) : new LocalTime(c[0], c[1], c[2], c[3]);
            case "local_datetime":
            case "datetime":
                var p = Parts(x.GetString());
                var (y, t) = (p.Day, p.Clock);
                if (p.Offset is not { } shift) return new LocalDateTime(y[0], y[1], y[2], t[0], t[1], t[2], t[3]);
                // The instant, so that the driver does not look up the offset of a zone.
                var utc = new DateTimeOffset(y[0], y[1], y[2], t[0], t[1], t[2], TimeSpan.Zero).ToUnixTimeSeconds() - shift;
                return new ZonedDateTime(utc, t[3], p.Zone == null ? Zone.Of(shift) : Zone.Of(p.Zone));
            case "duration":
                var n = x.EnumerateArray().Select(e => e.GetInt64()).ToArray();
                return new Duration(n[0], n[1], n[2], (int)n[3]);
            case "point":
                var q = x.EnumerateArray().Skip(1).Select(e => Real(e.GetString())).ToArray();
                return q.Length == 2 ? new Point(x[0].GetInt32(), q[0], q[1]) : new Point(x[0].GetInt32(), q[0], q[1], q[2]);
            case "vector":
                var e = x.GetProperty("elements").EnumerateArray().Select(z => z.GetString());
                return x.GetProperty("type").GetString() switch
                {
                    "INTEGER8" => Vector.Create(e.Select(z => (sbyte)Whole(z)).ToArray()),
                    "INTEGER16" => Vector.Create(e.Select(z => (short)Whole(z)).ToArray()),
                    "INTEGER32" => Vector.Create(e.Select(z => (int)Whole(z)).ToArray()),
                    "INTEGER64" => Vector.Create(e.Select(Whole).ToArray()),
                    "FLOAT32" => Vector.Create(e.Select(z => (float)Real(z)).ToArray()),
                    "FLOAT64" => Vector.Create(e.Select(Real).ToArray()),
                    var other => throw new FormatException(other),
                };
            case "uuid": return Guid.Parse(x.GetString());
            default: throw new FormatException(kind);
        }
    }

    /// <summary>The shortest text that gives the number back, in the form of Python's repr.</summary>
    static string Floating(double f)
    {
        if (!double.IsFinite(f)) return f.ToString(CultureInfo.InvariantCulture);
        if (f == 0) return double.IsNegative(f) ? "-0.0" : "0.0";
        // "R" is the shortest text; its digits are laid out again below.
        var r = Regex.Match(f.ToString("R", CultureInfo.InvariantCulture), @"^(-?)(\d+)(?:\.(\d+))?(?:E([+-]\d+))?$");
        var digits = r.Groups[2].Value + r.Groups[3].Value;
        var point = r.Groups[2].Length + (r.Groups[4].Success ? int.Parse(r.Groups[4].Value, CultureInfo.InvariantCulture) : 0);
        var zeros = digits.Length - digits.TrimStart('0').Length;
        digits = digits.Trim('0');
        point -= zeros;
        var exp = point - 1;
        string text;
        if (exp is < -4 or >= 16)
        {
            text = digits[..1] + (digits.Length > 1 ? "." + digits[1..] : "") + "e" + (exp < 0 ? "-" : "+") + Math.Abs(exp).ToString("00", CultureInfo.InvariantCulture);
        }
        else if (point <= 0) text = "0." + new string('0', -point) + digits;
        else if (digits.Length <= point) text = digits.PadRight(point, '0') + ".0";
        else text = digits[..point] + "." + digits[point..];
        return r.Groups[1].Value + text;
    }

    string Id(string elementId)
    {
        if (!ids.TryGetValue(elementId, out var id)) ids[elementId] = id = "e" + ids.Count;
        return id;
    }

    static string Date(int year, int month, int day) => $"{year:0000}-{month:00}-{day:00}";

    static string Time(int hour, int minute, int second, int nanos) =>
        $"{hour:00}:{minute:00}:{second:00}" + (nanos == 0 ? "" : $".{nanos:000000000}".TrimEnd('0'));

    static string Offset(int seconds)
    {
        var s = Math.Abs(seconds);
        return $"{(seconds < 0 ? '-' : '+')}{s / 3600:00}:{s / 60 % 60:00}" + (s % 60 == 0 ? "" : $":{s % 60:00}");
    }

    SortedDictionary<string, object> Properties(IEnumerable<KeyValuePair<string, object>> all)
    {
        var o = Sorted(all);
        foreach (var k in o.Keys.ToList()) o[k] = Value(o[k]);
        return o;
    }

    public object Value(object v)
    {
        switch (v)
        {
            case null or bool or string: return v;
            case long or int: return One("int", Convert.ToString(v, CultureInfo.InvariantCulture));
            case double f: return One("float", Floating(f));
            case byte[] b: return One("bytes", Convert.ToHexString(b).ToLowerInvariant());
            case INode n:
                return One("node", new Dictionary<string, object>
                {
                    ["id"] = Id(n.ElementId), ["labels"] = n.Labels.Order(StringComparer.Ordinal).ToList(), ["properties"] = Properties(n.Properties),
                });
            case IRelationship r:
                return One("relationship", new Dictionary<string, object>
                {
                    ["id"] = Id(r.ElementId), ["type"] = r.Type, ["start"] = Id(r.StartNodeElementId), ["end"] = Id(r.EndNodeElementId),
                    ["properties"] = Properties(r.Properties),
                });
            case IPath p:
                return One("path", new Dictionary<string, object>
                {
                    ["nodes"] = p.Nodes.Select(Value).ToList(), ["relationships"] = p.Relationships.Select(Value).ToList(),
                });
            case Duration d: return One("duration", new object[] { d.Months, d.Days, d.Seconds, (long)d.Nanos });
            case Point p:
                var at = new List<object> { (long)p.SrId, Floating(p.X), Floating(p.Y) };
                if (!double.IsNaN(p.Z)) at.Add(Floating(p.Z));
                return One("point", at);
            case ZonedDateTime z:
                // The driver converts to local time with a wrong offset near the changes to and from summer time, so
                // the instant is what counts: the system knows the offset.
                if (z.Zone is not ZoneId zone)
                {
                    return One("datetime", Date(z.Year, z.Month, z.Day) + "T" + Time(z.Hour, z.Minute, z.Second, z.Nanosecond) + Offset(z.OffsetSeconds));
                }
                var utc = DateTimeOffset.FromUnixTimeSeconds(z.UtcSeconds);
                var t = utc.ToOffset(TimeZoneInfo.FindSystemTimeZoneById(zone.Id).GetUtcOffset(utc));
                return One("datetime", Date(t.Year, t.Month, t.Day) + "T" + Time(t.Hour, t.Minute, t.Second, z.Nanosecond)
                    + Offset((int)t.Offset.TotalSeconds) + $"[{zone.Id}]");
            case LocalDateTime l:
                return One("local_datetime", Date(l.Year, l.Month, l.Day) + "T" + Time(l.Hour, l.Minute, l.Second, l.Nanosecond));
            case LocalDate l: return One("date", Date(l.Year, l.Month, l.Day));
            case OffsetTime o: return One("time", Time(o.Hour, o.Minute, o.Second, o.Nanosecond) + Offset(o.OffsetSeconds));
            case LocalTime o: return One("local_time", Time(o.Hour, o.Minute, o.Second, o.Nanosecond));
            case IVector x:
                return One("vector", new Dictionary<string, object>
                {
                    ["type"] = Vectors.Single(t => t.Value == x.ElementType).Key,
                    ["elements"] = x.UntypedValues.Cast<object>().Select(e => e is float or double
                        ? Floating(Convert.ToDouble(e, CultureInfo.InvariantCulture))
                        : Convert.ToString(e, CultureInfo.InvariantCulture)).ToList(),
                });
            case Guid g: return One("uuid", g.ToString());
            case UnsupportedType u:
                return One("unsupported", new Dictionary<string, object>
                {
                    ["name"] = u.Name, ["message"] = u.Message, ["minimum"] = Version(u.MinimumProtocolVersion.ToString()),
                });
            case IDictionary<string, object> m: return One("map", Properties(m));
            case IEnumerable l: return l.Cast<object>().Select(Value).ToList();
            default: throw new ArgumentException($"no normal form of {v.GetType()}");
        }
    }

    public static object Version(string text) => text.Split('.').Select(x => (object)Whole(x)).ToList();

    // Equal to SCRUB of ../python/norm.py.
    const string Uuids = "[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}";

    static readonly (Regex Pattern, string By)[] Scrubs =
    [
        (new Regex($@"\b\d+:{Uuids}:\d+"), "<element_id>"),
        (new Regex(Uuids), "<uuid>"),
        (new Regex(@"(127\.0\.0\.1|localhost):\d+"), "<address>"),
        (new Regex(@"\b(transaction|query|bolt|Node|NODE|Relationship|RELATIONSHIP|node|relationship|tx)([-(: ])\d+"), "$1$2<n>"),
        (new Regex(@"(latest transaction ID is '|Latest database version is )\d+"), "$1<n>"),
        (new Regex(@"node<\d+>"), "node<n>"),
        (new Regex(@"\[B@[0-9a-f]+"), "[B@<hash>"),
        (new Regex(@"\b(transactionId|clientId)=\d+"), "$1=<n>"),
    ];

    /// <summary>A text without what differs between two runs.</summary>
    public static string Scrub(string text) => text == null ? null : Scrubs.Aggregate(text, (t, s) => s.Pattern.Replace(t, s.By));

    /// <summary>A diagnostic record as JSON.</summary>
    static object Plain(object v) => v switch
    {
        string s => Scrub(s),
        IEnumerable<KeyValuePair<string, object>> m => Sorted(m.Select(p => KeyValuePair.Create(p.Key, Plain(p.Value)))),
        IEnumerable l => l.Cast<object>().Select(Plain).ToList(),
        int i => (long)i,
        _ => v,
    };

    /// <summary>An error: what the server sent, or, for an error of the driver itself, its class. The driver
    /// makes a TransactionTerminatedException itself, with the code of the error that came before.</summary>
    public static Dictionary<string, object> Error(Exception x)
    {
        if (x is not Neo4jException e || e is TransactionTerminatedException || e.Code == null || !Regex.IsMatch(e.Code, @"^(Neo|Memgraph)\."))
        {
            return One("error", new Dictionary<string, object> { ["from"] = "driver", ["class"] = x.GetType().Name });
        }
        var causes = new List<object>();
        for (var c = e.InnerException as Neo4jException; c != null; c = c.InnerException as Neo4jException)
        {
            causes.Add(new Dictionary<string, object>
            {
                ["gql_status"] = c.GqlStatus, ["description"] = Scrub(c.GqlStatusDescription),
                ["classification"] = c.GqlRawClassification, ["message"] = Scrub(c.Message),
            });
        }
        return One("error", new Dictionary<string, object>
        {
            ["from"] = "server", ["code"] = e.Code, ["message"] = Scrub(e.Message), ["gql_status"] = e.GqlStatus,
            ["description"] = Scrub(e.GqlStatusDescription), ["classification"] = e.GqlRawClassification,
            ["diagnostic_record"] = Plain(e.GqlDiagnosticRecord), ["causes"] = causes, ["retryable"] = e.IsRetriable,
        });
    }

    static object Position(IInputPosition p) => p == null ? null : new object[] { (long)p.Line, (long)p.Column, (long)p.Offset };

    public static object Summary(IResultSummary s)
    {
        var c = s.Counters;
        var counters = new Dictionary<string, object>();
        foreach (var (name, n) in new[]
        {
            ("nodes_created", c.NodesCreated), ("nodes_deleted", c.NodesDeleted), ("relationships_created", c.RelationshipsCreated),
            ("relationships_deleted", c.RelationshipsDeleted), ("properties_set", c.PropertiesSet), ("labels_added", c.LabelsAdded),
            ("labels_removed", c.LabelsRemoved), ("indexes_added", c.IndexesAdded), ("indexes_removed", c.IndexesRemoved),
            ("constraints_added", c.ConstraintsAdded), ("constraints_removed", c.ConstraintsRemoved), ("system_updates", c.SystemUpdates),
        })
        {
            if (n != 0) counters[name] = (long)n;
        }
        if (c.ContainsUpdates) counters["contains_updates"] = true;
        if (c.ContainsSystemUpdates) counters["contains_system_updates"] = true;
        return new Dictionary<string, object>
        {
            ["query_type"] = s.QueryType switch
            {
                QueryType.ReadOnly => "r", QueryType.ReadWrite => "rw", QueryType.WriteOnly => "w", QueryType.SchemaWrite => "s", _ => null,
            },
            ["database"] = s.Database?.Name,
            ["counters"] = counters,
            ["times"] = s.ResultAvailableAfter >= TimeSpan.Zero && s.ResultConsumedAfter >= TimeSpan.Zero,
            ["gql"] = s.GqlStatusObjects.Select(g => new Dictionary<string, object>
            {
                ["gql_status"] = g.GqlStatus, ["description"] = Scrub(g.StatusDescription), ["classification"] = g.RawClassification,
                ["severity"] = g.RawSeverity, ["position"] = Position(g.Position), ["diagnostic_record"] = Plain(g.DiagnosticRecord),
            }).ToList(),
            ["notifications"] = (s.Notifications ?? []).Select(n => new Dictionary<string, object>
            {
                ["code"] = n.Code, ["title"] = n.Title, ["description"] = Scrub(n.Description), ["severity"] = n.RawSeverityLevel,
                ["category"] = n.RawCategory, ["position"] = Position(n.Position),
            }).ToList(),
        };
    }
}
