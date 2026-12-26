using System.Diagnostics;
using System.Text;
using System.Text.Json;
using Neo4j.Driver;
using static Suite;

/// <summary>The scenarios, in the order of ../python/suite.py, which says more about each.</summary>
static class Scenarios
{
    public static readonly Dictionary<string, Func<Suite, Task<object>>> All = new();

    static void On(string name, Func<Suite, Task<object>> f) => All.Add(name, f);

    public static Func<Suite, Task<object>> Parameter(JsonElement typed) =>
        s => Attempt(async () => First(await s.Run("echo", ("v", Norm.ToDriver(typed)))));

    static Scenarios()
    {
        Connection();
        Values();
        Transactions();
        Streams();
        Summaries();
        Errors();
        BookmarkScenarios();
        Options();
        Concurrency();
        Managed();
    }

    // Connection and authentication

    static async Task<Dictionary<string, object>> Info(Suite s, IDriver d)
    {
        await using var x = d.AsyncSession();
        var i = (await s.Do(x, "one")).Server;
        return P(("agent", i.Agent), ("protocol", Norm.Version(i.ProtocolVersion)), ("address_is_the_one_given", i.Address == s.A["address"]));
    }

    static async Task<object> Login(Suite s, IAuthToken auth, string scheme = "bolt")
    {
        await using var d = s.Driver(scheme, auth);
        return await Outcome(d.VerifyConnectivityAsync);
    }

    static IAuthToken Wrong => AuthTokens.Basic("nobody", "wrong-password");

    /// <summary>One statement with `auth` for its session, on a pool that has a connection, then one with the driver's
    /// own.</summary>
    static async Task<object> SessionAuth(Suite s, IAuthToken auth)
    {
        await using var d = s.Driver();
        await d.VerifyConnectivityAsync();
        var both = new List<object>();
        foreach (var x in new[] { auth, null })
        {
            await using var session = d.AsyncSession(c =>
            {
                if (x != null) c.WithAuthToken(x);
            });
            both.Add(await Attempt(() => Raw(session.RunAsync(s.Q("one")))));
        }
        return both;
    }

    /// <summary>The rows of a statement, and the database that its summary names.</summary>
    static async Task<Dictionary<string, object>> RowsAndDatabase(Suite s, IAsyncSession x)
    {
        var r = await x.RunAsync(s.Q("one"));
        var rows = await r.ToListAsync(Suite.Values);
        return P(("rows", rows), ("database", (await r.ConsumeAsync()).Database.Name));
    }

    static Task<object> InDatabase(Suite s, string name) => Attempt(async () =>
    {
        await using var x = s.D.AsyncSession(c => c.WithDatabase(name));
        return await RowsAndDatabase(s, x);
    });

    static async Task<object> Number(IAsyncQueryRunner x, string text, params (string, object)[] p) =>
        (await (await x.RunAsync(text, P(p))).SingleAsync())[0];

    static void Connection()
    {
        On("connect.bolt", async s => await Info(s, s.D));
        On("connect.neo4j", async s =>
        {
            await using var d = s.Driver("neo4j");
            var o = await Info(s, d);
            await using (var x = d.AsyncSession()) o["write"] = await x.ExecuteWriteAsync(t => Number(t, s.Q("insert_n_return"), ("i", 1)));
            await using (var x = d.AsyncSession(c => c.WithDefaultAccessMode(AccessMode.Read)))
            {
                var r = await x.RunAsync(s.Q("count_n"));
                o["read"] = (await r.SingleAsync())[0];
                o["database"] = (await r.ConsumeAsync()).Database.Name;
            }
            return o;
        });
        On("connect.neo4j_database", async s =>
        {
            await using var d = s.Driver("neo4j");
            await using var x = d.AsyncSession(c => c.WithDatabase(s.A["database"]));
            return await RowsAndDatabase(s, x);
        });
        On("connect.neo4j_unknown_database", async s =>
        {
            await using var d = s.Driver("neo4j");
            await using var x = d.AsyncSession(c => c.WithDatabase("nosuchdb"));
            return await Attempt(() => Raw(x.RunAsync(s.Q("one"))));
        });
        On("connect.execute_query", async s =>
        {
            var r = await s.D.ExecutableQuery(s.Q("insert_n_return")).WithParameters(P(("i", 7))).ExecuteAsync();
            return P(("keys", r.Keys), ("rows", r.Result.Select(x => s.Norm.Value(Suite.Values(x))).ToList()), ("summary", Norm.Summary(r.Summary)));
        });

        On("auth.basic", s => Login(s, s.Auth));
        On("auth.wrong_password", async s => P(("bolt", await Login(s, AuthTokens.Basic(s.A["user"], "wrong-password")))));
        On("auth.unknown_user", async s => P(("bolt", await Login(s, Wrong)), ("neo4j", await Login(s, Wrong, "neo4j"))));
        On("auth.none_refused", s => Login(s, AuthTokens.None));
        On("auth.unknown_scheme", s => Login(s, AuthTokens.Custom("u", "c", "", "nosuchscheme")));
        On("auth.verify", async s => P(("right", await Attempt(() => s.D.VerifyAuthenticationAsync(s.Auth))),
            ("wrong", await Attempt(() => s.D.VerifyAuthenticationAsync(Wrong)))));
        On("auth.session", s => SessionAuth(s, AuthTokens.Basic(s.A["user"], s.A["password"], "native")));
        On("auth.session_wrong", s => SessionAuth(s, Wrong));
    }

