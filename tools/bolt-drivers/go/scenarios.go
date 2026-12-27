package main

import (
	"context"
	"encoding/base64"
	"errors"
	"fmt"
	"reflect"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/neo4j/neo4j-go-driver/v6/neo4j"
	"github.com/neo4j/neo4j-go-driver/v6/neo4j/config"
	"github.com/neo4j/neo4j-go-driver/v6/neo4j/notifications"
)

type conf = neo4j.SessionConfig

func info(s *suite, d neo4j.Driver) m {
	i := must(d.GetServerInfo(ctx))
	v := i.ProtocolVersion()
	return m{"agent": i.Agent(), "protocol": []int{v.Major, v.Minor},
		"address_is_the_one_given": i.Address() == s.address}
}

func login(s *suite, auth neo4j.AuthToken, scheme string) any {
	d := s.driver(scheme, auth)
	defer d.Close(ctx)
	return outcome(d.VerifyConnectivity(ctx))
}

func rowsAndDatabase(x neo4j.Session, text string) any {
	res, err := x.Run(ctx, text, nil)
	if err != nil {
		return failure(err)
	}
	records, err := res.Collect(ctx)
	if err != nil {
		return failure(err)
	}
	rows := [][]any{}
	for _, r := range records {
		rows = append(rows, r.Values)
	}
	return m{"rows": rows, "database": must(res.Consume(ctx)).Database().Name()}
}

func sessionAuth(s *suite, auth neo4j.AuthToken) any {
	d := s.driver("bolt", s.auth)
	defer d.Close(ctx)
	must(0, d.VerifyConnectivity(ctx))
	out := []any{}
	for _, a := range []*neo4j.AuthToken{&auth, nil} {
		out = append(out, with(d.NewSession(ctx, conf{Auth: a}), func(x neo4j.Session) any {
			return attempt(raw(auto(x), s.q("one"), nil))
		}))
	}
	return out
}

func literal(key string) func(*suite) any {
	return func(s *suite) any { return attempt(s.try(key, nil)) }
}

func valueParam(v any) func(*suite) any {
	return func(s *suite) any {
		rows, err := s.try("echo", m{"v": toDriver(v)})
		if err != nil {
			return failure(err)
		}
		return first(rows)
	}
}

func begin(x neo4j.Session, c ...func(*neo4j.TransactionConfig)) neo4j.ExplicitTransaction {
	return must(x.BeginTransaction(ctx, c...))
}

// some reads n rows of a result: their first values.
func some(r neo4j.Result, n int) []any {
	out := []any{}
	for len(out) < n && r.Next(ctx) {
		out = append(out, r.Record().Values[0])
	}
	must(0, r.Err())
	return out
}

func allInOrder(s *suite, fetch int) any {
	return with(s.session(conf{FetchSize: fetch}), func(x neo4j.Session) any {
		got := must(raw(auto(x), s.q("range"), m{"l": numbers(0, 5000)}))
		ok := len(got) == 5000
		for i, r := range got {
			ok = ok && r[0] == int64(i)
		}
		return m{"rows": len(got), "in_order": ok}
	})
}

func summarise(s *suite, d neo4j.Driver, key string, p m) any {
	return with(d.NewSession(ctx, conf{}), func(x neo4j.Session) any {
		r, err := finish(auto(x), s.q(key), p)
		if err != nil {
			return failure(err)
		}
		return summary(r)
	})
}

func fails(key string, p m) func(*suite) any {
	return func(s *suite) any { return attempt(s.try(key, p)) }
}

func marksOfWrite(s *suite, i int, given neo4j.Bookmarks) neo4j.Bookmarks {
	return with(s.session(conf{Bookmarks: given}), func(x neo4j.Session) neo4j.Bookmarks {
		must(0, done(auto(x), s.q("insert_n"), m{"i": i}))
		return x.LastBookmarks()
	})
}

// withBookmark observes what an auto-commit RUN and a BEGIN answer to a
// bookmark, and whether they took more than a second.
func withBookmark(s *suite, text string) any {
	out := m{}
	for _, name := range []string{"autocommit", "begin"} {
		at := time.Now()
		out[name] = with(s.session(conf{Bookmarks: neo4j.BookmarksFromRawValues(text)}), func(x neo4j.Session) any {
			if name == "autocommit" {
				return outcome(done(auto(x), s.q("one"), nil))
			}
			t, err := x.BeginTransaction(ctx)
			if err != nil {
				return failure(err)
			}
			return outcome(done(in(t), s.q("one"), nil))
		})
		out[name+"_waited"] = time.Since(at) > time.Second
	}
	return out
}

