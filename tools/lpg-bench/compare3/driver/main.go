// Command compare3-driver is the client of the three-database comparison
// (TS-30 Benchmark framework, Comparison with other databases; rmp #516).
//
//	compare3-driver run JOB SAMPLES
//	compare3-driver null-server FETCH
//
// `run` executes the job file JOB against one server through the official
// Neo4j Go driver and appends one JSON line per operation to SAMPLES. It
// knows no workload and no dialect: `lpg-bench external` writes the
// statements, the parameters and the order. Before each phase it prints
// `{"event":"ready",...}` and waits for a line on standard input, so that the
// harness reads the counters of the server at both ends of the phase; after
// the phase it prints `{"event":"done",...}` with its own CPU time.
//
// `null-server` answers the Bolt messages that the driver sends with canned
// records (null.go): what the driver itself costs.
package main

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"runtime"
	"sync"
	"syscall"
	"time"

	"github.com/neo4j/neo4j-go-driver/v6/neo4j"
	"github.com/neo4j/neo4j-go-driver/v6/neo4j/config"
)

type query struct {
	Name    string   `json:"name"`
	Columns []string `json:"columns"`
	Ordered bool     `json:"ordered"`
	First   int      `json:"first"`
	Sets    []string `json:"sets"`
}

type step struct {
	Statement int             `json:"s"`
	Raw       json.RawMessage `json:"p"`
	params    map[string]any
}

type operation struct {
	Query int `json:"q"`
	// "read" and "write": one autocommit statement; "tx": every step in one
	// explicit transaction; "batch": every step in its own.
	Mode  string `json:"mode"`
	Steps []step `json:"steps"`
	// The nodes and edges that a "tx" operation must create.
	Nodes int64 `json:"nodes"`
	Edges int64 `json:"edges"`
}

type phase struct {
	Name string `json:"name"`
	// Compare results: hash them after the clock has stopped.
	Digest bool `json:"digest"`
	// The operations of each connection, in order.
	Lanes [][]int `json:"lanes"`
}

type job struct {
	Address    string      `json:"address"`
	User       string      `json:"user"`
	Password   string      `json:"password"`
	Database   string      `json:"database"`
	TimeoutMS  int64       `json:"timeout_ms"`
	FetchSize  int         `json:"fetch_size"`
	Queries    []query     `json:"queries"`
	Statements []string    `json:"statements"`
	Ops        []operation `json:"ops"`
	Phases     []phase     `json:"phases"`
}

// sample is one executed operation.
type sample struct {
	Phase   string `json:"phase"`
	Lane    int    `json:"lane"`
	Op      int    `json:"op"`
	NS      int64  `json:"ns"`
	Rows    int    `json:"rows"`
	Outcome string `json:"outcome"`
	// Of a "tx" or a "batch": created less deleted, also when it failed.
	Nodes  int64  `json:"nodes,omitempty"`
	Edges  int64  `json:"edges,omitempty"`
	Digest string `json:"digest,omitempty"`
	// The start of the canonical text, to show a difference.
	Text  string `json:"text,omitempty"`
	Error string `json:"error,omitempty"`
}

const (
	outcomeOK     = "ok"
	outcomeFailed = "failed"
	outcomeWrong  = "wrong"
	// The operation failed in an earlier phase, so it is not timed again.
	outcomeSkipped = "skipped"

	textLimit = 2000
)

func main() {
	var err error
	switch {
	case len(os.Args) == 4 && os.Args[1] == "run":
		err = run(os.Args[2], os.Args[3])
	case len(os.Args) == 3 && os.Args[1] == "null-server":
		err = nullServer(os.Args[2])
	default:
		err = errors.New("usage: compare3-driver run JOB SAMPLES | null-server FETCH")
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, "compare3-driver:", err)
		os.Exit(1)
	}
}

