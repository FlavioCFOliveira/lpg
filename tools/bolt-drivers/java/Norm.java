import java.math.BigDecimal;
import java.time.LocalDate;
import java.time.LocalDateTime;
import java.time.LocalTime;
import java.time.OffsetDateTime;
import java.time.OffsetTime;
import java.time.ZoneOffset;
import java.time.ZonedDateTime;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashMap;
import java.util.HexFormat;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.TreeMap;
import java.util.UUID;
import java.util.concurrent.TimeUnit;
import java.util.regex.Pattern;
import java.util.stream.StreamSupport;
import org.neo4j.driver.Value;
import org.neo4j.driver.Values;
import org.neo4j.driver.exceptions.Neo4jException;
import org.neo4j.driver.exceptions.RetryableException;
import org.neo4j.driver.summary.GqlNotification;
import org.neo4j.driver.summary.InputPosition;
import org.neo4j.driver.summary.ResultSummary;
import org.neo4j.driver.types.Entity;
import org.neo4j.driver.types.Float32Vector;
import org.neo4j.driver.types.Float64Vector;
import org.neo4j.driver.types.Int16Vector;
import org.neo4j.driver.types.Int32Vector;
import org.neo4j.driver.types.Int64Vector;
import org.neo4j.driver.types.Int8Vector;
import org.neo4j.driver.types.IsoDuration;
import org.neo4j.driver.types.Node;
import org.neo4j.driver.types.Path;
import org.neo4j.driver.types.Point;
import org.neo4j.driver.types.Relationship;
import org.neo4j.driver.types.UnsupportedType;

/**
 * Typed JSON (values.json) to driver values and back, and the normal form of errors and summaries. The rules are those
 * of ../python/norm.py. An object of this class holds the identifiers of one scenario: they differ between runs, so
 * each becomes e0, e1, … in order of appearance.
 */
final class Norm {
    private final Map<String, String> ids = new HashMap<>();

    /** A map that takes null values, which Map.of refuses. */
    static Map<String, Object> map(Object... keysAndValues) {
        var out = new LinkedHashMap<String, Object>();
        for (int i = 0; i < keysAndValues.length; i += 2) {
            out.put((String) keysAndValues[i], keysAndValues[i + 1]);
        }
        return out;
    }

    // Typed JSON to driver values

    static Object toDriver(Object v) {
        if (v instanceof List<?> l) {
            var out = new ArrayList<Object>();
            l.forEach(x -> out.add(toDriver(x)));
            return out;
        }
        if (v instanceof Map<?, ?> m) {
            var e = m.entrySet().iterator().next();
            return typed((String) e.getKey(), e.getValue());
        }
        return v;
    }

    private static Object typed(String kind, Object v) {
        switch (kind) {
            case "map" -> {
                var out = new LinkedHashMap<String, Object>();
                ((Map<?, ?>) v).forEach((k, x) -> out.put((String) k, toDriver(x)));
                return out;
            }
            case "duration" -> {
                var x = (List<?>) v;
                return Values.isoDuration((Long) x.get(0), (Long) x.get(1), (Long) x.get(2), ((Long) x.get(3)).intValue());
            }
            case "point" -> {
                var x = (List<?>) v;
                int srid = ((Long) x.get(0)).intValue();
                var c = x.stream().skip(1).mapToDouble(y -> Double.parseDouble((String) y)).toArray();
                return c.length == 2 ? Values.point(srid, c[0], c[1]) : Values.point(srid, c[0], c[1], c[2]);
            }
            case "vector" -> {
                var m = (Map<?, ?>) v;
                return vector((String) m.get("type"), ((List<?>) m.get("elements")).toArray(String[]::new));
            }
            default -> {}
        }
        var s = (String) v;
        return switch (kind) {
            case "int" -> Long.valueOf(s);
            case "float" -> Double.valueOf(s);
            case "bytes" -> HexFormat.of().parseHex(s);
            case "date" -> LocalDate.parse(s);
            case "local_time" -> LocalTime.parse(s);
            case "time" -> OffsetTime.parse(s);
            case "local_datetime" -> LocalDateTime.parse(s);
            case "datetime" -> s.endsWith("]") ? ZonedDateTime.parse(s) : OffsetDateTime.parse(s);
            case "uuid" -> UUID.fromString(s);
            default -> throw new IllegalArgumentException(kind);
        };
    }