// altered is another bookmark in the format of `mark`: of another database,
// or of a commit far in the future. See ../python/suite.py.
func altered(mark string, foreign bool) string {
	if text, ok := strings.CutPrefix(mark, "FB:"); ok {
		b := must(base64.RawStdEncoding.DecodeString(strings.TrimRight(text, "=")))
		if foreign {
			b[5] ^= 0xFF
		} else {
			b = append(b[:19:19], 0xca, 0x7f, 0xff, 0xff, 0x00, 0x90)
		}
		return "FB:" + base64.StdEncoding.EncodeToString(b)
	}
	at := strings.LastIndex(mark, ":")
	if foreign {
		if at < 0 {
			return ""
		}
		digits := "00000000"
		if strings.HasPrefix(mark, digits) {
			digits = "11111111"
		}
		return digits + mark[8:]
	}
	return mark[:at+1] + strconv.FormatInt(must(strconv.ParseInt(mark[at+1:], 10, 64))+1e9, 10)
}

func alteredBookmark(foreign bool) func(*suite) any {
	return func(s *suite) any {
		marks := marksOfWrite(s, 1, nil)
		if len(marks) == 0 {
			return "the server gives no bookmark"
		}
		text := altered(marks[0], foreign)
		if text == "" {
			return "the server's bookmarks do not name a database"
		}
		return withBookmark(s, text)
	}
}

func inDatabase(s *suite, name string) any {
	return with(s.session(conf{DatabaseName: name}), func(x neo4j.Session) any {
		return rowsAndDatabase(x, s.q("one"))
	})
}

func impersonate(s *suite, user string) any {
	return with(s.session(conf{ImpersonatedUser: user}), func(x neo4j.Session) any {
		return attempt(raw(auto(x), s.q("one"), nil))
	})
}

func seenMetadata(meta m) func(*suite) any {
	return func(s *suite) any {
		text, c := s.q("transactions_metadata"), neo4j.WithTxMetadata(meta)
		column := func(r runner) any {
			rows, err := raw(r, text, nil)
			if err != nil {
				return failure(err)
			}
			out := []any{}
			for _, row := range rows {
				out = append(out, s.n.value(row[0]))
			}
			return out
		}
		return inSession(s, func(x neo4j.Session) any {
			out := m{"autocommit": column(auto(x, c))}
			t := begin(x, c)
			defer t.Close(ctx)
			out["begin"] = column(in(t))
			return out
		})
	}
}

// together runs each function in a goroutine: their outcomes.
func together(fs ...func() error) []any {
	out := make([]any, len(fs))
	var w sync.WaitGroup
	for i, f := range fs {
		w.Add(1)
		go func() {
			defer w.Done()
			defer func() {
				if e := recover(); e != nil {
					out[i] = m{"broken": fmt.Sprint(e)}
				}
			}()
			out[i] = outcome(f())
		}()
	}
	w.Wait()
	return out
}

func managed(f func(neo4j.ManagedTransaction) error) neo4j.ManagedTransactionWork {
	return func(t neo4j.ManagedTransaction) (any, error) { return nil, f(t) }
}

func inManaged(t neo4j.ManagedTransaction) runner {
	return func(text string, p m) (neo4j.Result, error) { return t.Run(ctx, text, p) }
}

const half = 500 * time.Millisecond

