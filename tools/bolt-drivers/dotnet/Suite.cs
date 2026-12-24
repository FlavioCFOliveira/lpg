using System.Diagnostics;
using System.Text.Encodings.Web;
using System.Text.Json;
using Neo4j.Driver;

/// <summary>What the dialect of the server cannot say.</summary>
sealed class NotInDialect(string why) : Exception(why);

/// <summary>What the scenarios share. See Program.cs for the options.</summary>
sealed class Suite : IAsyncDisposable
{
    static readonly JsonSerializerOptions Text = new() { Encoder = JavaScriptEncoder.UnsafeRelaxedJsonEscaping };

    public readonly Dictionary<string, string> A;
    public readonly JsonElement Inputs;
    public readonly IAuthToken Auth;
    public readonly IDriver D;
    public Norm Norm = new();
    readonly JsonElement queries;

    public Suite(Dictionary<string, string> a)
    {
        A = a;
        queries = Read(Path.Combine(a["home"], "queries.json")).GetProperty("queries");
        Inputs = Read(a["inputs"]);
        Auth = a["phase"] == "noauth" ? AuthTokens.None : AuthTokens.Basic(a["user"], a["password"]);
        D = Driver();
    }

    public static JsonElement Read(string path) => JsonDocument.Parse(File.ReadAllText(path)).RootElement;

    public static string Json(object v) => JsonSerializer.Serialize(v, Text);

    public ValueTask DisposeAsync() => D.DisposeAsync();

    public IDriver Driver(string scheme = "bolt", IAuthToken auth = null, Action<ConfigBuilder> config = null) =>
        GraphDatabase.Driver($"{scheme}://{A["address"]}", auth ?? Auth, c =>
        {
            c.WithMaxTransactionRetryTime(TimeSpan.FromSeconds(20));
            config?.Invoke(c);
        });

    /// <summary>The text of a statement in the server's dialect.</summary>
    public string Q(string key)
    {
        var e = queries.GetProperty(key);
        if (!e.TryGetProperty(A["dialect"], out var text)) text = e.GetProperty("text");
        return text.GetString() ?? throw new NotInDialect(e.GetProperty("why").GetString());
    }

    public static Dictionary<string, object> P(params (string, object)[] all) => all.ToDictionary(x => x.Item1, x => x.Item2);

    public static List<long> Range(int from, int n) => Enumerable.Range(from, n).Select(i => (long)i).ToList();

    public static object[] Values(IRecord r) => r.Keys.Select((_, i) => r[i]).ToArray();

    /// <summary>The rows of a result as the driver gives them.</summary>
    public static async Task<List<object[]>> Raw(Task<IResultCursor> r) => await (await r).ToListAsync(Values);

    public async Task<List<object>> Rows(IAsyncQueryRunner x, string key, params (string, object)[] p) =>
        await (await x.RunAsync(Q(key), P(p))).ToListAsync(r => (object)Values(r).Select(Norm.Value).ToList());

    /// <summary>Runs one statement to its end, in a session of its own: its rows.</summary>
    public async Task<List<object>> Run(string key, params (string, object)[] p)
    {
        await using var x = D.AsyncSession();
        return await Rows(x, key, p);
    }

    public async Task<IResultSummary> Do(IAsyncQueryRunner x, string key, params (string, object)[] p) =>
        await (await x.RunAsync(Q(key), P(p))).ConsumeAsync();

    public static object First(List<object> rows) => ((List<object>)rows[0])[0];

    public static double Seconds(long since) => Stopwatch.GetElapsedTime(since).TotalSeconds;

    /// <summary>Empties the graph. A transaction that an earlier scenario left running may hold its locks: it gets 30 s
    /// to end.</summary>
    public async Task Wipe()
    {
        var at = Stopwatch.GetTimestamp();
        while (true)
        {
            try
            {
                await Run("wipe");
                return;
            }
            catch (Neo4jException e) when (e.IsRetriable && Seconds(at) < 30)
            {
                await Task.Delay(200);
            }
        }
    }

    public async Task<object> K(int i, IAsyncQueryRunner x = null) =>
        First(x == null ? await Run("get_k", ("i", i)) : await Rows(x, "get_k", ("i", i)));

    public static bool Same(object a, object b) => Json(a) == Json(b);

    public async Task<long> Count() => long.Parse((string)((Dictionary<string, object>)First(await Run("count_n")))["int"]);

    public Task Numbers(int n) => Run("insert_many", ("l", Range(1, n)));

    /// <summary>The result, or the normal form of its error.</summary>
    public static async Task<object> Attempt<T>(Func<Task<T>> f)
    {
        try
        {
            return await f();
        }
        catch (Exception e) when (e is not NotInDialect)
        {
            return Norm.Error(e);
        }
    }

    public static Task<object> Outcome(Func<Task> f) => Attempt(async () =>
    {
        await f();
        return "ok";
    });

    public static bool Failed(object outcome) => outcome is not "ok";
}