    private static Value vector(String type, String[] e) {
        int n = e.length;
        switch (type) {
            case "INTEGER8" -> {
                var a = new byte[n];
                for (int i = 0; i < n; i++) a[i] = Byte.parseByte(e[i]);
                return Values.vector(a);
            }
            case "INTEGER16" -> {
                var a = new short[n];
                for (int i = 0; i < n; i++) a[i] = Short.parseShort(e[i]);
                return Values.vector(a);
            }
            case "INTEGER32" -> {
                return Values.vector(Arrays.stream(e).mapToInt(Integer::parseInt).toArray());
            }
            case "INTEGER64" -> {
                return Values.vector(Arrays.stream(e).mapToLong(Long::parseLong).toArray());
            }
            case "FLOAT32" -> {
                var a = new float[n];
                for (int i = 0; i < n; i++) a[i] = Float.parseFloat(e[i]);
                return Values.vector(a);
            }
            case "FLOAT64" -> {
                return Values.vector(Arrays.stream(e).mapToDouble(Double::parseDouble).toArray());
            }
            default -> throw new IllegalArgumentException(type);
        }
    }

    // Driver values to typed JSON

    /** The shortest text that gives the number back, in the form of Python's repr. */
    static String floating(double f) {
        if (Double.isNaN(f)) {
            return "NaN";
        }
        if (Double.isInfinite(f)) {
            return f > 0 ? "Infinity" : "-Infinity";
        }
        if (f == 0) {
            return Double.toString(f);
        }
        // Since JDK 19 toString gives the shortest digits, but at least two: 4.9E-324 is 5e-324.
        var d = new BigDecimal(f == Double.MIN_VALUE || f == -Double.MIN_VALUE ? (f < 0 ? "-5e-324" : "5e-324") : Double.toString(f));
        d = d.stripTrailingZeros();
        var digits = d.unscaledValue().abs().toString();
        int exp = digits.length() - 1 - d.scale();
        var sign = f < 0 ? "-" : "";
        if (exp < -4 || exp >= 16) {
            var rest = digits.length() > 1 ? "." + digits.substring(1) : "";
            return "%s%s%se%s%02d".formatted(sign, digits.charAt(0), rest, exp < 0 ? "-" : "+", Math.abs(exp));
        }
        var plain = d.toPlainString();
        return plain.contains(".") ? plain : plain + ".0";
    }

    private static String date(LocalDate d) {
        return "%04d-%02d-%02d".formatted(d.getYear(), d.getMonthValue(), d.getDayOfMonth());
    }

    private static String time(LocalTime t) {
        var nanos = t.getNano() == 0 ? "" : ".%09d".formatted(t.getNano()).replaceAll("0+$", "");
        return "%02d:%02d:%02d%s".formatted(t.getHour(), t.getMinute(), t.getSecond(), nanos);
    }

    private static String offset(ZoneOffset z) {
        return z.getTotalSeconds() == 0 ? "+00:00" : z.getId();
    }

    private String id(String elementId) {
        return ids.computeIfAbsent(elementId, k -> "e" + ids.size());
    }

    private Map<String, Object> properties(Entity e) {
        var out = new TreeMap<String, Object>();
        e.keys().forEach(k -> out.put(k, value(e.get(k))));
        return out;
    }

    private static Map<String, Object> vector(String type, int n, java.util.function.IntFunction<String> at) {
        var e = new ArrayList<Object>();
        for (int i = 0; i < n; i++) {
            e.add(at.apply(i));
        }
        return map("vector", map("type", type, "elements", e));
    }