var scenarios = map[string]func(*suite) any{
	// Connection

	"connect.bolt": func(s *suite) any { return info(s, s.d) },
	"connect.neo4j": func(s *suite) any {
		d := s.driver("neo4j", s.auth)
		defer d.Close(ctx)
		out := info(s, d)
		out["write"] = with(d.NewSession(ctx, conf{}), func(x neo4j.Session) any {
			return must(x.ExecuteWrite(ctx, func(t neo4j.ManagedTransaction) (any, error) {
				rows, err := raw(inManaged(t), s.q("insert_n_return"), m{"i": 1})
				if err != nil {
					return nil, err
				}
				return rows[0][0], nil
			}))
		})
		r := with(d.NewSession(ctx, conf{AccessMode: neo4j.AccessModeRead}), func(x neo4j.Session) any {
			return rowsAndDatabase(x, s.q("count_n"))
		}).(m)
		out["read"], out["database"] = r["rows"].([][]any)[0][0], r["database"]
		return out
	},
	"connect.neo4j_database": func(s *suite) any {
		d := s.driver("neo4j", s.auth)
		defer d.Close(ctx)
		return with(d.NewSession(ctx, conf{DatabaseName: s.database}), func(x neo4j.Session) any {
			return rowsAndDatabase(x, s.q("one"))
		})
	},
	"connect.neo4j_unknown_database": func(s *suite) any {
		d := s.driver("neo4j", s.auth)
		defer d.Close(ctx)
		return with(d.NewSession(ctx, conf{DatabaseName: "nosuchdb"}), func(x neo4j.Session) any {
			return attempt(raw(auto(x), s.q("one"), nil))
		})
	},
	"connect.execute_query": func(s *suite) any {
		r := must(neo4j.ExecuteQuery(ctx, s.d, s.q("insert_n_return"), m{"i": 7}, neo4j.EagerResultTransformer))
		rows := []any{}
		for _, x := range r.Records {
			rows = append(rows, s.n.list(x.Values))
		}
		return m{"keys": r.Keys, "rows": rows, "summary": summary(r.Summary)}
	},

	// Authentication

	"auth.basic": func(s *suite) any { return login(s, s.auth, "bolt") },
	"auth.wrong_password": func(s *suite) any {
		return m{"bolt": login(s, neo4j.BasicAuth(s.user, "wrong-password", ""), "bolt")}
	},
	"auth.unknown_user": func(s *suite) any {
		a := neo4j.BasicAuth("nobody", "wrong-password", "")
		return m{"bolt": login(s, a, "bolt"), "neo4j": login(s, a, "neo4j")}
	},
	"auth.none_refused": func(s *suite) any { return login(s, neo4j.NoAuth(), "bolt") },
	"auth.unknown_scheme": func(s *suite) any {
		return login(s, neo4j.CustomAuth("nosuchscheme", "u", "c", "", nil), "bolt")
	},
	"auth.verify": func(s *suite) any {
		check := func(a neo4j.AuthToken) any {
			err := s.d.VerifyAuthentication(ctx, &a)
			var wrong *neo4j.InvalidAuthenticationError
			if errors.As(err, &wrong) {
				return false
			}
			return attempt(true, err)
		}
		return m{"right": check(s.auth), "wrong": check(neo4j.BasicAuth("nobody", "wrong-password", ""))}
	},
	"auth.session": func(s *suite) any { return sessionAuth(s, neo4j.BasicAuth(s.user, s.password, "native")) },
	"auth.session_wrong": func(s *suite) any {
		return sessionAuth(s, neo4j.BasicAuth("nobody", "wrong-password", ""))
	},

	// Values

	"value.scalar_literals":   literal("scalar_literals"),
	"value.temporal_literals": literal("temporal_literals"),
	"value.vector_literal":    literal("vector_literal"),
	"value.uuid_literal":      literal("uuid_literal"),
	"value.elements":          literal("insert_element_values"),
	"value.path": func(s *suite) any {
		s.run("insert_element_values", nil)
		return m{"path": s.run("path", nil), "path_reversed": s.run("path_reversed", nil), "path_zero": s.run("path_zero", nil)}
	},
	"value.path_undirected": func(s *suite) any {
		s.run("insert_undirected", nil)
		out := m{}
		for _, k := range []string{"path_undirected", "path_undirected_reversed", "path_undirected_loop"} {
			out[k] = s.run(k, nil)
		}
		return out
	},
	"value.elements_nested": func(s *suite) any {
		s.run("insert_element_values", nil)
		return s.run("elements_nested", nil)
	},
	"value.node_as_parameter": func(s *suite) any {
		return inSession(s, func(x neo4j.Session) any {
			node := must(raw(auto(x), s.q("insert_element_values"), nil))[0][0].(neo4j.Node)
			// The server's identifiers differ in each run.
			node.Id, node.ElementId = 0, "x" //nolint:staticcheck // Id is deprecated, and sent.
			return attempt(s.rows(auto(x), "echo", m{"v": node}))
		})
	},

	// Transactions

	"tx.autocommit": func(s *suite) any {
		s.run("insert_n", m{"i": 1})
		return s.run("read_n", nil)
	},
	"tx.autocommit_unconsumed": func(s *suite) any {
		for i, key := range []string{"insert_n", "insert_n_return"} {
			inSession(s, func(x neo4j.Session) any { return must(x.Run(ctx, s.q(key), m{"i": i + 1})) })
		}
		return s.run("read_n", nil)
	},
	"tx.commit": func(s *suite) any {
		out := inSession(s, func(x neo4j.Session) m {
			t := begin(x)
			must(0, done(in(t), s.q("insert_n"), m{"i": 1}))
			out := m{"inside": s.runIn(in(t), "read_n", nil), "outside": s.run("read_n", nil)}
			must(0, t.Commit(ctx))
			return out
		})
		out["after"] = s.run("read_n", nil)
		return out
	},
	"tx.rollback": func(s *suite) any {
		inSession(s, func(x neo4j.Session) any {
			t := begin(x)
			must(0, done(in(t), s.q("insert_n"), m{"i": 1}))
			return must(0, t.Rollback(ctx))
		})
		return s.count()
	},
	"tx.close": func(s *suite) any {
		return inSession(s, func(x neo4j.Session) any {
			t := begin(x)
			must(0, done(in(t), s.q("insert_n"), m{"i": 1}))
			must(0, t.Close(ctx))
			return m{"count": s.count(), "session_goes_on": s.runIn(auto(x), "one", nil)}
		})
	},
	"tx.session_close": func(s *suite) any {
		inSession(s, func(x neo4j.Session) any { return must(begin(x).Run(ctx, s.q("insert_n"), m{"i": 1})) })
		return s.count()
	},
	"tx.run_after_commit": func(s *suite) any {
		return inSession(s, func(x neo4j.Session) any {
			t := begin(x)
			must(0, t.Commit(ctx))
			return m{"run": outcome(done(in(t), s.q("one"), nil)), "commit": outcome(t.Commit(ctx))}
		})
	},
	"tx.second_begin": func(s *suite) any {
		return inSession(s, func(x neo4j.Session) any {
			defer begin(x).Close(ctx)
			_, err := x.BeginTransaction(ctx)
			return outcome(err)
		})
	},
	"tx.repeatable_read": func(s *suite) any {
		s.run("insert_n", m{"i": 1})
		s.run("set_n", m{"i": 1, "k": 1})
		return inSession(s, func(x neo4j.Session) any {
			t := begin(x)
			a := first(s.runIn(in(t), "get_k", m{"i": 1}))
			s.run("set_n", m{"i": 1, "k": 2})
			b := first(s.runIn(in(t), "get_k", m{"i": 1}))
			return m{"first": a, "second": b, "commit": outcome(t.Commit(ctx))}
		})
	},
	"tx.gql_statements": func(s *suite) any {
		out := m{}
		for _, k := range []string{"gql_start_transaction", "gql_commit", "gql_rollback", "gql_session_set", "gql_session_close"} {
			out[k] = attempt(s.try(k, nil))
		}
		inSession(s, func(x neo4j.Session) any {
			out["commit_inside_a_transaction"] = attempt(s.rows(in(begin(x)), "gql_commit", nil))
			return nil
		})
		return out
	},

	// Streams

	"stream.small_fetch": func(s *suite) any { return allInOrder(s, 7) },
	"stream.fetch_all":   func(s *suite) any { return allInOrder(s, neo4j.FetchAll) },
	"stream.partial_consume": func(s *suite) any {
		return with(s.session(conf{FetchSize: 2}), func(x neo4j.Session) any {
			r := must(x.Run(ctx, s.q("range"), m{"l": numbers(0, 5000)}))
			got := some(r, 3)
			return m{"read": got, "summary": summary(must(r.Consume(ctx))), "next": s.runIn(auto(x), "one", nil)}
		})
	},
	"stream.partial_next_run": func(s *suite) any {
		return with(s.session(conf{FetchSize: 2}), func(x neo4j.Session) any {
			got := some(must(x.Run(ctx, s.q("range"), m{"l": numbers(0, 5000)})), 3)
			return m{"read": got, "next": s.runIn(auto(x), "one", nil)}
		})
	},
	"stream.several_open": func(s *suite) any {
		return with(s.session(conf{FetchSize: 2}), func(x neo4j.Session) any {
			t := begin(x)
			var open []neo4j.Result
			for _, b := range []int{0, 10, 20} {
				open = append(open, must(t.Run(ctx, s.q("range"), m{"l": numbers(b, 7)})))
			}
			turns := []any{}
			for range 7 {
				turn := []any{}
				for _, r := range open {
					turn = append(turn, some(r, 1)...)
				}
				turns = append(turns, turn)
			}
			return m{"turns": turns, "commit": outcome(t.Commit(ctx))}
		})
	},
	"stream.empty": func(s *suite) any {
		return inSession(s, func(x neo4j.Session) any {
			r := must(x.Run(ctx, s.q("empty"), nil))
			keys := must(r.Keys())
			return m{"keys": keys, "rows": some(r, 9), "summary": summary(must(r.Consume(ctx)))}
		})
	},
	"stream.columns": func(s *suite) any {
		return inSession(s, func(x neo4j.Session) any {
			r := must(x.Run(ctx, s.q("columns"), nil))
			return m{"keys": must(r.Keys()), "rows": []any{must(r.Single(ctx)).Values}}
		})
	},
	"stream.duplicate_columns": literal("duplicate_columns"),
	"stream.large_value": func(s *suite) any {
		text := strings.Repeat("é0123456789abcde", 65536)
		return inSession(s, func(x neo4j.Session) any {
			got := must(raw(auto(x), s.q("echo"), m{"v": text}))[0][0].(string)
			return m{"bytes": len(got), "equal": got == text}
		})
	},
	"stream.many_columns": func(s *suite) any {
		p, items := m{}, make([]string, 300)
		for i := range items {
			p[fmt.Sprintf("p%d", i)] = i
			items[i] = fmt.Sprintf("$p%d AS c%d", i, i)
		}
		return inSession(s, func(x neo4j.Session) any {
			row := must(must(x.Run(ctx, "RETURN "+strings.Join(items, ", "), p)).Single(ctx))
			equal := true
			for i, v := range row.Values {
				equal = equal && v == int64(i)
			}
			return m{"keys": len(row.Keys), "equal": equal}
		})
	},

	// Summaries

	"summary.insert": func(s *suite) any {
		return m{"node": summarise(s, s.d, "insert_n", m{"i": 1}), "graph": summarise(s, s.d, "insert_element_values", nil)}
	},
	"summary.insert_return": func(s *suite) any { return summarise(s, s.d, "insert_n_return", m{"i": 1}) },
	"summary.set": func(s *suite) any {
		s.numbers(2)
		return m{"property": summarise(s, s.d, "set_n", m{"i": 1, "k": 5}), "no_match": summarise(s, s.d, "set_n", m{"i": 9, "k": 5}),
			"same_value": summarise(s, s.d, "set_n", m{"i": 1, "k": 5}), "label": summarise(s, s.d, "set_label", nil),
			"remove": summarise(s, s.d, "remove_label_property", nil)}
	},
	"summary.delete": func(s *suite) any {
		s.run("insert_element_values", nil)
		return summarise(s, s.d, "detach_delete_n", nil)
	},
	"summary.read": func(s *suite) any {
		return m{"no_rows": summarise(s, s.d, "empty", nil), "rows": summarise(s, s.d, "one", nil)}
	},
	"summary.schema": func(s *suite) any {
		out := summarise(s, s.d, "schema_change", nil)
		if s.q("schema_undo") != "" {
			s.run("schema_undo", nil)
		}
		return out
	},
	"summary.notification": func(s *suite) any { return summarise(s, s.d, "unknown_label", nil) },
	"summary.warning":      func(s *suite) any { return summarise(s, s.d, "sum_with_null", nil) },
	"summary.cartesian": func(s *suite) any {
		s.numbers(2)
		return summarise(s, s.d, "cartesian", nil)
	},
	"summary.notifications_off": func(s *suite) any {
		d := s.driver("bolt", s.auth, func(c *config.Config) { c.NotificationsMinSeverity = notifications.DisabledLevel })
		defer d.Close(ctx)
		return summarise(s, d, "unknown_label", nil)
	},
	"summary.notifications_severity": func(s *suite) any {
		s.numbers(2)
		d := s.driver("bolt", s.auth, func(c *config.Config) { c.NotificationsMinSeverity = notifications.WarningLevel })
		defer d.Close(ctx)
		return m{"warning": summarise(s, d, "unknown_label", nil), "information": summarise(s, d, "cartesian", nil)}
	},

	// Errors

	"error.syntax":            fails("syntax_error", nil),
	"error.missing_parameter": fails("missing_parameter", nil),
	"error.type":              fails("type_error", nil),
	"error.type_runtime":      fails("type_error_runtime", m{"v": true}),
	"error.division":          fails("division", m{"v": 0}),
	"error.unknown_function":  fails("unknown_function", nil),
	"error.unknown_variable":  fails("unknown_variable", nil),
	"error.unknown_procedure": fails("unknown_procedure", nil),
	"error.mid_stream": func(s *suite) any {
		return with(s.session(conf{FetchSize: 2}), func(x neo4j.Session) any {
			l := []any{1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 1}
			r, err := x.Run(ctx, s.q("division_mid_stream"), m{"l": l})
			if err != nil {
				return merge(failure(err), m{"at": "run"})
			}
			n := 0
			for r.Next(ctx) {
				n++
			}
			if r.Err() == nil {
				return m{"at": "nowhere", "rows_before": n}
			}
			return merge(failure(r.Err()), m{"at": "stream", "rows_before": n})
		})
	},
	"error.constraint": func(s *suite) any {
		if s.q("constraint_create") != "" {
			s.run("constraint_create", nil)
		}
		s.run("constraint_insert", m{"k": 1})
		return inSession(s, func(x neo4j.Session) any {
			out := m{"autocommit": attempt(s.try("constraint_insert", m{"k": 1}))}
			t := begin(x)
			out["statement"] = outcome(done(in(t), s.q("constraint_insert"), m{"k": 1}))
			out["commit"] = outcome(t.Commit(ctx))
			return out
		})
	},
	"error.delete_connected": func(s *suite) any {
		s.run("insert_element_values", nil)
		return attempt(s.try("delete_n", nil))
	},
	"error.in_schema": func(s *suite) any {
		if s.q("create_schema") != "" {
			s.run("create_schema", nil)
			defer s.run("drop_schema", nil)
		}
		return fails("unknown_variable_in_schema", nil)(s)
	},
	"error.empty_text": func(s *suite) any {
		return inSession(s, func(x neo4j.Session) any {
			return m{"empty": attempt(raw(auto(x), "", nil)), "space": attempt(raw(auto(x), " ", nil))}
		})
	},
	"error.connection_after": func(s *suite) any {
		d := s.driver("bolt", s.auth, onePooled)
		defer d.Close(ctx)
		return with(d.NewSession(ctx, conf{}), func(x neo4j.Session) any {
			err := done(auto(x), s.q("syntax_error"), nil)
			return m{"failed": err != nil, "same_session": must(raw(auto(x), s.q("one"), nil)),
				"explicit": must(x.ExecuteRead(ctx, func(t neo4j.ManagedTransaction) (any, error) {
					return raw(inManaged(t), s.q("one"), nil)
				}))}
		})
	},
	"error.in_transaction": func(s *suite) any {
		out := inSession(s, func(x neo4j.Session) m {
			t := begin(x)
			must(0, done(in(t), s.q("insert_n"), m{"i": 1}))
			out := m{"failure": done(in(t), s.q("division"), m{"v": 0}) != nil}
			out["next_run"] = outcome(done(in(t), s.q("one"), nil))
			out["commit"] = outcome(t.Commit(ctx))
			out["session_goes_on"] = s.runIn(auto(x), "one", nil)
			return out
		})
		out["stored"] = s.count()
		return out
	},

	// Bookmarks

	"bookmark.commit": func(s *suite) any {
		return inSession(s, func(x neo4j.Session) any {
			out := m{"new_session": len(x.LastBookmarks())}
			t := begin(x)
			must(0, done(in(t), s.q("insert_n"), m{"i": 1}))
			must(0, t.Commit(ctx))
			a := x.LastBookmarks()
			must(0, done(auto(x), s.q("insert_n"), m{"i": 2}))
			b := x.LastBookmarks()
			must(0, done(auto(x), s.q("one"), nil))
			c := x.LastBookmarks()
			t = begin(x)
			must(0, done(in(t), s.q("insert_n"), m{"i": 3}))
			must(0, t.Rollback(ctx))
			d := x.LastBookmarks()
			_ = done(auto(x), s.q("syntax_error"), nil)
			e := x.LastBookmarks()
			return merge(out, m{"commit": len(a), "autocommit": len(b), "autocommit_new": !reflect.DeepEqual(a, b),
				"read": len(c), "read_new": !reflect.DeepEqual(b, c), "rollback_new": !reflect.DeepEqual(c, d),
				"failure_new": !reflect.DeepEqual(d, e)})
		})
	},
	"bookmark.chain": func(s *suite) any {
		var b neo4j.Bookmarks
		seen := []any{}
		for i := range 5 {
			b = marksOfWrite(s, i+1, b)
			seen = append(seen, with(s.session(conf{Bookmarks: b}), func(x neo4j.Session) any { return countOf(auto(x), s) }))
		}
		return seen
	},
	"bookmark.several": func(s *suite) any {
		b := neo4j.CombineBookmarks(marksOfWrite(s, 1, nil), marksOfWrite(s, 2, nil))
		return with(s.session(conf{Bookmarks: b}), func(x neo4j.Session) any {
			return m{"given": len(b), "count": countOf(auto(x), s)}
		})
	},
	"bookmark.malformed": func(s *suite) any {
		return m{"word": withBookmark(s, "garbage"), "empty": withBookmark(s, ""),
			"uuid_and_number": withBookmark(s, "0190b5c0-0000-7000-8000-000000000000:12")}
	},
	"bookmark.foreign": alteredBookmark(true),
	"bookmark.future":  alteredBookmark(false),

	// Access mode, database, impersonation

	"mode.read": func(s *suite) any {
		out := with(s.session(conf{AccessMode: neo4j.AccessModeRead}), func(x neo4j.Session) m {
			return m{"write": outcome(done(auto(x), s.q("insert_n"), m{"i": 1})), "read": s.runIn(auto(x), "one", nil)}
		})
		out["stored"] = s.count()
		return out
	},
	"mode.read_transaction": func(s *suite) any {
		out := inSession(s, func(x neo4j.Session) m {
			_, err := x.ExecuteRead(ctx, managed(func(t neo4j.ManagedTransaction) error {
				return done(inManaged(t), s.q("insert_n"), m{"i": 1})
			}))
			return m{"write": outcome(err)}
		})
		out["stored"] = s.count()
		return out
	},
	"db.named":        func(s *suite) any { return inDatabase(s, s.database) },
	"db.name_case":    func(s *suite) any { return inDatabase(s, strings.ToUpper(s.database)) },
	"db.illegal_name": func(s *suite) any { return inDatabase(s, "no such/db!") },
	"db.unknown": func(s *suite) any {
		return with(s.session(conf{DatabaseName: "nosuchdb"}), func(x neo4j.Session) any {
			_, err := x.BeginTransaction(ctx)
			return m{"autocommit": inDatabase(s, "nosuchdb"), "begin": outcome(err)}
		})
	},
	"impersonation.self":  func(s *suite) any { return impersonate(s, s.user) },
	"impersonation.other": func(s *suite) any { return impersonate(s, "nobody") },

	// Transaction metadata and timeout

	"metadata.visible": seenMetadata(m{"app": "x"}),
	"metadata.types":   seenMetadata(m{"n": 1, "l": []any{1, "a"}, "m": m{"k": nil}}),
	"timeout.autocommit": func(s *suite) any {
		s.numbers(200)
		return inSession(s, func(x neo4j.Session) any {
			at := time.Now()
			out := attempt(raw(auto(x, neo4j.WithTxTimeout(half)), s.q("long"), nil))
			return m{"result": out, "within_10_s": time.Since(at) < 10*time.Second, "session_goes_on": s.runIn(auto(x), "one", nil)}
		})
	},
	"timeout.transaction": func(s *suite) any {
		s.numbers(200)
		return inSession(s, func(x neo4j.Session) any {
			t := begin(x, neo4j.WithTxTimeout(half))
			out := m{"run": attempt(raw(in(t), s.q("long"), nil)), "commit": outcome(t.Commit(ctx))}
			out["session_goes_on"] = s.runIn(auto(x), "one", nil)
			return out
		})
	},
	"timeout.idle": func(s *suite) any {
		out := inSession(s, func(x neo4j.Session) m {
			t := begin(x, neo4j.WithTxTimeout(half))
			must(0, done(in(t), s.q("insert_n"), m{"i": 1}))
			time.Sleep(3 * time.Second)
			out := m{"run": attempt(raw(in(t), s.q("one"), nil)), "commit": outcome(t.Commit(ctx))}
			out["session_goes_on"] = s.runIn(auto(x), "one", nil)
			return out
		})
		out["stored"] = s.count()
		return out
	},
	"timeout.not_reached": func(s *suite) any {
		return inSession(s, func(x neo4j.Session) any {
			return must(raw(auto(x, neo4j.WithTxTimeout(30*time.Second)), s.q("one"), nil))
		})
	},
	"timeout.zero": func(s *suite) any {
		return inSession(s, func(x neo4j.Session) any {
			return attempt(raw(auto(x, neo4j.WithTxTimeout(0)), s.q("one"), nil))
		})
	},

	// Cancellation

	"cancel.running": func(s *suite) any {
		s.numbers(200)
		out := m{"client": "finished"}
		d := s.driver("bolt", s.auth)
		defer d.Close(ctx)
		x := d.NewSession(ctx, conf{})
		defer x.Close(ctx)
		short, stop := context.WithTimeout(ctx, 1500*time.Millisecond)
		defer stop()
		t := must(x.BeginTransaction(short))
		must(0, done(in(t), s.q("set_n"), m{"i": 1, "k": 99}))
		if r, err := t.Run(short, s.q("long"), nil); err != nil {
			out["client"] = "cancelled"
		} else if _, err := r.Consume(short); err != nil {
			out["client"] = "cancelled"
		}
		at := time.Now()
		out["k_after"] = s.k(1)
		_, err := s.try("set_n", m{"i": 1, "k": 1})
		out["lock"], out["free_within_10_s"] = outcome(err), time.Since(at) < 10*time.Second
		return out
	},
	"cancel.stream": func(s *suite) any {
		d := s.driver("bolt", s.auth, onePooled)
		defer d.Close(ctx)
		with(d.NewSession(ctx, conf{FetchSize: 2}), func(x neo4j.Session) any {
			return some(must(begin(x).Run(ctx, s.q("range"), m{"l": numbers(0, 5000)})), 1)
		})
		return with(d.NewSession(ctx, conf{}), func(x neo4j.Session) any { return must(raw(auto(x), s.q("one"), nil)) })
	},

	// Concurrency

	"concurrent.sessions": func(s *suite) any {
		var fs []func() error
		for b := range 8 {
			fs = append(fs, func() error {
				return inSession(s, func(x neo4j.Session) error {
					for i := range 10 {
						if err := done(auto(x), s.q("insert_n"), m{"i": b*10 + i}); err != nil {
							return err
						}
					}
					return nil
				})
			})
		}
		out := together(fs...)
		return m{"outcomes": out, "count": s.count()}
	},
	"concurrent.readers_during_write": func(s *suite) any {
		s.numbers(1)
		s.run("set_n", m{"i": 1, "k": 1})
		out := inSession(s, func(x neo4j.Session) m {
			t := begin(x)
			must(0, done(in(t), s.q("set_n"), m{"i": 1, "k": 2}))
			at := time.Now()
			out := m{"read": s.k(1), "waited": time.Since(at) > time.Second}
			out["commit"] = outcome(t.Commit(ctx))
			return out
		})
		out["after"] = s.k(1)
		return out
	},
	"concurrent.write_conflict": func(s *suite) any {
		s.numbers(1)
		out := inSession(s, func(x neo4j.Session) m {
			t := begin(x)
			must(0, done(in(t), s.q("set_n"), m{"i": 1, "k": 1}))
			second := make(chan any, 1)
			go func() {
				y := s.session(conf{})
				defer y.Close(ctx)
				second <- outcome(done(auto(y), s.q("set_n"), m{"i": 1, "k": 2}))
			}()
			out := m{"second_waits": true}
			select {
			case r := <-second:
				out["second_waits"] = false
				second <- r
			case <-time.After(time.Second):
			}
			out["first_commit"] = outcome(t.Commit(ctx))
			out["second"] = <-second
			return out
		})
		out["k"] = s.k(1)
		return out
	},
	"concurrent.deadlock": func(s *suite) any {
		s.numbers(2)
		x, y := s.session(conf{}), s.session(conf{})
		defer x.Close(ctx)
		defer y.Close(ctx)
		t, u := begin(x), begin(y)
		must(0, done(in(t), s.q("set_n"), m{"i": 1, "k": 1}))
		must(0, done(in(u), s.q("set_n"), m{"i": 2, "k": 2}))
		cross := func(tx neo4j.ExplicitTransaction, i, k int, wait time.Duration) func() error {
			return func() error {
				time.Sleep(wait)
				if err := done(in(tx), s.q("set_n"), m{"i": i, "k": k}); err != nil {
					return errors.Join(err, tx.Close(ctx))
				}
				return tx.Commit(ctx)
			}
		}
		out := m{"failed": 0, "error": nil}
		for _, o := range together(cross(t, 2, 1, 0), cross(u, 1, 2, half)) {
			if o != any("ok") {
				if out["error"] == nil {
					out["error"] = o
				}
				out["failed"] = out["failed"].(int) + 1
			}
		}
		out["same_winner"] = reflect.DeepEqual(s.k(1), s.k(2))
		return out
	},
	"concurrent.write_skew": func(s *suite) any {
		s.numbers(2)
		x, y := s.session(conf{}), s.session(conf{})
		defer x.Close(ctx)
		defer y.Close(ctx)
		t, u := begin(x), begin(y)
		out := m{"first_read": first(s.runIn(in(t), "get_k", m{"i": 1})), "second_read": first(s.runIn(in(u), "get_k", m{"i": 2}))}
		out["first_write"] = outcome(done(in(t), s.q("set_n"), m{"i": 2, "k": 1}))
		out["second_write"] = outcome(done(in(u), s.q("set_n"), m{"i": 1, "k": 1}))
		out["first_commit"], out["second_commit"] = outcome(t.Commit(ctx)), outcome(u.Commit(ctx))
		return out
	},

	// Managed transactions

	"retry.managed": func(s *suite) any {
		s.numbers(2)
		attempts := make(chan int, 100)
		var gate sync.WaitGroup
		gate.Add(2)
		work := func(a, b int, wait time.Duration) func() error {
			return func() error {
				again := false
				return inSession(s, func(x neo4j.Session) error {
					_, err := x.ExecuteWrite(ctx, managed(func(t neo4j.ManagedTransaction) error {
						attempts <- a
						if err := done(inManaged(t), s.q("set_n"), m{"i": a, "k": a}); err != nil {
							return err
						}
						if !again {
							again = true
							gate.Done()
							gate.Wait()
							time.Sleep(wait)
						}
						return done(inManaged(t), s.q("set_n"), m{"i": b, "k": a})
					}))
					return err
				})
			}
		}
		out := together(work(1, 2, 0), work(2, 1, half))
		return m{"outcomes": out, "attempts": len(attempts), "same_winner": reflect.DeepEqual(s.k(1), s.k(2))}
	},
	"retry.client_error": func(s *suite) any {
		n := 0
		_, err := s.session(conf{}).ExecuteWrite(ctx, managed(func(t neo4j.ManagedTransaction) error {
			n++
			return done(inManaged(t), s.q("syntax_error"), nil)
		}))
		return m{"attempts": n, "failed": err != nil}
	},
	"retry.unmanaged_error": func(s *suite) any {
		n := 0
		_, _ = s.session(conf{}).ExecuteWrite(ctx, managed(func(t neo4j.ManagedTransaction) error {
			n++
			must(0, done(inManaged(t), s.q("insert_n"), m{"i": 1}))
			return errors.New("the application's own error")
		}))
		return m{"attempts": n, "stored": s.count()}
	},

	// The other phases

	"noauth.none":  func(s *suite) any { return login(s, neo4j.NoAuth(), "bolt") },
	"noauth.basic": func(s *suite) any { return login(s, neo4j.BasicAuth("anyone", "anything", ""), "bolt") },
	"generated.values": func(s *suite) any {
		return inSession(s, func(x neo4j.Session) any {
			out, changed := []any{}, []int{}
			for i, v := range s.inputs.GeneratedValues {
				sent := toDriver(v)
				rows, err := raw(auto(x), s.q("echo"), m{"v": sent})
				var got any
				if err != nil {
					got = failure(err)
				} else {
					got = s.n.value(rows[0][0])
				}
				out = append(out, got)
				if !reflect.DeepEqual(got, newNorm().value(sent)) {
					changed = append(changed, i)
				}
			}
			return m{"values": out, "changed": changed}
		})
	},
	"generated.graph": func(s *suite) any {
		return inSession(s, func(x neo4j.Session) any {
			for _, key := range []string{"nodes", "edges"} {
				rows := []any{}
				for _, r := range s.inputs.GeneratedGraph[key] {
					row := m{}
					for k, v := range r {
						row[k] = toDriver(v)
					}
					rows = append(rows, row)
				}
				must(0, done(auto(x), s.q("generated_"+key), m{"rows": rows}))
			}
			return m{"nodes": s.runIn(auto(x), "generated_read_nodes", nil), "edges": s.runIn(auto(x), "generated_read_edges", nil),
				"degree": s.runIn(auto(x), "generated_read_degree", nil)}
		})
	},
}