func readJob(path string) (*job, error) {
	text, err := os.ReadFile(path)
	if err != nil {
		return nil, err
	}
	var j job
	if err := json.Unmarshal(text, &j); err != nil {
		return nil, fmt.Errorf("%s: %w", path, err)
	}
	for i := range j.Ops {
		for k := range j.Ops[i].Steps {
			s := &j.Ops[i].Steps[k]
			if s.Statement < 0 || s.Statement >= len(j.Statements) {
				return nil, fmt.Errorf("%s: operation %d: no statement %d", path, i, s.Statement)
			}
			if s.params, err = parameters(s.Raw); err != nil {
				return nil, fmt.Errorf("%s: operation %d: %w", path, i, err)
			}
			s.Raw = nil
		}
	}
	for _, p := range j.Phases {
		for _, lane := range p.Lanes {
			for _, i := range lane {
				if i < 0 || i >= len(j.Ops) || len(j.Ops[i].Steps) == 0 {
					return nil, fmt.Errorf("%s: phase %s: no operation %d, or no step in it", path, p.Name, i)
				}
			}
		}
	}
	return &j, nil
}

// parameters decodes a parameter object. JSON has one number type, so a
// float, a date and a date-time are `{"$float":x}`, `{"$date":"…"}` and
// `{"$datetime":"…"}` (RFC 3339).
func parameters(raw json.RawMessage) (map[string]any, error) {
	d := json.NewDecoder(bytes.NewReader(raw))
	d.UseNumber()
	var m map[string]any
	if err := d.Decode(&m); err != nil {
		return nil, err
	}
	for k, v := range m {
		p, err := parameter(v)
		if err != nil {
			return nil, fmt.Errorf("parameter %s: %w", k, err)
		}
		m[k] = p
	}
	return m, nil
}

func parameter(v any) (any, error) {
	switch x := v.(type) {
	case json.Number:
		return x.Int64()
	case []any:
		for i, e := range x {
			p, err := parameter(e)
			if err != nil {
				return nil, err
			}
			x[i] = p
		}
		return x, nil
	case map[string]any:
		if len(x) == 1 {
			for k, e := range x {
				switch k {
				case "$float":
					if n, ok := e.(json.Number); ok {
						return n.Float64()
					}
				case "$date":
					if s, ok := e.(string); ok {
						t, err := time.Parse("2006-01-02", s)
						return neo4j.Date(t), err
					}
				case "$datetime":
					if s, ok := e.(string); ok {
						return time.Parse(time.RFC3339Nano, s)
					}
				}
			}
		}
		for k, e := range x {
			p, err := parameter(e)
			if err != nil {
				return nil, err
			}
			x[k] = p
		}
		return x, nil
	default:
		return v, nil
	}
}

type runner struct {
	job    *job
	driver neo4j.Driver
	// Rows of each operation in the phase that compared results, and the
	// operations that were not right there; written between phases only,
	// except by the lane that ran the operation.
	rows []int
	bad  []bool
}

func run(jobPath, samplesPath string) error {
	j, err := readJob(jobPath)
	if err != nil {
		return err
	}
	out, err := os.OpenFile(samplesPath, os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0o644)
	if err != nil {
		return err
	}
	defer out.Close()
	lanes := 1
	for _, p := range j.Phases {
		lanes = max(lanes, len(p.Lanes))
	}
	driver, err := neo4j.NewDriver("bolt://"+j.Address, neo4j.BasicAuth(j.User, j.Password, ""),
		func(c *config.Config) {
			c.MaxConnectionPoolSize = lanes
			c.TelemetryDisabled = true
			c.UserAgent = "lpg-compare3/1"
		})
	if err != nil {
		return err
	}
	ctx := context.Background()
	defer driver.Close(ctx)
	r := &runner{job: j, driver: driver, rows: make([]int, len(j.Ops)), bad: make([]bool, len(j.Ops))}
	for i := range r.rows {
		r.rows[i] = -1
	}
	info, err := driver.GetServerInfo(ctx)
	if err != nil {
		return fmt.Errorf("connect to %s: %w", j.Address, err)
	}
	version := info.ProtocolVersion()
	emit(map[string]any{
		"event": "connected", "agent": info.Agent(),
		"protocol": fmt.Sprintf("%d.%d", version.Major, version.Minor),
		"go":       runtime.Version(), "driver": "neo4j-go-driver v6.4.0",
	})
	stdin := bufio.NewReader(os.Stdin)
	for _, p := range j.Phases {
		// The garbage of the last phase is not this one's.
		runtime.GC()
		emit(map[string]any{"event": "ready", "phase": p.Name})
		if _, err := stdin.ReadString('\n'); err != nil {
			return fmt.Errorf("the harness did not start phase %s: %w", p.Name, err)
		}
		if err := r.phase(ctx, &p, out); err != nil {
			return err
		}
	}
	return nil
}

