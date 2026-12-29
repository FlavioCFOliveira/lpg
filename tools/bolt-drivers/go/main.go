// The scenarios of ../scenarios.json with the official Go driver.
//
//	bolt-drivers -address host:port -user u -password p -dialect cypher|gql|memgraph
//	  -database name -inputs inputs.json -phase auth|noauth|generated -out file -home ..
package main

import (
	"bytes"
	"context"
	"encoding/json"
	"flag"
	"fmt"
	"os"
	"path/filepath"
	"runtime/debug"
	"sort"
	"strings"
	"time"

	"github.com/neo4j/neo4j-go-driver/v6/neo4j"
	"github.com/neo4j/neo4j-go-driver/v6/neo4j/config"
)

var ctx = context.Background()

type suite struct {
	address, user, password, dialect, database string
	queries                                    map[string]map[string]*string
	inputs                                     struct {
		Values          m     `json:"values"`
		GeneratedValues []any `json:"generated_values"`
		GeneratedGraph  map[string][]m
	}
	auth neo4j.AuthToken
	d    neo4j.Driver
	n    *norm
	// trace prints the stack of a broken scenario.
	trace bool
}

// notInDialect is panicked when the dialect has no text for a statement.
type notInDialect struct{ why string }

func (s *suite) driver(scheme string, auth neo4j.AuthToken, more ...func(*config.Config)) neo4j.Driver {
	more = append(more, func(c *config.Config) { c.MaxTransactionRetryTime = 20 * time.Second })
	return must(neo4j.NewDriver(scheme+"://"+s.address, auth, more...))
}

func onePooled(c *config.Config) { c.MaxConnectionPoolSize = 1 }

func (s *suite) q(key string) string {
	e, ok := s.queries[key]
	if !ok {
		panic("no statement " + key)
	}
	text, ok := e[s.dialect]
	if !ok {
		text = e["text"]
	}
	if text == nil {
		panic(notInDialect{*e["why"]})
	}
	return *text
}

func (s *suite) session(c neo4j.SessionConfig) neo4j.Session { return s.d.NewSession(ctx, c) }

func with[T any](x neo4j.Session, f func(neo4j.Session) T) T {
	defer x.Close(ctx)
	return f(x)
}

func inSession[T any](s *suite, f func(neo4j.Session) T) T {
	return with(s.session(neo4j.SessionConfig{}), f)
}

// runner is a session or a transaction.
type runner func(text string, params m) (neo4j.Result, error)

func auto(x neo4j.Session, c ...func(*neo4j.TransactionConfig)) runner {
	return func(text string, p m) (neo4j.Result, error) { return x.Run(ctx, text, p, c...) }
}

func in(t neo4j.ExplicitTransaction) runner {
	return func(text string, p m) (neo4j.Result, error) { return t.Run(ctx, text, p) }
}

// raw gives the rows of a statement as the driver gives them.
func raw(r runner, text string, p m) ([][]any, error) {
	res, err := r(text, p)
	if err != nil {
		return nil, err
	}
	records, err := res.Collect(ctx)
	if err != nil {
		return nil, err
	}
	rows := make([][]any, len(records))
	for i, rec := range records {
		rows[i] = rec.Values
	}
	return rows, nil
}

func done(r runner, text string, p m) error {
	_, err := finish(r, text, p)
	return err
}

func finish(r runner, text string, p m) (neo4j.ResultSummary, error) {
	res, err := r(text, p)
	if err != nil {
		return nil, err
	}
	return res.Consume(ctx)
}

func (s *suite) rows(r runner, key string, p m) (any, error) {
	rows, err := raw(r, s.q(key), p)
	if err != nil {
		return nil, err
	}
	out := make([]any, len(rows))
	for i, row := range rows {
		out[i] = s.n.list(row)
	}
	return out, nil
}

// run runs one statement to its end in a session of its own.
func (s *suite) run(key string, p m) any { return must(s.try(key, p)) }

func (s *suite) try(key string, p m) (any, error) {
	x := s.session(neo4j.SessionConfig{})
	defer x.Close(ctx)
	return s.rows(auto(x), key, p)
}

// wipe empties the graph. A transaction that an earlier scenario left running
// may hold its locks: it gets 30 s to end.
func (s *suite) wipe() {
	for until := time.Now().Add(30 * time.Second); ; time.Sleep(200 * time.Millisecond) {
		_, err := s.try("wipe", nil)
		if err == nil {
			return
		}
		if !neo4j.IsRetryable(err) || time.Now().After(until) {
			panic(err)
		}
	}
}

func (s *suite) runIn(r runner, key string, p m) any { return must(s.rows(r, key, p)) }

func first(rows any) any { return rows.([]any)[0].([]any)[0] }

func (s *suite) k(i int) any { return first(s.run("get_k", m{"i": i})) }

func (s *suite) count() any { return countOf(auto(s.session(neo4j.SessionConfig{})), s) }

func countOf(r runner, s *suite) any { return must(raw(r, s.q("count_n"), nil))[0][0] }

