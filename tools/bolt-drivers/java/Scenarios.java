import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Base64;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.CyclicBarrier;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;
import org.neo4j.driver.AccessMode;
import org.neo4j.driver.AuthToken;
import org.neo4j.driver.AuthTokens;
import org.neo4j.driver.Bookmark;
import org.neo4j.driver.Driver;
import org.neo4j.driver.NotificationSeverity;
import org.neo4j.driver.Session;
import org.neo4j.driver.SessionConfig;
import org.neo4j.driver.TransactionConfig;
import org.neo4j.driver.summary.ServerInfo;

/** The scenarios, in the order of ../python/suite.py, which says more about each. */
final class Scenarios {
    static final Map<String, Suite.Scenario> ALL = new LinkedHashMap<>();

    private static void on(String name, Suite.Scenario f) {
        ALL.put(name, f);
    }

    private static Map<String, Object> m(Object... keysAndValues) {
        return Norm.map(keysAndValues);
    }

    private static boolean failed(Object outcome) {
        return !"ok".equals(outcome);
    }

    static Suite.Scenario parameter(Object typed) {
        return s -> Suite.attempt(() -> Suite.first(s.run("echo", "v", Norm.toDriver(typed))));
    }

    // Connection and authentication

    private static Map<String, Object> info(Suite s, Driver d) {
        ServerInfo i;
        try (var x = d.session()) {
            i = x.run(s.q("one")).consume().server();
        }
        return m("agent", i.agent(), "protocol", Norm.version(i.protocolVersion()),
                "address_is_the_one_given", i.address().equals(s.a.get("address")));
    }

    private static Object login(Suite s, AuthToken auth, String scheme) {
        try (var d = s.driver(scheme, auth, Suite.config())) {
            return Suite.outcome(d::verifyConnectivity);
        }
    }

    private static final AuthToken WRONG = AuthTokens.basic("nobody", "wrong-password");

    /** One statement with `auth` for its session, on a pool that has a connection, then one with the driver's own. */
    private static Object sessionAuth(Suite s, AuthToken auth) {
        try (var d = s.driver("bolt", s.auth, Suite.config())) {
            d.verifyConnectivity();
            var out = new ArrayList<Object>();
            for (var x : new AuthToken[] {auth, null}) {
                try (var session = d.session(Session.class, SessionConfig.defaultConfig(), x)) {
                    out.add(Suite.attempt(() -> Suite.raw(session.run(s.q("one")))));
                }
            }
            return out;
        }
    }

    /** The rows of a statement, and the database that its summary names. */
    private static Object rowsAndDatabase(Suite s, Session x) {
        var r = x.run(s.q("one"));
        return m("rows", Suite.raw(r), "database", r.consume().database().name());
    }

    private static Object inDatabase(Suite s, String name) {
        return Suite.attempt(() -> {
            try (var x = s.session(SessionConfig.builder().withDatabase(name))) {
                return rowsAndDatabase(s, x);
            }
        });
    }

    static {
        on("connect.bolt", s -> info(s, s.d));
        on("connect.neo4j", s -> {
            try (var d = s.driver("neo4j", s.auth, Suite.config())) {
                var out = info(s, d);
                try (var x = d.session()) {
                    out.put("write", x.executeWrite(t -> t.run(s.q("insert_n_return"), m("i", 1)).single().get(0).asObject()));
                }
                try (var x = d.session(SessionConfig.builder().withDefaultAccessMode(AccessMode.READ).build())) {
                    var r = x.run(s.q("count_n"));
                    out.put("read", r.single().get(0).asObject());
                    out.put("database", r.consume().database().name());
                }
                return out;
            }
        });
        on("connect.neo4j_database", s -> {
            try (var d = s.driver("neo4j", s.auth, Suite.config());
                    var x = d.session(SessionConfig.forDatabase(s.a.get("database")))) {
                return rowsAndDatabase(s, x);
            }
        });
        on("connect.neo4j_unknown_database", s -> {
            try (var d = s.driver("neo4j", s.auth, Suite.config());
                    var x = d.session(SessionConfig.forDatabase("nosuchdb"))) {
                return Suite.attempt(() -> Suite.raw(x.run(s.q("one"))));
            }
        });
        on("connect.execute_query", s -> {
            var r = s.d.executableQuery(s.q("insert_n_return")).withParameters(m("i", 7)).execute();
            return m("keys", r.keys(), "rows", r.records().stream().map(x -> s.n(x.values())).toList(),
                    "summary", Norm.summary(r.summary()));
        });

        on("auth.basic", s -> login(s, s.auth, "bolt"));
        on("auth.wrong_password", s -> m("bolt", login(s, AuthTokens.basic(s.a.get("user"), "wrong-password"), "bolt")));
        on("auth.unknown_user", s -> m("bolt", login(s, WRONG, "bolt"), "neo4j", login(s, WRONG, "neo4j")));
        on("auth.none_refused", s -> login(s, AuthTokens.none(), "bolt"));
        on("auth.unknown_scheme", s -> login(s, AuthTokens.custom("u", "c", "", "nosuchscheme"), "bolt"));
        on("auth.verify", s -> m("right", Suite.attempt(() -> s.d.verifyAuthentication(s.auth)),
                "wrong", Suite.attempt(() -> s.d.verifyAuthentication(WRONG))));
        on("auth.session", s -> sessionAuth(s, AuthTokens.basic(s.a.get("user"), s.a.get("password"), "native")));
        on("auth.session_wrong", s -> sessionAuth(s, WRONG));
    }