    static void Values()
    {
        On("value.scalar_literals", async s => await s.Run("scalar_literals"));
        foreach (var kind in new[] { "temporal", "vector", "uuid" })
        {
            On($"value.{kind}_literal" + (kind == "temporal" ? "s" : ""), s => Attempt(() => s.Run($"{kind}_literal" + (kind == "temporal" ? "s" : ""))));
        }
        On("value.elements", async s => await s.Run("insert_element_values"));
        On("value.path", async s =>
        {
            await s.Run("insert_element_values");
            return P(("path", await s.Run("path")), ("path_reversed", await s.Run("path_reversed")), ("path_zero", await s.Run("path_zero")));
        });
        On("value.path_undirected", async s =>
        {
            await s.Run("insert_undirected");
            return P(("path_undirected", await s.Run("path_undirected")),
                ("path_undirected_reversed", await s.Run("path_undirected_reversed")),
                ("path_undirected_loop", await s.Run("path_undirected_loop")));
        });
        On("value.elements_nested", async s =>
        {
            await s.Run("insert_element_values");
            return await s.Run("elements_nested");
        });
        On("value.node_as_parameter", async s =>
        {
            await using var x = s.D.AsyncSession();
            var node = await Number(x, s.Q("insert_element_values"));
            return await Attempt(() => s.Rows(x, "echo", ("v", node)));
        });
    }

    static void Transactions()
    {
        On("tx.autocommit", async s =>
        {
            await s.Run("insert_n", ("i", 1));
            return await s.Run("read_n");
        });
        On("tx.autocommit_unconsumed", async s =>
        {
            await using (var x = s.D.AsyncSession()) await x.RunAsync(s.Q("insert_n"), P(("i", 1)));
            await using (var x = s.D.AsyncSession()) await x.RunAsync(s.Q("insert_n_return"), P(("i", 2)));
            return await s.Run("read_n");
        });
        On("tx.commit", async s =>
        {
            Dictionary<string, object> o;
            await using (var x = s.D.AsyncSession())
            {
                await using var t = await x.BeginTransactionAsync();
                await s.Do(t, "insert_n", ("i", 1));
                o = P(("inside", await s.Rows(t, "read_n")), ("outside", await s.Run("read_n")));
                await t.CommitAsync();
            }
            o["after"] = await s.Run("read_n");
            return o;
        });
        On("tx.rollback", async s =>
        {
            await using (var x = s.D.AsyncSession())
            {
                await using var t = await x.BeginTransactionAsync();
                await s.Do(t, "insert_n", ("i", 1));
                await t.RollbackAsync();
            }
            return await s.Count();
        });
        On("tx.close", async s =>
        {
            await using var x = s.D.AsyncSession();
            var t = await x.BeginTransactionAsync();
            await s.Do(t, "insert_n", ("i", 1));
            await t.DisposeAsync();
            return P(("count", await s.Count()), ("session_goes_on", await s.Rows(x, "one")));
        });
        On("tx.session_close", async s =>
        {
            await using (var x = s.D.AsyncSession())
            {
                var t = await x.BeginTransactionAsync();
                await t.RunAsync(s.Q("insert_n"), P(("i", 1)));
            }
            return await s.Count();
        });
        On("tx.run_after_commit", async s =>
        {
            await using var x = s.D.AsyncSession();
            var t = await x.BeginTransactionAsync();
            await t.CommitAsync();
            return P(("run", await Outcome(() => t.RunAsync(s.Q("one")))), ("commit", await Outcome(t.CommitAsync)));
        });
        On("tx.second_begin", async s =>
        {
            await using var x = s.D.AsyncSession();
            await using var t = await x.BeginTransactionAsync();
            return await Outcome(x.BeginTransactionAsync);
        });
        On("tx.repeatable_read", async s =>
        {
            await s.Run("insert_n", ("i", 1));
            await s.Run("set_n", ("i", 1), ("k", 1));
            await using var x = s.D.AsyncSession();
            await using var t = await x.BeginTransactionAsync();
            var first = await s.K(1, t);
            await s.Run("set_n", ("i", 1), ("k", 2));
            return P(("first", first), ("second", await s.K(1, t)), ("commit", await Outcome(t.CommitAsync)));
        });
        On("tx.gql_statements", async s =>
        {
            var o = P();
            foreach (var k in new[] { "gql_start_transaction", "gql_commit", "gql_rollback", "gql_session_set", "gql_session_close" })
            {
                o[k] = await Attempt(() => s.Run(k));
            }
            await using var x = s.D.AsyncSession();
            var t = await x.BeginTransactionAsync();
            o["commit_inside_a_transaction"] = await Attempt(() => s.Rows(t, "gql_commit"));
            return o;
        });
    }

