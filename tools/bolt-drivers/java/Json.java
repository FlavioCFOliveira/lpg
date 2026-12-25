import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/** JSON as Map, List, String, Boolean, Long and null: the JDK has no JSON, and the files here hold no other number. */
final class Json {
    private final String s;
    private int at;

    private Json(String s) {
        this.s = s;
    }

    static Object read(String text) {
        var j = new Json(text);
        var v = j.value();
        if (j.next() != 0) {
            throw j.wrong();
        }
        return v;
    }

    private IllegalArgumentException wrong() {
        return new IllegalArgumentException("not the JSON of this suite, at " + at);
    }

    /** The next character that is no white space, or 0 at the end; it stays unread. */
    private char next() {
        while (at < s.length() && " \t\r\n".indexOf(s.charAt(at)) >= 0) {
            at++;
        }
        return at < s.length() ? s.charAt(at) : 0;
    }

    private boolean take(char c) {
        if (next() != c) {
            return false;
        }
        at++;
        return true;
    }

    private void need(char c) {
        if (!take(c)) {
            throw wrong();
        }
    }

    private Object word(String word, Object v) {
        if (!s.startsWith(word, at)) {
            throw wrong();
        }
        at += word.length();
        return v;
    }

    private Object value() {
        switch (next()) {
            case '{' -> {
                at++;
                var out = new LinkedHashMap<String, Object>();
                if (take('}')) {
                    return out;
                }
                do {
                    next();
                    var key = string();
                    need(':');
                    out.put(key, value());
                } while (take(','));
                need('}');
                return out;
            }
            case '[' -> {
                at++;
                var out = new ArrayList<Object>();
                if (take(']')) {
                    return out;
                }
                do {
                    out.add(value());
                } while (take(','));
                need(']');
                return out;
            }
            case '"' -> {
                return string();
            }
            case 't' -> {
                return word("true", true);
            }
            case 'f' -> {
                return word("false", false);
            }
            case 'n' -> {
                return word("null", null);
            }
            default -> {
                int from = at;
                while (at < s.length() && "-0123456789".indexOf(s.charAt(at)) >= 0) {
                    at++;
                }
                return Long.valueOf(s.substring(from, at));
            }
        }
    }

    private String string() {
        need('"');
        var out = new StringBuilder();
        while (true) {
            char c = s.charAt(at++);
            if (c == '"') {
                return out.toString();
            }
            if (c != '\\') {
                out.append(c);
                continue;
            }
            c = s.charAt(at++);
            switch (c) {
                case 'b' -> out.append('\b');
                case 'f' -> out.append('\f');
                case 'n' -> out.append('\n');
                case 'r' -> out.append('\r');
                case 't' -> out.append('\t');
                case 'u' -> {
                    out.append((char) Integer.parseInt(s, at, at + 4, 16));
                    at += 4;
                }
                default -> out.append(c);
            }
        }
    }

    static String write(Object v) {
        var out = new StringBuilder();
        write(v, out);
        return out.toString();
    }

    private static void write(Object v, StringBuilder out) {
        switch (v) {
            case null -> out.append("null");
            case Boolean b -> out.append(b);
            case Integer n -> out.append(n);
            case Long n -> out.append(n);
            case String t -> {
                out.append('"');
                for (char c : t.toCharArray()) {
                    if (c >= ' ' && c < 127 && c != '"' && c != '\\') {
                        out.append(c);
                    } else {
                        out.append(String.format("\\u%04x", (int) c));
                    }
                }
                out.append('"');
            }
            case List<?> l -> {
                var by = "[";
                for (var x : l) {
                    out.append(by);
                    write(x, out);
                    by = ",";
                }
                out.append(l.isEmpty() ? "[]" : "]");
            }
            case Map<?, ?> m -> {
                var by = "{";
                for (var e : m.entrySet()) {
                    out.append(by);
                    write(e.getKey(), out);
                    out.append(':');
                    write(e.getValue(), out);
                    by = ",";
                }
                out.append(m.isEmpty() ? "{}" : "}");
            }
            default -> throw new IllegalArgumentException("no JSON for " + v.getClass());
        }
    }
}