    // Values

    static {
        on("value.scalar_literals", s -> s.run("scalar_literals"));
        on("value.temporal_literals", s -> Suite.attempt(() -> s.run("temporal_literals")));
        on("value.vector_literal", s -> Suite.attempt(() -> s.run("vector_literal")));
        on("value.uuid_literal", s -> Suite.attempt(() -> s.run("uuid_literal")));
        on("value.elements", s -> s.run("insert_element_values"));
        on("value.path", s -> {
            s.run("insert_element_values");
            return m("path", s.run("path"), "path_reversed", s.run("path_reversed"), "path_zero", s.run("path_zero"));
        });
        on("value.path_undirected", s -> {
            s.run("insert_undirected");
            return m("path_undirected", s.run("path_undirected"),
                    "path_undirected_reversed", s.run("path_undirected_reversed"),
                    "path_undirected_loop", s.run("path_undirected_loop"));
        });
        on("value.elements_nested", s -> {
            s.run("insert_element_values");
            return s.run("elements_nested");
        });
        on("value.node_as_parameter", s -> {
            try (var x = s.session()) {
                var node = x.run(s.q("insert_element_values")).single().get(0);
                return Suite.attempt(() -> s.run(x, "echo", "v", node));
            }
        });
    }

    // Transactions

    static {
        on("tx.autocommit", s -> {
            s.run("insert_n", "i", 1);
            return s.run("read_n");
        });
        on("tx.autocommit_unconsumed", s -> {
            try (var x = s.session()) {
                x.run(s.q("insert_n"), m("i", 1));
            }
            try (var x = s.session()) {
                x.run(s.q("insert_n_return"), m("i", 2));
            }
            return s.run("read_n");
        });
        on("tx.commit", s -> {
            Map<String, Object> out;
            try (var x = s.session(); var t = x.beginTransaction()) {
                t.run(s.q("insert_n"), m("i", 1)).consume();
                out = m("inside", s.run(t, "read_n"), "outside", s.run("read_n"));
                t.commit();
            }
            out.put("after", s.run("read_n"));
            return out;
        });
        on("tx.rollback", s -> {
            try (var x = s.session(); var t = x.beginTransaction()) {
                t.run(s.q("insert_n"), m("i", 1)).consume();
                t.rollback();
            }
            return s.count();
        });
        on("tx.close", s -> {
            try (var x = s.session()) {
                var t = x.beginTransaction();
                t.run(s.q("insert_n"), m("i", 1)).consume();
                t.close();
                return m("count", s.count(), "session_goes_on", s.run(x, "one"));
            }
        });
        on("tx.session_close", s -> {
            try (var x = s.session()) {
                x.beginTransaction().run(s.q("insert_n"), m("i", 1));
            }
            return s.count();
        });
        on("tx.run_after_commit", s -> {
            try (var x = s.session()) {
                var t = x.beginTransaction();
                t.commit();
                return m("run", Suite.outcome(() -> t.run(s.q("one"))), "commit", Suite.outcome(t::commit));
            }
        });
        on("tx.second_begin", s -> {
            try (var x = s.session(); var t = x.beginTransaction()) {
                return Suite.outcome(x::beginTransaction);
            }
        });
        on("tx.repeatable_read", s -> {
            s.run("insert_n", "i", 1);
            s.run("set_n", "i", 1, "k", 1);
            try (var x = s.session(); var t = x.beginTransaction()) {
                var first = s.k(t, 1);
                s.run("set_n", "i", 1, "k", 2);
                return m("first", first, "second", s.k(t, 1), "commit", Suite.outcome(t::commit));
            }
        });
        on("tx.gql_statements", s -> {
            var out = m();
            for (var k : List.of("gql_start_transaction", "gql_commit", "gql_rollback", "gql_session_set", "gql_session_close")) {
                out.put(k, Suite.attempt(() -> s.run(k)));
            }
            try (var x = s.session()) {
                var t = x.beginTransaction();
                out.put("commit_inside_a_transaction", Suite.attempt(() -> s.run(t, "gql_commit")));
            }
            return out;
        });
    }