    static IAsyncSession Fetching(IDriver d, long size) => d.AsyncSession(c => c.WithFetchSize(size));

    static async Task<object> ReadAll(Suite s, long fetchSize)
    {
        await using var x = Fetching(s.D, fetchSize);
        var got = await (await x.RunAsync(s.Q("range"), P(("l", Suite.Range(0, 5000))))).ToListAsync(r => (long)r[0]);
        return P(("rows", got.Count), ("in_order", got.SequenceEqual(Suite.Range(0, 5000))));
    }

    static async Task<object> Next(IResultCursor r) => await r.FetchAsync() ? r.Current[0] : throw new InvalidOperationException("no row");

    static void Streams()
    {
        On("stream.small_fetch", s => ReadAll(s, 7));
        On("stream.fetch_all", s => ReadAll(s, Config.Infinite));
        foreach (var consume in new[] { true, false })
        {
            On(consume ? "stream.partial_consume" : "stream.partial_next_run", async s =>
            {
                await using var x = Fetching(s.D, 2);
                var r = await x.RunAsync(s.Q("range"), P(("l", Suite.Range(0, 5000))));
                var o = P(("read", new[] { await Next(r), await Next(r), await Next(r) }));
                if (consume) o["summary"] = Norm.Summary(await r.ConsumeAsync());
                o["next"] = await s.Rows(x, "one");
                return o;
            });
        }
        On("stream.several_open", async s =>
        {
            await using var x = Fetching(s.D, 2);
            await using var t = await x.BeginTransactionAsync();
            var open = new List<IResultCursor>();
            foreach (var b in new[] { 0, 10, 20 }) open.Add(await t.RunAsync(s.Q("range"), P(("l", Suite.Range(b, 7)))));
            var turns = new List<object>();
            for (var i = 0; i < 7; i++) turns.Add(new[] { await Next(open[0]), await Next(open[1]), await Next(open[2]) });
            return P(("turns", turns), ("commit", await Outcome(t.CommitAsync)));
        });
        On("stream.empty", async s =>
        {
            await using var x = s.D.AsyncSession();
            var r = await x.RunAsync(s.Q("empty"));
            return P(("keys", await r.KeysAsync()), ("rows", await r.ToListAsync(Suite.Values)), ("summary", Norm.Summary(await r.ConsumeAsync())));
        });
        On("stream.columns", async s =>
        {
            await using var x = s.D.AsyncSession();
            var r = await x.RunAsync(s.Q("columns"));
            return P(("keys", await r.KeysAsync()), ("rows", await r.ToListAsync(Suite.Values)));
        });
        On("stream.duplicate_columns", s => Attempt(() => s.Run("duplicate_columns")));
        On("stream.large_value", async s =>
        {
            var text = new StringBuilder().Insert(0, "é0123456789abcde", 65536).ToString();
            await using var x = s.D.AsyncSession();
            var got = (string)await Number(x, s.Q("echo"), ("v", text));
            return P(("bytes", Encoding.UTF8.GetByteCount(got)), ("equal", got == text));
        });
        On("stream.many_columns", async s =>
        {
            var all = Suite.Range(0, 300);
            await using var x = s.D.AsyncSession();
            var r = await x.RunAsync("RETURN " + string.Join(", ", all.Select(i => $"$p{i} AS c{i}")), all.ToDictionary(i => $"p{i}", i => (object)i));
            var row = await r.SingleAsync();
            return P(("keys", row.Keys.Count), ("equal", Suite.Values(row).Cast<long>().SequenceEqual(all)));
        });
    }

