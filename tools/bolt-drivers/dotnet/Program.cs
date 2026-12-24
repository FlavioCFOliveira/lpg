// The scenarios of ../scenarios.json with the official .NET driver:
//
//     dotnet Suite.dll --home dir --address host:port --user u --password p --dialect cypher|gql|memgraph
//         --database name --inputs inputs.json --phase auth|noauth|generated --out file [--only prefix]
//
// --home is the directory of scenarios.json.

using System.Diagnostics;
using System.Text.Json;
using Neo4j.Driver;

var a = args.Chunk(2).ToDictionary(x => x[0][2..], x => x[1]);
string phase = a["phase"], only = a.GetValueOrDefault("only", "");
var catalogue = Suite.Read(Path.Combine(a["home"], "scenarios.json"));
var entries = catalogue.GetProperty("scenarios").EnumerateObject().ToDictionary(x => x.Name, x => x.Value);
var impossible = catalogue.GetProperty("not_possible");
var scenarios = Scenarios.All;
var differ = scenarios.Keys.Except(entries.Keys).Concat(entries.Keys.Except(scenarios.Keys)).ToList();
if (differ.Count > 0)
{
    Console.Error.WriteLine($"dotnet suite and scenarios.json differ: {string.Join(", ", differ)}");
    return 1;
}
await using var s = new Suite(a);
foreach (var v in s.Inputs.GetProperty("values").EnumerateObject()) scenarios["value.param." + v.Name] = Scenarios.Parameter(v.Value);
var results = new SortedDictionary<string, object>(StringComparer.Ordinal);
var broken = 0;
foreach (var (name, f) in scenarios)
{
    var its = entries.TryGetValue(name, out var e) && e.ValueKind == JsonValueKind.Object ? e.GetProperty("phase").GetString() : "auth";
    if (its != phase || !name.StartsWith(only, StringComparison.Ordinal)) continue;
    if (impossible.TryGetProperty(name, out var why) && why.TryGetProperty("dotnet", out why))
    {
        results[name] = Suite.P(("not_possible", why.GetString()));
        continue;
    }
    var at = Stopwatch.GetTimestamp();
    try
    {
        s.Norm = new Norm();
        if (phase != "noauth") await s.Wipe();
        results[name] = await f(s);
    }
    catch (NotInDialect x)
    {
        results[name] = Suite.P(("not_in_dialect", x.Message));
    }
    catch (Exception x)
    {
        // A broken scenario is a result too.
        Console.Error.WriteLine($"dotnet: {name} is broken: {(only == "" ? x.GetType().Name + ": " + x.Message : x)}");
        broken++;
        results[name] = Suite.P(("broken", Norm.Scrub($"{x.GetType().Name}: {x.Message}")));
    }
    if (Suite.Seconds(at) > 5) Console.Error.WriteLine($"dotnet: {name} took {Suite.Seconds(at):0.0} s");
}
if (phase != "noauth") await s.Wipe();
File.WriteAllText(a["out"], Suite.Json(results) + "\n");
var version = FileVersionInfo.GetVersionInfo(typeof(IDriver).Assembly.Location).ProductVersion.Split('+')[0];
Console.WriteLine($"dotnet {version}: {results.Count} scenarios of phase {phase}, {broken} broken");
return 0;