    // Streams

    private static Object readAll(Suite s, long fetchSize) {
        try (var x = s.session(SessionConfig.builder().withFetchSize(fetchSize))) {
            var got = x.run(s.q("range"), m("l", Suite.range(0, 5000))).list(r -> r.get(0).asObject());
            return m("rows", got.size(), "in_order", got.equals(Suite.range(0, 5000)));
        }
    }

    static {
        on("stream.small_fetch", s -> readAll(s, 7));
        on("stream.fetch_all", s -> readAll(s, -1));
        on("stream.partial_consume", s -> {
            try (var x = s.session(SessionConfig.builder().withFetchSize(2))) {
                var r = x.run(s.q("range"), m("l", Suite.range(0, 5000)));
                var got = new ArrayList<Object>();
                for (int i = 0; i < 3; i++) {
                    got.add(r.next().get(0).asObject());
                }
                return m("read", got, "summary", Norm.summary(r.consume()), "next", s.run(x, "one"));
            }
        });
        on("stream.partial_next_run", s -> {
            try (var x = s.session(SessionConfig.builder().withFetchSize(2))) {
                var r = x.run(s.q("range"), m("l", Suite.range(0, 5000)));
                var got = new ArrayList<Object>();
                for (int i = 0; i < 3; i++) {
                    got.add(r.next().get(0).asObject());
                }
                return m("read", got, "next", s.run(x, "one"));
            }
        });
        on("stream.several_open", s -> {
            try (var x = s.session(SessionConfig.builder().withFetchSize(2)); var t = x.beginTransaction()) {
                var open = List.of(0, 10, 20).stream().map(b -> t.run(s.q("range"), m("l", Suite.range(b, 7)))).toList();
                var turns = new ArrayList<Object>();
                for (int i = 0; i < 7; i++) {
                    turns.add(open.stream().map(r -> r.next().get(0).asObject()).toList());
                }
                return m("turns", turns, "commit", Suite.outcome(t::commit));
            }
        });
        on("stream.empty", s -> {
            try (var x = s.session()) {
                var r = x.run(s.q("empty"));
                return m("keys", r.keys(), "rows", Suite.raw(r), "summary", Norm.summary(r.consume()));
            }
        });
        on("stream.columns", s -> {
            try (var x = s.session()) {
                var r = x.run(s.q("columns"));
                return m("keys", r.keys(), "rows", Suite.raw(r));
            }
        });
        on("stream.duplicate_columns", s -> Suite.attempt(() -> s.run("duplicate_columns")));
        on("stream.large_value", s -> {
            var text = "é0123456789abcde".repeat(65536);
            try (var x = s.session()) {
                var got = x.run(s.q("echo"), m("v", text)).single().get(0).asString();
                return m("bytes", got.getBytes(StandardCharsets.UTF_8).length, "equal", got.equals(text));
            }
        });
        on("stream.many_columns", s -> {
            var p = m();
            var columns = new ArrayList<String>();
            for (int i = 0; i < 300; i++) {
                p.put("p" + i, i);
                columns.add("$p" + i + " AS c" + i);
            }
            try (var x = s.session()) {
                var row = x.run("RETURN " + String.join(", ", columns), p).single();
                var got = row.values().stream().map(v -> v.asObject()).toList();
                return m("keys", row.keys().size(), "equal", got.equals(Suite.range(0, 300)));
            }
        });
    }

    // Summaries

    private static Object summarise(Suite s, Driver d, String key, Object... parameters) {
        try (var x = d.session()) {
            return Norm.summary(x.run(s.q(key), m(parameters)).consume());
        }
    }

    private static Object summarise(Suite s, String key, Object... parameters) {
        return summarise(s, s.d, key, parameters);
    }