    static async Task<object> Summarise(Suite s, IDriver d, string key, params (string, object)[] p)
    {
        await using var x = d.AsyncSession();
        return Norm.Summary(await s.Do(x, key, p));
    }

    static Task<object> Summarise(Suite s, string key, params (string, object)[] p) => Summarise(s, s.D, key, p);

    static void Summaries()
    {
        On("summary.insert", async s => P(("node", await Summarise(s, "insert_n", ("i", 1))), ("graph", await Summarise(s, "insert_element_values"))));
        On("summary.insert_return", s => Summarise(s, "insert_n_return", ("i", 1)));
        On("summary.set", async s =>
        {
            await s.Numbers(2);
            return P(("property", await Summarise(s, "set_n", ("i", 1), ("k", 5))), ("no_match", await Summarise(s, "set_n", ("i", 9), ("k", 5))),
                ("same_value", await Summarise(s, "set_n", ("i", 1), ("k", 5))), ("label", await Summarise(s, "set_label")),
                ("remove", await Summarise(s, "remove_label_property")));
        });
        On("summary.delete", async s =>
        {
            await s.Run("insert_element_values");
            return await Summarise(s, "detach_delete_n");
        });
        On("summary.read", async s => P(("no_rows", await Summarise(s, "empty")), ("rows", await Summarise(s, "one"))));
        On("summary.schema", async s =>
        {
            try
            {
                return await Summarise(s, "schema_change");
            }
            finally
            {
                if (s.Q("schema_undo") != "") await s.Run("schema_undo");
            }
        });
        On("summary.notification", s => Summarise(s, "unknown_label"));
        On("summary.warning", s => Summarise(s, "sum_with_null"));
        On("summary.cartesian", async s =>
        {
            await s.Numbers(2);
            return await Summarise(s, "cartesian");
        });
        On("summary.notifications_off", async s =>
        {
            await s.Numbers(2);
            await using var d = s.Driver(config: c => c.WithNotificationsDisabled());
            return await Attempt(() => Summarise(s, d, "unknown_label"));
        });
        On("summary.notifications_severity", async s =>
        {
            await s.Numbers(2);
            await using var d = s.Driver(config: c => c.WithNotifications(Severity.Warning, (Category[])null));
            return P(("warning", await Attempt(() => Summarise(s, d, "unknown_label"))), ("information", await Attempt(() => Summarise(s, d, "cartesian"))));
        });
    }

    static void Errors()
    {
        foreach (var (name, key, p) in new (string, string, (string, object)[])[]
        {
            ("syntax", "syntax_error", []), ("missing_parameter", "missing_parameter", []), ("type", "type_error", []),
            ("type_runtime", "type_error_runtime", [("v", true)]), ("division", "division", [("v", 0)]),
            ("unknown_function", "unknown_function", []), ("unknown_variable", "unknown_variable", []),
            ("unknown_procedure", "unknown_procedure", []),
        })
        {
            On("error." + name, s => Attempt(() => s.Run(key, p)));
        }
        On("error.mid_stream", async s =>
        {
            await using var x = Fetching(s.D, 2);
            IResultCursor r = null;
            var o = P(("at", "run"));
            var n = 0;
            var end = await Outcome(async () =>
            {
                r = await x.RunAsync(s.Q("division_mid_stream"), P(("l", Enumerable.Repeat(1L, 10).Concat([0L, 1L]).ToList())));
                o["at"] = "stream";
                while (await r.FetchAsync()) n++;
            });
            if (r != null) o["rows_before"] = n;
            if (end is Dictionary<string, object> e) o["error"] = e["error"];
            return o;
        });
        On("error.constraint", async s =>
        {
            if (s.Q("constraint_create") != "") await s.Run("constraint_create");
            await s.Run("constraint_insert", ("k", 1));
            var o = P(("autocommit", await Attempt(() => s.Run("constraint_insert", ("k", 1)))));
            await using var x = s.D.AsyncSession();
            var t = await x.BeginTransactionAsync();
            o["statement"] = await Outcome(() => s.Do(t, "constraint_insert", ("k", 1)));
            o["commit"] = await Outcome(t.CommitAsync);
            return o;
        });
        On("error.delete_connected", async s =>
        {
            await s.Run("insert_element_values");
            return await Attempt(() => s.Run("delete_n"));
        });
        On("error.in_schema", async s =>
        {
            if (s.Q("create_schema") != "") await s.Run("create_schema");
            try
            {
                return await Attempt(() => s.Run("unknown_variable_in_schema"));
            }
            finally
            {
                if (s.Q("drop_schema") != "") await s.Run("drop_schema");
            }
        });
        On("error.empty_text", async s =>
        {
            await using var x = s.D.AsyncSession();
            return P(("empty", await Attempt(() => Raw(x.RunAsync("")))), ("space", await Attempt(() => Raw(x.RunAsync(" ")))));
        });
        On("error.connection_after", async s =>
        {
            await using var d = s.Driver(config: c => c.WithMaxConnectionPoolSize(1));
            await using var x = d.AsyncSession();
            return P(("failed", Failed(await Outcome(() => s.Do(x, "syntax_error")))), ("same_session", await Raw(x.RunAsync(s.Q("one")))),
                ("explicit", await x.ExecuteReadAsync(t => Raw(t.RunAsync(s.Q("one"))))));
        });
        On("error.in_transaction", async s =>
        {
            Dictionary<string, object> o;
            await using (var x = s.D.AsyncSession())
            {
                var t = await x.BeginTransactionAsync();
                await s.Do(t, "insert_n", ("i", 1));
                o = P(("failure", Failed(await Outcome(() => s.Do(t, "division", ("v", 0))))), ("next_run", await Outcome(() => s.Do(t, "one"))),
                    ("commit", await Outcome(t.CommitAsync)));
                await t.DisposeAsync();
                o["session_goes_on"] = await s.Rows(x, "one");
            }
            o["stored"] = await s.Count();
            return o;
        });
    }