    Object value(Object v) {
        return switch (v) {
            case null -> null;
            case Value x -> value(x.asObject());
            case Boolean b -> b;
            case String s -> s;
            case Long n -> map("int", n.toString());
            case Double f -> map("float", floating(f));
            case byte[] b -> map("bytes", HexFormat.of().formatHex(b));
            case Node n -> map("node", map("id", id(n.elementId()), "labels",
                    StreamSupport.stream(n.labels().spliterator(), false).sorted().toList(), "properties", properties(n)));
            case Relationship r -> {
                // In the order of ../python/norm.py, which numbers the identifiers.
                var self = id(r.elementId());
                yield map("relationship", map("id", self, "type", r.type(), "start", id(r.startNodeElementId()),
                        "end", id(r.endNodeElementId()), "properties", properties(r)));
            }
            case Path p -> {
                var nodes = new ArrayList<Object>();
                p.nodes().forEach(n -> nodes.add(value(n)));
                var relationships = new ArrayList<Object>();
                p.relationships().forEach(r -> relationships.add(value(r)));
                yield map("path", map("nodes", nodes, "relationships", relationships));
            }
            case IsoDuration d -> map("duration", List.of(d.months(), d.days(), d.seconds(), d.nanoseconds()));
            case Point p -> {
                var out = new ArrayList<Object>(List.of(p.srid(), floating(p.x()), floating(p.y())));
                if (!Double.isNaN(p.z())) {
                    out.add(floating(p.z()));
                }
                yield map("point", out);
            }
            case List<?> l -> {
                var out = new ArrayList<Object>();
                l.forEach(x -> out.add(value(x)));
                yield out;
            }
            case Map<?, ?> m -> {
                var out = new TreeMap<String, Object>();
                m.forEach((k, x) -> out.put((String) k, value(x)));
                yield map("map", out);
            }
            case ZonedDateTime d -> {
                var text = date(d.toLocalDate()) + "T" + time(d.toLocalTime()) + offset(d.getOffset());
                yield map("datetime", d.getZone() instanceof ZoneOffset ? text : text + "[" + d.getZone().getId() + "]");
            }
            case OffsetDateTime d -> value(d.toZonedDateTime());
            case LocalDateTime d -> map("local_datetime", date(d.toLocalDate()) + "T" + time(d.toLocalTime()));
            case LocalDate d -> map("date", date(d));
            case LocalTime t -> map("local_time", time(t));
            case OffsetTime t -> map("time", time(t.toLocalTime()) + offset(t.getOffset()));
            case Int8Vector x -> vector("INTEGER8", x.length(), i -> "" + x.toArray()[i]);
            case Int16Vector x -> vector("INTEGER16", x.length(), i -> "" + x.toArray()[i]);
            case Int32Vector x -> vector("INTEGER32", x.length(), i -> "" + x.toArray()[i]);
            case Int64Vector x -> vector("INTEGER64", x.length(), i -> "" + x.toArray()[i]);
            case Float32Vector x -> vector("FLOAT32", x.length(), i -> floating(x.toArray()[i]));
            case Float64Vector x -> vector("FLOAT64", x.length(), i -> floating(x.toArray()[i]));
            case UUID u -> map("uuid", u.toString());
            case UnsupportedType u -> map("unsupported", map("name", u.name(), "message", u.message().orElse(null),
                    "minimum", version(u.minProtocolVersion())));
            default -> throw new IllegalArgumentException("no normal form of " + v.getClass());
        };
    }

    static List<Integer> version(String text) {
        return Arrays.stream(text.split("\\.")).map(Integer::valueOf).toList();
    }

    // Errors and summaries

    private record Scrub(Pattern pattern, String by) {
        Scrub(String pattern, String by) {
            this(Pattern.compile(pattern), by);
        }
    }

    private static final String UUIDS = "[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}";

    /** Equal to SCRUB of ../python/norm.py. */
    private static final List<Scrub> SCRUBS = List.of(
            new Scrub("\\b\\d+:" + UUIDS + ":\\d+", "<element_id>"),
            new Scrub(UUIDS, "<uuid>"),
            new Scrub("(127\\.0\\.0\\.1|localhost):\\d+", "<address>"),
            new Scrub("\\b(transaction|query|bolt|Node|NODE|Relationship|RELATIONSHIP|node|relationship|tx)([-(: ])\\d+", "$1$2<n>"),
            new Scrub("(latest transaction ID is '|Latest database version is )\\d+", "$1<n>"),
            new Scrub("node<\\d+>", "node<n>"),
            new Scrub("\\[B@[0-9a-f]+", "[B@<hash>"),
            new Scrub("\\b(transactionId|clientId)=\\d+", "$1=<n>"));