    static {
        on("summary.insert", s -> m("node", summarise(s, "insert_n", "i", 1), "graph", summarise(s, "insert_element_values")));
        on("summary.insert_return", s -> summarise(s, "insert_n_return", "i", 1));
        on("summary.set", s -> {
            s.numbers(2);
            return m("property", summarise(s, "set_n", "i", 1, "k", 5), "no_match", summarise(s, "set_n", "i", 9, "k", 5),
                    "same_value", summarise(s, "set_n", "i", 1, "k", 5), "label", summarise(s, "set_label"),
                    "remove", summarise(s, "remove_label_property"));
        });
        on("summary.delete", s -> {
            s.run("insert_element_values");
            return summarise(s, "detach_delete_n");
        });
        on("summary.read", s -> m("no_rows", summarise(s, "empty"), "rows", summarise(s, "one")));
        on("summary.schema", s -> {
            try {
                return summarise(s, "schema_change");
            } finally {
                if (!s.q("schema_undo").isEmpty()) {
                    s.run("schema_undo");
                }
            }
        });
        on("summary.notification", s -> summarise(s, "unknown_label"));
        on("summary.warning", s -> summarise(s, "sum_with_null"));
        on("summary.cartesian", s -> {
            s.numbers(2);
            return summarise(s, "cartesian");
        });
        on("summary.notifications_off", s -> {
            s.numbers(2);
            // For this driver no severity means none at all.
            try (var d = s.driver("bolt", s.auth, Suite.config().withMinimumNotificationSeverity(null))) {
                return Suite.attempt(() -> summarise(s, d, "unknown_label"));
            }
        });
        on("summary.notifications_severity", s -> {
            s.numbers(2);
            try (var d = s.driver("bolt", s.auth, Suite.config().withMinimumNotificationSeverity(NotificationSeverity.WARNING))) {
                return m("warning", Suite.attempt(() -> summarise(s, d, "unknown_label")),
                        "information", Suite.attempt(() -> summarise(s, d, "cartesian")));
            }
        });
    }

    // Errors

    private static void error(String name, String key, Object... parameters) {
        on("error." + name, s -> Suite.attempt(() -> s.run(key, parameters)));
    }

    static {
        error("syntax", "syntax_error");
        error("missing_parameter", "missing_parameter");
        error("type", "type_error");
        error("type_runtime", "type_error_runtime", "v", true);
        error("division", "division", "v", 0);
        error("unknown_function", "unknown_function");
        error("unknown_variable", "unknown_variable");
        error("unknown_procedure", "unknown_procedure");
        on("error.mid_stream", s -> {
            var l = new ArrayList<Object>(java.util.Collections.nCopies(10, 1L));
            l.addAll(List.of(0L, 1L));
            try (var x = s.session(SessionConfig.builder().withFetchSize(2))) {
                var got = new AtomicInteger();
                var end = m("at", "run");
                end.putAll(Suite.object(Suite.attempt(() -> {
                    var r = x.run(s.q("division_mid_stream"), m("l", l));
                    end.put("at", "stream");
                    while (r.hasNext()) {
                        r.next();
                        got.incrementAndGet();
                    }
                    return m();
                })));
                if (end.get("at").equals("stream")) {
                    end.put("rows_before", got.get());
                }
                return end;
            }
        });
        on("error.constraint", s -> {
            if (!s.q("constraint_create").isEmpty()) {
                s.run("constraint_create");
            }
            s.run("constraint_insert", "k", 1);
            var out = m("autocommit", Suite.attempt(() -> s.run("constraint_insert", "k", 1)));
            try (var x = s.session()) {
                var t = x.beginTransaction();
                out.put("statement", Suite.outcome(() -> t.run(s.q("constraint_insert"), m("k", 1)).consume()));
                out.put("commit", Suite.outcome(t::commit));
            }
            return out;
        });
        on("error.delete_connected", s -> {
            s.run("insert_element_values");
            return Suite.attempt(() -> s.run("delete_n"));
        });
        on("error.in_schema", s -> {
            var schemas = !s.q("create_schema").isEmpty();
            if (schemas) {
                s.run("create_schema");
            }
            try {
                return Suite.attempt(() -> s.run("unknown_variable_in_schema"));
            } finally {
                if (schemas) {
                    s.run("drop_schema");
                }
            }
        });
        on("error.empty_text", s -> {
            try (var x = s.session()) {
                return m("empty", Suite.attempt(() -> Suite.raw(x.run(""))), "space", Suite.attempt(() -> Suite.raw(x.run(" "))));
            }
        });
        on("error.connection_after", s -> {
            try (var d = s.driver("bolt", s.auth, Suite.config().withMaxConnectionPoolSize(1)); var x = d.session()) {
                var first = Suite.outcome(() -> x.run(s.q("syntax_error")).consume());
                return m("failed", failed(first), "same_session", Suite.raw(x.run(s.q("one"))),
                        "explicit", x.executeRead(t -> Suite.raw(t.run(s.q("one")))));
            }
        });
        on("error.in_transaction", s -> {
            Map<String, Object> out;
            try (var x = s.session()) {
                var t = x.beginTransaction();
                t.run(s.q("insert_n"), m("i", 1)).consume();
                out = m("failure", failed(Suite.outcome(() -> t.run(s.q("division"), m("v", 0)).consume())),
                        "next_run", Suite.outcome(() -> t.run(s.q("one")).consume()), "commit", Suite.outcome(t::commit));
                // This driver keeps a failed transaction open until it is closed.
                t.close();
                out.put("session_goes_on", s.run(x, "one"));
            }
            out.put("stored", s.count());
            return out;
        });
    }