    static string[] Marks(IAsyncSession x) => x.LastBookmarks?.Values ?? [];

    static async Task<string[]> MarksOfWrite(Suite s, int i, params string[] bookmarks)
    {
        await using var x = s.D.AsyncSession(c => c.WithBookmarks(Bookmarks.From(bookmarks)));
        await s.Do(x, "insert_n", ("i", i));
        return Marks(x);
    }

    static async Task<object> CountAfter(Suite s, string[] bookmarks)
    {
        await using var x = s.D.AsyncSession(c => c.WithBookmarks(Bookmarks.From(bookmarks)));
        return await Number(x, s.Q("count_n"));
    }

    static async Task<object> WithBookmark(Suite s, string text)
    {
        var o = P();
        foreach (var name in new[] { "autocommit", "begin" })
        {
            var at = Stopwatch.GetTimestamp();
            await using (var x = s.D.AsyncSession(c => c.WithBookmarks(Bookmarks.From(text))))
            {
                o[name] = await Outcome(async () => await s.Do(name == "begin" ? await x.BeginTransactionAsync() : x, "one"));
            }
            o[name + "_waited"] = Seconds(at) > 1;
        }
        return o;
    }

    /// <summary>As in ../python/suite.py.</summary>
    static string Altered(string mark, bool foreign)
    {
        if (mark.StartsWith("FB:", StringComparison.Ordinal))
        {
            var b = Convert.FromBase64String(mark[3..]);
            if (foreign) b[5] ^= 0xFF;
            else b = [.. b[..19], 0xCA, 0x7F, 0xFF, 0xFF, 0, 0x90];
            return "FB:" + Convert.ToBase64String(b);
        }
        var at = mark.LastIndexOf(':');
        if (foreign) return at < 0 ? null : (mark.StartsWith("00000000", StringComparison.Ordinal) ? "11111111" : "00000000") + mark[8..];
        return mark[..(at + 1)] + (long.Parse(mark[(at + 1)..]) + 1_000_000_000);
    }

    static async Task<object> AlteredBookmark(Suite s, bool foreign)
    {
        var marks = await MarksOfWrite(s, 1);
        if (marks.Length == 0) return "the server gives no bookmark";
        var text = Altered(marks[0], foreign);
        return text == null ? "the server's bookmarks do not name a database" : await WithBookmark(s, text);
    }