func numbers(from, n int) []any {
	out := make([]any, n)
	for i := range out {
		out[i] = from + i
	}
	return out
}

func (s *suite) numbers(n int) { s.run("insert_many", m{"l": numbers(1, n)}) }

// attempt gives the value, or the normal form of the error.
func attempt[T any](v T, err error) any {
	if err != nil {
		return failure(err)
	}
	return v
}

func outcome(err error) any {
	if err != nil {
		return failure(err)
	}
	return "ok"
}

func merge(into any, more m) m {
	for k, v := range more {
		into.(m)[k] = v
	}
	return into.(m)
}

func (s *suite) one(name string, f func(*suite) any, broken *int) (result any) {
	defer func() {
		switch e := recover().(type) {
		case nil:
		case notInDialect:
			result = m{"not_in_dialect": e.why}
		default:
			fmt.Fprintf(os.Stderr, "go: %s is broken: %.200v\n", name, e)
			if s.trace {
				debug.PrintStack()
			}
			*broken++
			result = m{"broken": scrub(fmt.Sprint(e))}
		}
	}()
	s.n = newNorm()
	if !strings.HasPrefix(name, "noauth.") {
		s.wipe()
	}
	return f(s)
}

func read(path string, into any) {
	d := json.NewDecoder(bytes.NewReader(must(os.ReadFile(path))))
	d.UseNumber()
	if err := d.Decode(into); err != nil {
		panic(fmt.Errorf("%s: %w", path, err))
	}
}

func main() {
	s := &suite{}
	flag.StringVar(&s.address, "address", "", "host:port")
	flag.StringVar(&s.user, "user", "", "")
	flag.StringVar(&s.password, "password", "", "")
	flag.StringVar(&s.dialect, "dialect", "", "")
	flag.StringVar(&s.database, "database", "", "")
	inputs := flag.String("inputs", "", "the file of generate.py")
	phase := flag.String("phase", "auth", "")
	out := flag.String("out", "", "")
	home := flag.String("home", "..", "the directory of scenarios.json")
	only := flag.String("only", "", "a prefix of the identifiers, for development")
	flag.Parse()
	s.trace = *only != ""

	var q struct{ Queries map[string]map[string]*string }
	read(filepath.Join(*home, "queries.json"), &q)
	s.queries = q.Queries
	var given struct {
		Values m              `json:"values"`
		Vs     []any          `json:"generated_values"`
		Graph  map[string][]m `json:"generated_graph"`
	}
	read(*inputs, &given)
	s.inputs.Values, s.inputs.GeneratedValues, s.inputs.GeneratedGraph = given.Values, given.Vs, given.Graph
	var catalogue struct {
		Scenarios   map[string]any
		NotPossible map[string]map[string]string `json:"not_possible"`
	}
	read(filepath.Join(*home, "scenarios.json"), &catalogue)

	var differ []string
	for k := range catalogue.Scenarios {
		if scenarios[k] == nil {
			differ = append(differ, k)
		}
	}
	for k := range scenarios {
		if catalogue.Scenarios[k] == nil {
			differ = append(differ, k)
		}
	}
	if differ != nil {
		fmt.Fprintln(os.Stderr, "go suite and scenarios.json differ:", differ)
		os.Exit(1)
	}
	for name, v := range s.inputs.Values {
		scenarios["value.param."+name] = valueParam(v)
	}

	s.auth = neo4j.BasicAuth(s.user, s.password, "")
	if *phase == "noauth" {
		s.auth = neo4j.NoAuth()
	}
	s.d = s.driver("bolt", s.auth)
	names := make([]string, 0, len(scenarios))
	for k := range scenarios {
		names = append(names, k)
	}
	sort.Strings(names)
	results, broken := m{}, 0
	for _, name := range names {
		of := "auth"
		if e, ok := catalogue.Scenarios[name].(m); ok {
			of = e["phase"].(string)
		}
		if of != *phase || !strings.HasPrefix(name, *only) {
			continue
		}
		if why := catalogue.NotPossible[name]["go"]; why != "" {
			results[name] = m{"not_possible": why}
			continue
		}
		at := time.Now()
		results[name] = s.one(name, scenarios[name], &broken)
		if took := time.Since(at); took > 5*time.Second {
			fmt.Fprintf(os.Stderr, "go: %s took %.1f s\n", name, took.Seconds())
		}
	}
	if *phase != "noauth" {
		s.wipe()
	}
	s.d.Close(ctx)
	var b bytes.Buffer
	e := json.NewEncoder(&b)
	e.SetEscapeHTML(false)
	e.SetIndent("", " ")
	if err := e.Encode(results); err != nil {
		panic(err)
	}
	if err := os.WriteFile(*out, b.Bytes(), 0o644); err != nil {
		panic(err)
	}
	version := "unknown"
	if info, ok := debug.ReadBuildInfo(); ok {
		for _, d := range info.Deps {
			if strings.HasPrefix(d.Path, "github.com/neo4j/") {
				version = d.Version
			}
		}
	}
	fmt.Printf("go %s: %d scenarios of phase %s, %d broken\n", version, len(results), *phase, broken)
}