    // Bookmarks

    private static List<String> marks(Session x) {
        return x.lastBookmarks().stream().map(Bookmark::value).toList();
    }

    private static Set<Bookmark> marksOfWrite(Suite s, int i, Set<Bookmark> bookmarks) {
        try (var x = s.session(SessionConfig.builder().withBookmarks(bookmarks))) {
            x.run(s.q("insert_n"), m("i", i)).consume();
            return x.lastBookmarks();
        }
    }

    private static Object countAfter(Suite s, Iterable<Bookmark> bookmarks) {
        try (var x = s.session(SessionConfig.builder().withBookmarks(bookmarks))) {
            return x.run(s.q("count_n")).single().get(0).asObject();
        }
    }

    private static Object withBookmark(Suite s, String text) {
        var out = m();
        for (var name : List.of("autocommit", "begin")) {
            long at = System.nanoTime();
            // This driver refuses an empty text before it has a session.
            out.put(name, Suite.outcome(() -> {
                try (var x = s.session(SessionConfig.builder().withBookmarks(Bookmark.from(text)))) {
                    (name.equals("begin") ? x.beginTransaction() : x).run(s.q("one")).consume();
                }
            }));
            out.put(name + "_waited", Suite.seconds(at) > 1);
        }
        return out;
    }

    /** As in ../python/suite.py. */
    private static String altered(String mark, boolean foreign) {
        if (mark.startsWith("FB:")) {
            var b = Base64.getDecoder().decode(mark.substring(3));
            if (foreign) {
                b[5] ^= (byte) 0xFF;
            } else {
                b = Arrays.copyOf(b, 25);
                System.arraycopy(new byte[] {(byte) 0xCA, 0x7F, -1, -1, 0, (byte) 0x90}, 0, b, 19, 6);
            }
            return "FB:" + Base64.getEncoder().encodeToString(b);
        }
        int at = mark.lastIndexOf(':');
        if (foreign) {
            return at < 0 ? null : (mark.startsWith("00000000") ? "11111111" : "00000000") + mark.substring(8);
        }
        return mark.substring(0, at + 1) + (Long.parseLong(mark.substring(at + 1)) + 1_000_000_000L);
    }

    private static Object alteredBookmark(Suite s, boolean foreign) {
        var marks = marksOfWrite(s, 1, Set.of());
        if (marks.isEmpty()) {
            return "the server gives no bookmark";
        }
        var text = altered(marks.iterator().next().value(), foreign);
        return text == null ? "the server's bookmarks do not name a database" : withBookmark(s, text);
    }

