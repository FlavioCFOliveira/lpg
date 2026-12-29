import java.net.URI;
import java.nio.file.Files;
import java.nio.file.Path;
import java.time.Duration;
import java.util.ArrayList;
import java.util.Collection;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.TreeMap;
import java.util.concurrent.Callable;
import java.util.concurrent.TimeUnit;
import java.util.logging.Level;
import java.util.logging.LogManager;
import org.neo4j.driver.AuthToken;
import org.neo4j.driver.AuthTokens;
import org.neo4j.driver.Config;
import org.neo4j.driver.Driver;
import org.neo4j.driver.GraphDatabase;
import org.neo4j.driver.Result;
import org.neo4j.driver.Session;
import org.neo4j.driver.SessionConfig;
import org.neo4j.driver.SimpleQueryRunner;
import org.neo4j.driver.exceptions.Neo4jException;
import org.neo4j.driver.exceptions.RetryableException;

/**
 * The scenarios of ../scenarios.json with the official Java driver. The JDK compiles the files of this directory when
 * it starts:
 *
 * <pre>java -cp jars/* Suite.java --home dir --address host:port --user u --password p --dialect cypher|gql|memgraph
 *     --database name --inputs inputs.json --phase auth|noauth|generated --out file [--only prefix]</pre>
 */
final class Suite {
    /** A scenario, or a part of one. */
    interface Scenario {
        Object run(Suite s) throws Exception;
    }

    /** What only has an outcome. */
    interface Action {
        void run() throws Exception;
    }

    static final class NotInDialect extends RuntimeException {
        NotInDialect(String why) {
            super(why);
        }
    }

    final Map<String, String> a;
    final Map<String, Object> inputs;
    final AuthToken auth;
    final Driver d;
    private final Map<String, Object> queries;
    private Norm n = new Norm();

    private Suite(Map<String, String> a) throws Exception {
        this.a = a;
        queries = object(object(file(Path.of(a.get("home"), "queries.json"))).get("queries"));
        inputs = object(file(Path.of(a.get("inputs"))));
        auth = a.get("phase").equals("noauth") ? AuthTokens.none() : AuthTokens.basic(a.get("user"), a.get("password"));
        d = driver("bolt", auth, config());
    }

    private static Object file(Path p) throws Exception {
        return Json.read(Files.readString(p));
    }

    @SuppressWarnings("unchecked")
    static Map<String, Object> object(Object v) {
        return (Map<String, Object>) v;
    }

    static Config.ConfigBuilder config() {
        return Config.builder().withMaxTransactionRetryTime(20, TimeUnit.SECONDS);
    }

    Driver driver(String scheme, AuthToken auth, Config.ConfigBuilder c) {
        return GraphDatabase.driver(URI.create(scheme + "://" + a.get("address")), auth, c.build());
    }

    /** The text of a statement in the server's dialect. */
    String q(String key) {
        var e = object(queries.get(key));
        var text = e.getOrDefault(a.get("dialect"), e.get("text"));
        if (text == null) {
            throw new NotInDialect((String) e.get("why"));
        }
        return (String) text;
    }

    Object n(Object v) {
        return n.value(v);
    }

    static Map<String, Object> p(Object... keysAndValues) {
        return Norm.map(keysAndValues);
    }

    static List<Object> range(int from, int n) {
        var out = new ArrayList<Object>();
        for (int i = from; i < from + n; i++) {
            out.add((long) i);
        }
        return out;
    }

    /** The rows of a result as the driver gives them. */
    static List<Object> raw(Result r) {
        return new ArrayList<>(r.list(x -> x.values().stream().map(v -> v.asObject()).toList()));
    }

    List<Object> run(SimpleQueryRunner x, String key, Object... parameters) {
        return new ArrayList<>(x.run(q(key), p(parameters)).list(r -> n(r.values())));
    }

    /** Runs one statement to its end, in a session of its own: its rows. */
    List<Object> run(String key, Object... parameters) {
        try (var x = d.session()) {
            return run(x, key, parameters);
        }
    }

    static Object first(List<Object> rows) {
        return ((List<?>) rows.getFirst()).getFirst();
    }

    /** Empties the graph. A transaction that an earlier scenario left running may hold its locks: it gets 30 s to end. */
    private void wipe() throws InterruptedException {
        long at = System.nanoTime();
        while (true) {
            try {
                run("wipe");
                return;
            } catch (Neo4jException e) {
                if (!(e instanceof RetryableException) || seconds(at) > 30) {
                    throw e;
                }
                Thread.sleep(200);
            }
        }
    }