func emit(v map[string]any) {
	line, err := json.Marshal(v)
	if err != nil {
		panic(err) // maps of strings and numbers always encode
	}
	fmt.Println(string(line))
}

// cpu is the CPU time of this process in microseconds, and its largest
// resident set in KiB.
func cpu() (user, system, rss int64) {
	var u syscall.Rusage
	if err := syscall.Getrusage(syscall.RUSAGE_SELF, &u); err != nil {
		return -1, -1, -1
	}
	return u.Utime.Sec*1e6 + u.Utime.Usec, u.Stime.Sec*1e6 + u.Stime.Usec, u.Maxrss
}

func (r *runner) phase(ctx context.Context, p *phase, out *os.File) error {
	samples := make([][]sample, len(p.Lanes))
	lanes := make([]*lane, len(p.Lanes))
	for i, ops := range p.Lanes {
		samples[i] = make([]sample, 0, len(ops))
		lanes[i] = r.lane(ctx)
		// Opening the connection is not part of the first operation.
		if err := lanes[i].open(ctx); err != nil {
			return fmt.Errorf("phase %s: open connection %d: %w", p.Name, i, err)
		}
	}
	user, system, _ := cpu()
	start := time.Now()
	var wg sync.WaitGroup
	for i, ops := range p.Lanes {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for _, op := range ops {
				s := r.operation(ctx, lanes[i], p, op)
				s.Lane = i
				samples[i] = append(samples[i], s)
			}
		}()
	}
	wg.Wait()
	elapsed := time.Since(start)
	user2, system2, rss := cpu()
	for _, l := range lanes {
		l.close(ctx)
	}
	w := bufio.NewWriter(out)
	enc := json.NewEncoder(w)
	for _, lane := range samples {
		for _, s := range lane {
			if err := enc.Encode(s); err != nil {
				return err
			}
			if p.Digest && s.Outcome != outcomeOK {
				r.bad[s.Op] = true
			}
		}
	}
	if err := w.Flush(); err != nil {
		return err
	}
	emit(map[string]any{
		"event": "done", "phase": p.Name, "elapsed_ns": elapsed.Nanoseconds(),
		"client_user_us": user2 - user, "client_system_us": system2 - system,
		"client_max_rss_kib": rss,
	})
	return nil
}

// lane is one closed loop: one connection at a time from the pool. A session
// per access mode, because Neo4j refuses a write in a session for reading.
type lane struct {
	read, write neo4j.Session
	timeout     func(*neo4j.TransactionConfig)
}

func (r *runner) lane(ctx context.Context) *lane {
	session := func(mode neo4j.AccessMode) neo4j.Session {
		return r.driver.NewSession(ctx, neo4j.SessionConfig{
			DatabaseName: r.job.Database, AccessMode: mode, FetchSize: r.job.FetchSize,
		})
	}
	l := &lane{read: session(neo4j.AccessModeRead), write: session(neo4j.AccessModeWrite)}
	if r.job.TimeoutMS > 0 {
		l.timeout = neo4j.WithTxTimeout(time.Duration(r.job.TimeoutMS) * time.Millisecond)
	} else {
		l.timeout = func(*neo4j.TransactionConfig) {}
	}
	return l
}

// open makes the connection of the lane: an empty transaction, which works
// on every server and runs no statement.
func (l *lane) open(ctx context.Context) error {
	tx, err := l.read.BeginTransaction(ctx)
	if err != nil {
		return err
	}
	return tx.Rollback(ctx)
}

func (l *lane) close(ctx context.Context) {
	_ = l.read.Close(ctx)
	_ = l.write.Close(ctx)
}