    static {
        on("bookmark.commit", s -> {
            try (var x = s.session()) {
                var start = marks(x);
                try (var t = x.beginTransaction()) {
                    t.run(s.q("insert_n"), m("i", 1));
                    t.commit();
                }
                var a = marks(x);
                x.run(s.q("insert_n"), m("i", 2)).consume();
                var b = marks(x);
                x.run(s.q("one")).consume();
                var c = marks(x);
                try (var t = x.beginTransaction()) {
                    t.run(s.q("insert_n"), m("i", 3));
                    t.rollback();
                }
                var d = marks(x);
                Suite.outcome(() -> x.run(s.q("syntax_error")).consume());
                var e = marks(x);
                return m("new_session", start.size(), "commit", a.size(), "autocommit", b.size(), "autocommit_new", !a.equals(b),
                        "read", c.size(), "read_new", !b.equals(c), "rollback_new", !c.equals(d), "failure_new", !d.equals(e));
            }
        });
        on("bookmark.chain", s -> {
            Set<Bookmark> b = Set.of();
            var seen = new ArrayList<Object>();
            for (int i = 1; i < 6; i++) {
                b = marksOfWrite(s, i, b);
                seen.add(countAfter(s, b));
            }
            return seen;
        });
        on("bookmark.several", s -> {
            var b = new ArrayList<>(marksOfWrite(s, 1, Set.of()));
            b.addAll(marksOfWrite(s, 2, Set.of()));
            return m("given", b.size(), "count", countAfter(s, b));
        });
        on("bookmark.malformed", s -> m("word", withBookmark(s, "garbage"),
                "uuid_and_number", withBookmark(s, "0190b5c0-0000-7000-8000-000000000000:12"), "empty", withBookmark(s, "")));
        on("bookmark.foreign", s -> alteredBookmark(s, true));
        on("bookmark.future", s -> alteredBookmark(s, false));
    }

    // Access mode, database, impersonation, metadata and timeout

    private static Object impersonate(Suite s, String user) {
        try (var x = s.session(SessionConfig.builder().withImpersonatedUser(user))) {
            return Suite.attempt(() -> Suite.raw(x.run(s.q("one"))));
        }
    }

    private static Object seenMetadata(Suite s, Map<String, Object> metadata) {
        var text = s.q("transactions_metadata");
        var c = TransactionConfig.builder().withMetadata(metadata).build();
        try (var x = s.session()) {
            var out = m("autocommit", Suite.attempt(() -> x.run(text, c).list(r -> s.n(r.get(0)))));
            try (var t = x.beginTransaction(c)) {
                out.put("begin", Suite.attempt(() -> t.run(text).list(r -> s.n(r.get(0)))));
            }
            return out;
        }
    }

    private static TransactionConfig timeout(long millis) {
        return TransactionConfig.builder().withTimeout(Suite.millis(millis)).build();
    }

    static {
        on("mode.read", s -> {
            Map<String, Object> out;
            try (var x = s.session(SessionConfig.builder().withDefaultAccessMode(AccessMode.READ))) {
                out = m("write", Suite.outcome(() -> x.run(s.q("insert_n"), m("i", 1)).consume()), "read", s.run(x, "one"));
            }
            out.put("stored", s.count());
            return out;
        });
        on("mode.read_transaction", s -> {
            Map<String, Object> out;
            try (var x = s.session()) {
                out = m("write", Suite.outcome(() -> x.executeRead(t -> t.run(s.q("insert_n"), m("i", 1)).consume())));
            }
            out.put("stored", s.count());
            return out;
        });
        on("db.named", s -> inDatabase(s, s.a.get("database")));
        on("db.name_case", s -> inDatabase(s, s.a.get("database").toUpperCase(java.util.Locale.ROOT)));
        on("db.illegal_name", s -> inDatabase(s, "no such/db!"));
        on("db.unknown", s -> {
            try (var x = s.session(SessionConfig.builder().withDatabase("nosuchdb"))) {
                return m("autocommit", inDatabase(s, "nosuchdb"), "begin", Suite.outcome(x::beginTransaction));
            }
        });
        on("impersonation.self", s -> impersonate(s, s.a.get("user")));
        on("impersonation.other", s -> impersonate(s, "nobody"));
        on("metadata.visible", s -> seenMetadata(s, m("app", "x")));
        on("metadata.types", s -> seenMetadata(s, m("n", 1, "l", List.of(1, "a"), "m", m("k", null))));
        on("timeout.autocommit", s -> {
            s.numbers(200);
            try (var x = s.session()) {
                long at = System.nanoTime();
                var out = Suite.attempt(() -> Suite.raw(x.run(s.q("long"), timeout(500))));
                return m("result", out, "within_10_s", Suite.seconds(at) < 10, "session_goes_on", s.run(x, "one"));
            }
        });
        on("timeout.transaction", s -> {
            s.numbers(200);
            try (var x = s.session()) {
                var t = x.beginTransaction(timeout(500));
                var out = m("run", Suite.attempt(() -> Suite.raw(t.run(s.q("long")))), "commit", Suite.outcome(t::commit));
                t.close();
                out.put("session_goes_on", s.run(x, "one"));
                return out;
            }
        });
        on("timeout.idle", s -> {
            Map<String, Object> out;
            try (var x = s.session()) {
                var t = x.beginTransaction(timeout(500));
                t.run(s.q("insert_n"), m("i", 1)).consume();
                Thread.sleep(3000);
                out = m("run", Suite.attempt(() -> Suite.raw(t.run(s.q("one")))), "commit", Suite.outcome(t::commit));
                t.close();
                out.put("session_goes_on", s.run(x, "one"));
            }
            out.put("stored", s.count());
            return out;
        });
        on("timeout.not_reached", s -> {
            try (var x = s.session()) {
                return Suite.raw(x.run(s.q("one"), timeout(30_000)));
            }
        });
        on("timeout.zero", s -> {
            try (var x = s.session()) {
                return Suite.attempt(() -> Suite.raw(x.run(s.q("one"), timeout(0))));
            }
        });
    }