    static double seconds(long since) {
        return (System.nanoTime() - since) / 1e9;
    }

    Object k(SimpleQueryRunner x, int i) {
        return first(run(x, "get_k", "i", i));
    }

    Object k(int i) {
        return first(run("get_k", "i", i));
    }

    long count() {
        return Long.parseLong((String) object(first(run("count_n"))).get("int"));
    }

    void numbers(int n) {
        run("insert_many", "l", range(1, n));
    }

    /** The result, or the normal form of its error. */
    static Object attempt(Callable<?> f) {
        try {
            return f.call();
        } catch (NotInDialect e) {
            throw e;
        } catch (Exception e) {
            return Norm.error(e);
        }
    }

    static Object outcome(Action f) {
        return attempt(() -> {
            f.run();
            return "ok";
        });
    }

    Session session() {
        return d.session();
    }

    Session session(SessionConfig.Builder c) {
        return d.session(c.build());
    }

    /** Runs each action in a thread: their outcomes. */
    static List<Object> together(Collection<Action> actions) throws InterruptedException {
        var out = new Object[actions.size()];
        var threads = new ArrayList<Thread>();
        for (var f : actions) {
            int i = threads.size();
            threads.add(Thread.ofPlatform().start(() -> out[i] = outcome(f)));
        }
        for (var t : threads) {
            t.join();
        }
        return List.of(out);
    }

    public static void main(String[] args) throws Exception {
        // The driver logs each retry and each lost connection; the results hold them.
        LogManager.getLogManager().getLogger("").setLevel(Level.OFF);
        var a = new HashMap<String, String>();
        for (int i = 0; i < args.length; i += 2) {
            a.put(args[i].substring(2), args[i + 1]);
        }
        var phase = a.get("phase");
        var only = a.getOrDefault("only", "");
        var catalogue = object(file(Path.of(a.get("home"), "scenarios.json")));
        var entries = object(catalogue.get("scenarios"));
        var impossible = object(catalogue.get("not_possible"));
        var scenarios = new LinkedHashMap<>(Scenarios.ALL);
        if (!scenarios.keySet().equals(entries.keySet())) {
            var here = new ArrayList<>(scenarios.keySet());
            here.removeAll(entries.keySet());
            var there = new ArrayList<>(entries.keySet());
            there.removeAll(scenarios.keySet());
            System.err.println("java suite and scenarios.json differ: only here " + here + ", only there " + there);
            System.exit(1);
        }
        var s = new Suite(a);
        object(s.inputs.get("values")).forEach((name, v) -> scenarios.put("value.param." + name, Scenarios.parameter(v)));
        var results = new TreeMap<String, Object>();
        int broken = 0;
        for (var e : scenarios.entrySet()) {
            var name = e.getKey();
            var its = entries.get(name) instanceof Map<?, ?> m ? m.get("phase") : "auth";
            if (!its.equals(phase) || !name.startsWith(only)) {
                continue;
            }
            if (impossible.get(name) instanceof Map<?, ?> why && why.get("java") != null) {
                results.put(name, p("not_possible", why.get("java")));
                continue;
            }
            long at = System.nanoTime();
            try {
                s.n = new Norm();
                if (!phase.equals("noauth")) {
                    s.wipe();
                }
                results.put(name, e.getValue().run(s));
            } catch (NotInDialect x) {
                results.put(name, p("not_in_dialect", x.getMessage()));
            } catch (Exception x) {
                // A broken scenario is a result too.
                System.err.println("java: " + name + " is broken: " + x);
                if (!only.isEmpty()) {
                    x.printStackTrace();
                }
                broken++;
                results.put(name, p("broken", Norm.scrub(x.toString())));
            }
            if (seconds(at) > 5) {
                System.err.printf("java: %s took %.1f s%n", name, seconds(at));
            }
        }
        if (!phase.equals("noauth")) {
            s.wipe();
        }
        s.d.close();
        Files.writeString(Path.of(a.get("out")), Json.write(results) + "\n");
        System.out.printf("java %s: %d scenarios of phase %s, %d broken%n",
                Driver.class.getPackage().getImplementationVersion().split("-")[0], results.size(), phase, broken);
        // A driver that a scenario left open keeps threads.
        System.exit(0);
    }

    static Duration millis(long n) {
        return Duration.ofMillis(n);
    }
}