    static void BookmarkScenarios()
    {
        On("bookmark.commit", async s =>
        {
            await using var x = s.D.AsyncSession();
            async Task<string[]> Written(int i, Func<IAsyncTransaction, Task> end)
            {
                await using var t = await x.BeginTransactionAsync();
                await s.Do(t, "insert_n", ("i", i));
                await end(t);
                return Marks(x);
            }
            var start = Marks(x);
            var a = await Written(1, t => t.CommitAsync());
            await s.Do(x, "insert_n", ("i", 2));
            var b = Marks(x);
            await s.Do(x, "one");
            var c = Marks(x);
            var d = await Written(3, t => t.RollbackAsync());
            await Outcome(() => s.Do(x, "syntax_error"));
            var e = Marks(x);
            return P(("new_session", start.Length), ("commit", a.Length), ("autocommit", b.Length), ("autocommit_new", !Same(a, b)),
                ("read", c.Length), ("read_new", !Same(b, c)), ("rollback_new", !Same(c, d)), ("failure_new", !Same(d, e)));
        });
        On("bookmark.chain", async s =>
        {
            string[] b = [];
            var seen = new List<object>();
            for (var i = 1; i < 6; i++)
            {
                b = await MarksOfWrite(s, i, b);
                seen.Add(await CountAfter(s, b));
            }
            return seen;
        });
        On("bookmark.several", async s =>
        {
            string[] b = [.. await MarksOfWrite(s, 1), .. await MarksOfWrite(s, 2)];
            return P(("given", b.Length), ("count", await CountAfter(s, b)));
        });
        On("bookmark.malformed", async s => P(("word", await WithBookmark(s, "garbage")),
            ("uuid_and_number", await WithBookmark(s, "0190b5c0-0000-7000-8000-000000000000:12")), ("empty", await WithBookmark(s, ""))));
        On("bookmark.foreign", s => AlteredBookmark(s, true));
        On("bookmark.future", s => AlteredBookmark(s, false));
    }

    static async Task<object> Impersonate(Suite s, string user)
    {
        await using var x = s.D.AsyncSession(c => c.WithImpersonatedUser(user));
        return await Attempt(() => Raw(x.RunAsync(s.Q("one"))));
    }

    static async Task<object> SeenMetadata(Suite s, Dictionary<string, object> metadata)
    {
        var text = s.Q("transactions_metadata");
        async Task<object> Column(Task<IResultCursor> r) => await (await r).ToListAsync(y => s.Norm.Value(y[0]));
        await using var x = s.D.AsyncSession();
        var o = P(("autocommit", await Attempt(() => Column(x.RunAsync(text, c => c.WithMetadata(metadata))))));
        await using var t = await x.BeginTransactionAsync(c => c.WithMetadata(metadata));
        o["begin"] = await Attempt(() => Column(t.RunAsync(text)));
        return o;
    }

    static Action<TransactionConfigBuilder> Timeout(int millis) => c => c.WithTimeout(TimeSpan.FromMilliseconds(millis));

    static void Options()
    {
        On("mode.read", async s =>
        {
            Dictionary<string, object> o;
            await using (var x = s.D.AsyncSession(c => c.WithDefaultAccessMode(AccessMode.Read)))
            {
                o = P(("write", await Outcome(() => s.Do(x, "insert_n", ("i", 1)))), ("read", await s.Rows(x, "one")));
            }
            o["stored"] = await s.Count();
            return o;
        });
        On("mode.read_transaction", async s =>
        {
            await using var x = s.D.AsyncSession();
            var write = await Outcome(() => x.ExecuteReadAsync(t => s.Do(t, "insert_n", ("i", 1))));
            return P(("write", write), ("stored", await s.Count()));
        });
        On("db.named", s => InDatabase(s, s.A["database"]));
        On("db.name_case", s => InDatabase(s, s.A["database"].ToUpperInvariant()));
        On("db.illegal_name", s => InDatabase(s, "no such/db!"));
        On("db.unknown", async s =>
        {
            await using var x = s.D.AsyncSession(c => c.WithDatabase("nosuchdb"));
            return P(("autocommit", await InDatabase(s, "nosuchdb")), ("begin", await Outcome(x.BeginTransactionAsync)));
        });
        On("impersonation.self", s => Impersonate(s, s.A["user"]));
        On("impersonation.other", s => Impersonate(s, "nobody"));
        On("metadata.visible", s => SeenMetadata(s, P(("app", "x"))));
        On("metadata.types", s => SeenMetadata(s, P(("n", 1L), ("l", new List<object> { 1L, "a" }), ("m", P(("k", null))))));
        On("timeout.autocommit", async s =>
        {
            await s.Numbers(200);
            await using var x = s.D.AsyncSession();
            var at = Stopwatch.GetTimestamp();
            var result = await Attempt(() => Raw(x.RunAsync(s.Q("long"), Timeout(500))));
            return P(("result", result), ("within_10_s", Seconds(at) < 10), ("session_goes_on", await s.Rows(x, "one")));
        });
        On("timeout.transaction", async s =>
        {
            await s.Numbers(200);
            await using var x = s.D.AsyncSession();
            var t = await x.BeginTransactionAsync(Timeout(500));
            var o = P(("run", await Attempt(() => Raw(t.RunAsync(s.Q("long"))))), ("commit", await Outcome(t.CommitAsync)));
            await t.DisposeAsync();
            o["session_goes_on"] = await s.Rows(x, "one");
            return o;
        });
        On("timeout.idle", async s =>
        {
            Dictionary<string, object> o;
            await using (var x = s.D.AsyncSession())
            {
                var t = await x.BeginTransactionAsync(Timeout(500));
                await s.Do(t, "insert_n", ("i", 1));
                await Task.Delay(3000);
                o = P(("run", await Attempt(() => Raw(t.RunAsync(s.Q("one"))))), ("commit", await Outcome(t.CommitAsync)));
                await t.DisposeAsync();
                o["session_goes_on"] = await s.Rows(x, "one");
            }
            o["stored"] = await s.Count();
            return o;
        });
        On("timeout.not_reached", async s =>
        {
            await using var x = s.D.AsyncSession();
            return await Raw(x.RunAsync(s.Q("one"), Timeout(30_000)));
        });
        On("timeout.zero", async s =>
        {
            await using var x = s.D.AsyncSession();
            return await Attempt(() => Raw(x.RunAsync(s.Q("one"), Timeout(0))));
        });
    }