    // Cancellation and concurrency

    static {
        on("cancel.running", s -> {
            s.numbers(200);
            var d = s.driver("bolt", s.auth, Suite.config());
            var client = new Object[1];
            var worker = Thread.ofPlatform().daemon().start(() -> client[0] = Suite.outcome(() -> {
                var t = d.session().beginTransaction();
                t.run(s.q("set_n"), m("i", 1, "k", 99)).consume();
                t.run(s.q("long")).consume();
            }));
            Thread.sleep(1500);
            // An interrupt of the thread does not stop a statement whose rows it waits for: the driver then says goodbye
            // and waits for the answer. To close the driver is the way that its public interface has.
            Thread.ofPlatform().daemon().start(d::close);
            worker.join(20_000);
            long at = System.nanoTime();
            return m("client", client[0] != null && failed(client[0]) ? "cancelled" : "finished", "k_after", s.k(1), "lock", Suite.outcome(() -> s.run("set_n", "i", 1, "k", 1)),
                    "free_within_10_s", Suite.seconds(at) < 10);
        });
        on("cancel.stream", s -> {
            try (var d = s.driver("bolt", s.auth, Suite.config().withMaxConnectionPoolSize(1))) {
                try (var x = d.session(SessionConfig.builder().withFetchSize(2).build())) {
                    x.beginTransaction().run(s.q("range"), m("l", Suite.range(0, 5000))).next();
                }
                try (var x = d.session()) {
                    return Suite.raw(x.run(s.q("one")));
                }
            }
        });
        on("concurrent.sessions", s -> {
            var work = new ArrayList<Suite.Action>();
            for (int b = 0; b < 8; b++) {
                int base = b * 10;
                work.add(() -> {
                    try (var x = s.session()) {
                        for (int i = 0; i < 10; i++) {
                            x.run(s.q("insert_n"), m("i", base + i)).consume();
                        }
                    }
                });
            }
            return m("outcomes", Suite.together(work), "count", s.count());
        });
        on("concurrent.readers_during_write", s -> {
            s.numbers(1);
            s.run("set_n", "i", 1, "k", 1);
            Map<String, Object> out;
            try (var x = s.session(); var t = x.beginTransaction()) {
                t.run(s.q("set_n"), m("i", 1, "k", 2)).consume();
                long at = System.nanoTime();
                out = m("read", s.k(1), "waited", Suite.seconds(at) > 1, "commit", Suite.outcome(t::commit));
            }
            out.put("after", s.k(1));
            return out;
        });
        on("concurrent.write_conflict", s -> {
            s.numbers(1);
            Map<String, Object> out;
            try (var x = s.session(); var t = x.beginTransaction()) {
                t.run(s.q("set_n"), m("i", 1, "k", 1)).consume();
                var second = new Object[1];
                var other = Thread.ofPlatform().start(() -> second[0] = Suite.outcome(() -> s.run("set_n", "i", 1, "k", 2)));
                out = m("second_waits", !other.join(Suite.millis(1000)), "first_commit", Suite.outcome(t::commit));
                other.join();
                out.put("second", second[0]);
            }
            out.put("k", s.k(1));
            return out;
        });
        on("concurrent.deadlock", s -> {
            s.numbers(2);
            List<Object> out;
            try (var x = s.session(); var y = s.session()) {
                var t = x.beginTransaction();
                var u = y.beginTransaction();
                t.run(s.q("set_n"), m("i", 1, "k", 1)).consume();
                u.run(s.q("set_n"), m("i", 2, "k", 2)).consume();
                out = Suite.together(List.of(() -> {
                    t.run(s.q("set_n"), m("i", 2, "k", 1)).consume();
                    t.commit();
                }, () -> {
                    Thread.sleep(500);
                    u.run(s.q("set_n"), m("i", 1, "k", 2)).consume();
                    u.commit();
                }));
            }
            var errors = out.stream().filter(Scenarios::failed).toList();
            return m("failed", errors.size(), "error", errors.isEmpty() ? null : errors.getFirst(), "same_winner", s.k(1).equals(s.k(2)));
        });
        on("concurrent.write_skew", s -> {
            s.numbers(2);
            try (var x = s.session(); var y = s.session()) {
                var t = x.beginTransaction();
                var u = y.beginTransaction();
                return m("first_read", s.k(t, 1), "second_read", s.k(u, 2),
                        "first_write", Suite.outcome(() -> t.run(s.q("set_n"), m("i", 2, "k", 1)).consume()),
                        "second_write", Suite.outcome(() -> u.run(s.q("set_n"), m("i", 1, "k", 1)).consume()),
                        "first_commit", Suite.outcome(t::commit), "second_commit", Suite.outcome(u::commit));
            }
        });
    }