    /** A text without what differs between two runs. */
    static String scrub(String text) {
        for (var s : SCRUBS) {
            text = text == null ? null : s.pattern.matcher(text).replaceAll(s.by);
        }
        return text;
    }

    /** A diagnostic record as JSON. */
    private static Object plain(Object v) {
        return switch (v) {
            case Value x -> plain(x.asObject());
            case Map<?, ?> m -> {
                var out = new TreeMap<String, Object>();
                m.forEach((k, x) -> out.put((String) k, plain(x)));
                yield out;
            }
            case List<?> l -> l.stream().map(Norm::plain).toList();
            case String s -> scrub(s);
            case null, default -> v;
        };
    }

    /** An exception: what the server sent, or, for an error of the driver itself, its class. */
    static Map<String, Object> error(Throwable t) {
        // The driver gives its own errors the code N/A.
        if (!(t instanceof Neo4jException e) || e.code().equals("N/A")) {
            return map("error", map("from", "driver", "class", t.getClass().getSimpleName()));
        }
        var causes = new ArrayList<Object>();
        for (var c = e.gqlCause(); c.isPresent(); c = c.get().gqlCause()) {
            var x = c.get();
            causes.add(map("gql_status", x.gqlStatus(), "description", scrub(x.statusDescription()),
                    "classification", x.rawClassification().orElse(null), "message", scrub(x.getMessage())));
        }
        return map("error", map("from", "server", "code", e.code(), "message", scrub(e.getMessage()),
                "gql_status", e.gqlStatus(), "description", scrub(e.statusDescription()),
                "classification", e.rawClassification().orElse(null), "diagnostic_record", plain(e.diagnosticRecord()),
                "causes", causes, "retryable", e instanceof RetryableException));
    }

    private static List<Integer> position(InputPosition p) {
        return p == null ? null : List.of(p.line(), p.column(), p.offset());
    }

    // The notifications, which a server may send, are deprecated in the driver.
    @SuppressWarnings("deprecation")
    static Map<String, Object> summary(ResultSummary s) {
        var c = s.counters();
        var counters = map("nodes_created", c.nodesCreated(), "nodes_deleted", c.nodesDeleted(),
                "relationships_created", c.relationshipsCreated(), "relationships_deleted", c.relationshipsDeleted(),
                "properties_set", c.propertiesSet(), "labels_added", c.labelsAdded(), "labels_removed", c.labelsRemoved(),
                "indexes_added", c.indexesAdded(), "indexes_removed", c.indexesRemoved(),
                "constraints_added", c.constraintsAdded(), "constraints_removed", c.constraintsRemoved(),
                "system_updates", c.systemUpdates(), "contains_updates", c.containsUpdates(),
                "contains_system_updates", c.containsSystemUpdates());
        counters.values().removeIf(x -> x.equals(0) || x.equals(false));
        var gql = new ArrayList<Object>();
        for (var g : s.gqlStatusObjects()) {
            var n = g instanceof GqlNotification x ? x : null;
            gql.add(map("gql_status", g.gqlStatus(), "description", scrub(g.statusDescription()),
                    "classification", n == null ? null : n.rawClassification().orElse(null),
                    "severity", n == null ? null : n.rawSeverity().orElse(null),
                    "position", n == null ? null : position(n.position().orElse(null)),
                    "diagnostic_record", plain(g.diagnosticRecord())));
        }
        var notifications = new ArrayList<Object>();
        for (var n : s.notifications()) {
            notifications.add(map("code", n.code(), "title", n.title(), "description", scrub(n.description()),
                    "severity", n.rawSeverityLevel().orElse(null), "category", n.rawCategory().orElse(null),
                    "position", position(n.position())));
        }
        var type = s.queryType() == null ? null : switch (s.queryType()) {
            case READ_ONLY -> "r";
            case READ_WRITE -> "rw";
            case WRITE_ONLY -> "w";
            case SCHEMA_WRITE -> "s";
        };
        return map("query_type", type, "database", s.database().name(), "counters", counters,
                "times", s.resultAvailableAfter(TimeUnit.MILLISECONDS) >= 0 && s.resultConsumedAfter(TimeUnit.MILLISECONDS) >= 0,
                "gql", gql, "notifications", notifications);
    }
}