    static void Concurrency()
    {
        On("cancel.running", async s =>
        {
            await s.Numbers(200);
            var d = s.Driver();
            var x = d.AsyncSession();
            var work = Outcome(async () =>
            {
                var t = await x.BeginTransactionAsync();
                await s.Do(t, "set_n", ("i", 1), ("k", 99));
                await s.Do(t, "long");
            });
            await Task.Delay(1500);
            // The driver has no other way to stop a statement of a transaction.
            var closed = Outcome(async () => await d.DisposeAsync());
            await Task.WhenAny(work, Task.Delay(20_000));
            var at = Stopwatch.GetTimestamp();
            return P(("client", work.IsCompleted && Failed(work.Result) ? "cancelled" : "finished"), ("k_after", await s.K(1)),
                ("lock", await Outcome(() => s.Run("set_n", ("i", 1), ("k", 1)))), ("free_within_10_s", Seconds(at) < 10));
        });
        On("cancel.stream", async s =>
        {
            await using var d = s.Driver(config: c => c.WithMaxConnectionPoolSize(1));
            await using (var x = Fetching(d, 2))
            {
                var t = await x.BeginTransactionAsync();
                await Next(await t.RunAsync(s.Q("range"), P(("l", Suite.Range(0, 5000)))));
            }
            await using var y = d.AsyncSession();
            return await Raw(y.RunAsync(s.Q("one")));
        });
        On("concurrent.sessions", async s =>
        {
            var outcomes = await Task.WhenAll(Enumerable.Range(0, 8).Select(b => Outcome(async () =>
            {
                await using var x = s.D.AsyncSession();
                for (var i = 0; i < 10; i++) await s.Do(x, "insert_n", ("i", b * 10 + i));
            })));
            return P(("outcomes", outcomes), ("count", await s.Count()));
        });
        On("concurrent.readers_during_write", async s =>
        {
            await s.Numbers(1);
            await s.Run("set_n", ("i", 1), ("k", 1));
            await using var x = s.D.AsyncSession();
            await using var t = await x.BeginTransactionAsync();
            await s.Do(t, "set_n", ("i", 1), ("k", 2));
            var at = Stopwatch.GetTimestamp();
            return P(("read", await s.K(1)), ("waited", Seconds(at) > 1), ("commit", await Outcome(t.CommitAsync)), ("after", await s.K(1)));
        });
        On("concurrent.write_conflict", async s =>
        {
            await s.Numbers(1);
            await using var x = s.D.AsyncSession();
            await using var t = await x.BeginTransactionAsync();
            await s.Do(t, "set_n", ("i", 1), ("k", 1));
            var second = Outcome(() => s.Run("set_n", ("i", 1), ("k", 2)));
            await Task.WhenAny(second, Task.Delay(1000));
            return P(("second_waits", !second.IsCompleted), ("first_commit", await Outcome(t.CommitAsync)), ("second", await second), ("k", await s.K(1)));
        });
        On("concurrent.deadlock", async s =>
        {
            await s.Numbers(2);
            object[] both;
            await using (var x = s.D.AsyncSession())
            await using (var y = s.D.AsyncSession())
            {
                var t = await x.BeginTransactionAsync();
                var u = await y.BeginTransactionAsync();
                await s.Do(t, "set_n", ("i", 1), ("k", 1));
                await s.Do(u, "set_n", ("i", 2), ("k", 2));
                Task<object> Cross(IAsyncTransaction own, int i, int k, int wait) => Outcome(async () =>
                {
                    await Task.Delay(wait);
                    await s.Do(own, "set_n", ("i", i), ("k", k));
                    await own.CommitAsync();
                });
                both = await Task.WhenAll(Cross(t, 2, 1, 0), Cross(u, 1, 2, 500));
            }
            var errors = both.Where(Failed).ToList();
            return P(("failed", errors.Count), ("error", errors.FirstOrDefault()), ("same_winner", Same(await s.K(1), await s.K(2))));
        });
        On("concurrent.write_skew", async s =>
        {
            await s.Numbers(2);
            await using var x = s.D.AsyncSession();
            await using var y = s.D.AsyncSession();
            var t = await x.BeginTransactionAsync();
            var u = await y.BeginTransactionAsync();
            return P(("first_read", await s.K(1, t)), ("second_read", await s.K(2, u)),
                ("first_write", await Outcome(() => s.Do(t, "set_n", ("i", 2), ("k", 1)))),
                ("second_write", await Outcome(() => s.Do(u, "set_n", ("i", 1), ("k", 1)))),
                ("first_commit", await Outcome(t.CommitAsync)), ("second_commit", await Outcome(u.CommitAsync)));
        });
    }