    // Managed transactions, and the other phases

    /** One side of the deadlock: writes a, then b, and waits before b at the first attempt. */
    private static Suite.Action crossing(Suite s, AtomicInteger attempts, CyclicBarrier gate, int a, int b, long wait) {
        var first = new AtomicBoolean(true);
        return () -> {
            try (var x = s.session()) {
                x.executeWrite(t -> {
                    attempts.incrementAndGet();
                    t.run(s.q("set_n"), m("i", a, "k", a)).consume();
                    if (first.getAndSet(false)) {
                        try {
                            gate.await(20, TimeUnit.SECONDS);
                            Thread.sleep(wait);
                        } catch (Exception e) {
                            throw new IllegalStateException(e);
                        }
                    }
                    return t.run(s.q("set_n"), m("i", b, "k", a)).consume();
                });
            }
        };
    }

    static {
        on("retry.managed", s -> {
            s.numbers(2);
            var attempts = new AtomicInteger();
            var gate = new CyclicBarrier(2);
            var out = Suite.together(List.of(crossing(s, attempts, gate, 1, 2, 0), crossing(s, attempts, gate, 2, 1, 500)));
            return m("outcomes", out, "attempts", attempts.get(), "same_winner", s.k(1).equals(s.k(2)));
        });
        on("retry.client_error", s -> {
            var n = new AtomicInteger();
            try (var x = s.session()) {
                var out = Suite.outcome(() -> x.executeWrite(t -> {
                    n.incrementAndGet();
                    return t.run(s.q("syntax_error")).consume();
                }));
                return m("attempts", n.get(), "failed", failed(out));
            }
        });
        on("retry.unmanaged_error", s -> {
            var n = new AtomicInteger();
            try (var x = s.session()) {
                Suite.outcome(() -> x.executeWrite(t -> {
                    n.incrementAndGet();
                    t.run(s.q("insert_n"), m("i", 1)).consume();
                    throw new IllegalStateException();
                }));
            }
            return m("attempts", n.get(), "stored", s.count());
        });

        on("noauth.none", s -> login(s, AuthTokens.none(), "bolt"));
        on("noauth.basic", s -> login(s, AuthTokens.basic("anyone", "anything"), "bolt"));
        on("generated.values", s -> {
            var out = new ArrayList<Object>();
            var changed = new ArrayList<Object>();
            try (var x = s.session()) {
                for (var v : (List<?>) s.inputs.get("generated_values")) {
                    var got = Suite.attempt(() -> s.n(x.run(s.q("echo"), m("v", Norm.toDriver(v))).single().get(0)));
                    if (!Json.write(got).equals(Json.write(new Norm().value(Norm.toDriver(v))))) {
                        changed.add(out.size());
                    }
                    out.add(got);
                }
            }
            return m("values", out, "changed", changed);
        });
        on("generated.graph", s -> {
            var g = Suite.object(s.inputs.get("generated_graph"));
            try (var x = s.session()) {
                for (var key : List.of("nodes", "edges")) {
                    var rows = new ArrayList<Object>();
                    for (var r : (List<?>) g.get(key)) {
                        var row = m();
                        Suite.object(r).forEach((k, v) -> row.put(k, Norm.toDriver(v)));
                        rows.add(row);
                    }
                    x.run(s.q("generated_" + key), m("rows", rows)).consume();
                }
                return m("nodes", s.run(x, "generated_read_nodes"), "edges", s.run(x, "generated_read_edges"),
                        "degree", s.run(x, "generated_read_degree"));
            }
        });
    }
}