func (r *runner) operation(ctx context.Context, l *lane, p *phase, index int) sample {
	op := &r.job.Ops[index]
	s := sample{Phase: p.Name, Op: index, Outcome: outcomeOK}
	if r.bad[index] {
		s.Outcome = outcomeSkipped
		return s
	}
	fail := func(outcome string, err error) sample {
		s.Outcome, s.Error = outcome, err.Error()
		return s
	}
	// The clock covers the request, the server and the reading of every
	// record: from the call to the end of the result.
	start := time.Now()
	var columns []string
	var rows [][]any
	var nodes, edges int64
	var err error
	switch op.Mode {
	case "tx":
		nodes, edges, err = r.transaction(ctx, l, op)
	case "batch":
		nodes, edges, err = r.batch(ctx, l, op)
	default:
		session := l.read
		if op.Mode == "write" {
			session = l.write
		}
		st := &op.Steps[0]
		var result neo4j.Result
		result, err = session.Run(ctx, r.job.Statements[st.Statement], st.params, l.timeout)
		if err == nil {
			columns, rows, err = collect(ctx, result)
		}
	}
	s.NS = time.Since(start).Nanoseconds()
	s.Nodes, s.Edges = nodes, edges
	if err != nil {
		return fail(outcomeFailed, err)
	}
	s.Rows = len(rows)
	if op.Mode == "batch" {
		return s
	}
	if op.Mode == "tx" {
		if nodes != op.Nodes || edges != op.Edges {
			return fail(outcomeWrong, fmt.Errorf("created %d nodes and %d edges, expected %d and %d",
				nodes, edges, op.Nodes, op.Edges))
		}
		return s
	}
	if p.Digest {
		text, err := canonRows(&r.job.Queries[op.Query], columns, rows)
		if err != nil {
			return fail(outcomeFailed, err)
		}
		s.Digest = digest(text)
		s.Text = text
		if len(s.Text) > textLimit {
			s.Text = s.Text[:textLimit]
		}
		r.rows[index] = s.Rows
	} else if want := r.rows[index]; want >= 0 && want != s.Rows {
		return fail(outcomeWrong, fmt.Errorf("%d rows, %d when its result was compared", s.Rows, want))
	}
	return s
}

func collect(ctx context.Context, result neo4j.Result) ([]string, [][]any, error) {
	columns, err := result.Keys()
	if err != nil {
		return nil, nil, err
	}
	var rows [][]any
	for result.Next(ctx) {
		rows = append(rows, result.Record().Values)
	}
	if err := result.Err(); err != nil {
		return nil, nil, err
	}
	_, err = result.Consume(ctx)
	return columns, rows, err
}

// transaction runs the steps of `op` in one explicit transaction and returns
// the nodes and edges they created less those they deleted.
func (r *runner) transaction(ctx context.Context, l *lane, op *operation) (nodes, edges int64, err error) {
	tx, err := l.write.BeginTransaction(ctx, l.timeout)
	if err != nil {
		return 0, 0, err
	}
	// After a commit this does nothing.
	defer tx.Close(ctx)
	for i := range op.Steps {
		st := &op.Steps[i]
		result, err := tx.Run(ctx, r.job.Statements[st.Statement], st.params)
		if err != nil {
			return 0, 0, err
		}
		summary, err := result.Consume(ctx)
		if err != nil {
			return 0, 0, err
		}
		n, e := changed(summary)
		nodes, edges = nodes+n, edges+e
	}
	if err := tx.Commit(ctx); err != nil {
		return 0, 0, err
	}
	return nodes, edges, nil
}

// batch runs the steps of `op` in one transaction each and returns the nodes
// and edges they created less those they deleted; with an error, those of the
// steps before it.
func (r *runner) batch(ctx context.Context, l *lane, op *operation) (nodes, edges int64, err error) {
	for i := range op.Steps {
		st := &op.Steps[i]
		result, err := l.write.Run(ctx, r.job.Statements[st.Statement], st.params, l.timeout)
		if err != nil {
			return nodes, edges, fmt.Errorf("step %d: %w", i, err)
		}
		summary, err := result.Consume(ctx)
		if err != nil {
			return nodes, edges, fmt.Errorf("step %d: %w", i, err)
		}
		n, e := changed(summary)
		nodes, edges = nodes+n, edges+e
	}
	return nodes, edges, nil
}

func changed(summary neo4j.ResultSummary) (nodes, edges int64) {
	c := summary.Counters()
	return int64(c.NodesCreated() - c.NodesDeleted()),
		int64(c.RelationshipsCreated() - c.RelationshipsDeleted())
}