    static void Managed()
    {
        On("retry.managed", async s =>
        {
            await s.Numbers(2);
            int attempts = 0, arrived = 0;
            var gate = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
            Task<object> Crossing(int a, int b, int wait) => Outcome(async () =>
            {
                var first = true;
                await using var x = s.D.AsyncSession();
                await x.ExecuteWriteAsync(async t =>
                {
                    Interlocked.Increment(ref attempts);
                    await s.Do(t, "set_n", ("i", a), ("k", a));
                    if (first)
                    {
                        first = false;
                        if (Interlocked.Increment(ref arrived) == 2) gate.SetResult();
                        await gate.Task;
                        await Task.Delay(wait);
                    }
                    await s.Do(t, "set_n", ("i", b), ("k", a));
                });
            });
            var outcomes = await Task.WhenAll(Crossing(1, 2, 0), Crossing(2, 1, 500));
            return P(("outcomes", outcomes), ("attempts", attempts), ("same_winner", Same(await s.K(1), await s.K(2))));
        });
        On("retry.client_error", async s =>
        {
            var n = 0;
            await using var x = s.D.AsyncSession();
            var o = await Outcome(() => x.ExecuteWriteAsync(t =>
            {
                n++;
                return s.Do(t, "syntax_error");
            }));
            return P(("attempts", n), ("failed", Failed(o)));
        });
        On("retry.unmanaged_error", async s =>
        {
            var n = 0;
            await using (var x = s.D.AsyncSession())
            {
                await Outcome(() => x.ExecuteWriteAsync(async t =>
                {
                    n++;
                    await s.Do(t, "insert_n", ("i", 1));
                    throw new InvalidOperationException();
                }));
            }
            return P(("attempts", n), ("stored", await s.Count()));
        });

        // The other phases.
        On("noauth.none", s => Login(s, AuthTokens.None));
        On("noauth.basic", s => Login(s, AuthTokens.Basic("anyone", "anything")));
        On("generated.values", async s =>
        {
            List<object> values = [], changed = [];
            await using var x = s.D.AsyncSession();
            foreach (var v in s.Inputs.GetProperty("generated_values").EnumerateArray())
            {
                var got = await Attempt(async () => s.Norm.Value(await Number(x, s.Q("echo"), ("v", Norm.ToDriver(v)))));
                if (!Same(got, new Norm().Value(Norm.ToDriver(v)))) changed.Add(values.Count);
                values.Add(got);
            }
            return P(("values", values), ("changed", changed));
        });
        On("generated.graph", async s =>
        {
            await using var x = s.D.AsyncSession();
            foreach (var key in new[] { "nodes", "edges" })
            {
                var rows = s.Inputs.GetProperty("generated_graph").GetProperty(key).EnumerateArray()
                    .Select(r => r.EnumerateObject().ToDictionary(p => p.Name, p => Norm.ToDriver(p.Value))).ToList();
                await s.Do(x, "generated_" + key, ("rows", rows));
            }
            return P(("nodes", await s.Rows(x, "generated_read_nodes")), ("edges", await s.Rows(x, "generated_read_edges")),
                ("degree", await s.Rows(x, "generated_read_degree")));
        });
    }
}
