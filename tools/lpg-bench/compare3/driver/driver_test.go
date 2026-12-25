package main

import (
	"context"
	"encoding/json"
	"math"
	"net"
	"strings"
	"testing"
	"time"

	"github.com/neo4j/neo4j-go-driver/v6/neo4j"
)

// The vectors of `examples/compare3_inprocess.rs`, tests, "vectors": both
// programs must give these texts.
func TestCanonicalText(t *testing.T) {
	zone := time.FixedZone("", 7200)
	for _, c := range []struct {
		value any
		want  string
	}{
		{nil, "n"},
		{true, "T"},
		{int64(-7), "i-7"},
		{5.0, "i5"},
		{4.99999999999, "i5"},
		{0.1 + 0.2, "f3.00000000e-1"},
		{-1234567.891, "f-1.23456789e6"},
		{math.Copysign(0, -1), "i0"},
		{math.NaN(), "fNaN"},
		{"é|\n", "s4:é|\n"},
		{neo4j.Date(time.Date(2012, 1, 2, 0, 0, 0, 0, time.UTC)), "d2012-01-02"},
		{time.Date(2012, 1, 2, 3, 0, 0, 5, zone), "t1325466000000000005"},
		{neo4j.LocalDateTime(time.Date(2012, 1, 2, 1, 0, 0, 5, time.Local)), "l1325466000000000005"},
		{[]any{int64(1), nil, []any{"a"}}, "[i1,n,[s1:a]]"},
		{map[string]any{"b": int64(2), "a": false}, "{s1:a=F,s1:b=i2}"},
	} {
		var b strings.Builder
		if err := canon(&b, c.value); err != nil || b.String() != c.want {
			t.Errorf("%v: %q, %v; want %q", c.value, b.String(), err, c.want)
		}
	}
	if got := digest("i1"); got != "088095319aab1be95aa0733055ab2d8f" {
		t.Errorf("digest of i1: %s", got)
	}
	var b strings.Builder
	if canon(&b, neo4j.Node{}) == nil {
		t.Error("a node must be refused")
	}
}

func TestCanonicalRows(t *testing.T) {
	q := &query{Columns: []string{"b", "a"}, Sets: []string{"a"}}
	rows := [][]any{
		{[]any{"y", nil, "x", []any{nil, nil}}, int64(2), "ignored"},
		{[]any{}, int64(1), "ignored"},
	}
	text, err := canonRows(q, []string{"a", "b", "c"}, rows)
	if want := "i1|[]\ni2|[s1:x,s1:y]"; err != nil || text != want {
		t.Errorf("unordered rows: %q, %v; want %q", text, err, want)
	}
	q.Ordered = true
	text, _ = canonRows(q, []string{"a", "b", "c"}, rows)
	if want := "i2|[s1:x,s1:y]\ni1|[]"; text != want {
		t.Errorf("ordered rows: %q; want %q", text, want)
	}
	if _, err := canonRows(q, []string{"a"}, nil); err == nil {
		t.Error("a missing column must be an error")
	}
	// The first columns by position.
	q = &query{Ordered: true, First: 2}
	row := [][]any{{int64(1), "x", int64(3)}}
	if text, err = canonRows(q, []string{"a", "b", "c"}, row); err != nil || text != "i1|s1:x" {
		t.Errorf("first columns: %q, %v", text, err)
	}
	if _, err := canonRows(q, []string{"a"}, nil); err == nil {
		t.Error("fewer columns than are compared must be an error")
	}
}

func TestParameters(t *testing.T) {
	got, err := parameters(json.RawMessage(
		`{"i":9007199254740993,"f":{"$float":2},"d":{"$date":"2012-01-02"},"t":{"$datetime":"2012-01-02T01:00:00.5+00:00"},"l":[1,[2]],"m":{"k":1}}`))
	if err != nil {
		t.Fatal(err)
	}
	var b strings.Builder
	if err := canon(&b, got); err != nil {
		t.Fatal(err)
	}
	want := "{s1:d=d2012-01-02,s1:f=i2,s1:i=i9007199254740993,s1:l=[i1,[i2]],s1:m={s1:k=i1},s1:t=t1325466000500000000}"
	if b.String() != want {
		t.Errorf("%s; want %s", b.String(), want)
	}
	if _, isFloat := got["f"].(float64); !isFloat {
		t.Errorf("$float gave a %T", got["f"])
	}
	if _, err := parameters(json.RawMessage(`{"f":1.5}`)); err == nil {
		t.Error("a bare fraction must be refused")
	}
}

// The official driver reads the canned answers: over a fetch size, in an
// explicit transaction and with a statement the null server does not know.
func TestNullServer(t *testing.T) {
	l, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer l.Close()
	go func() {
		for {
			c, err := l.Accept()
			if err != nil {
				return
			}
			go func() { defer c.Close(); _ = serveNull(c, 10) }()
		}
	}()
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()
	d, err := neo4j.NewDriver("bolt://"+l.Addr().String(), neo4j.BasicAuth("u", "p", ""))
	if err != nil {
		t.Fatal(err)
	}
	defer d.Close(ctx)
	s := d.NewSession(ctx, neo4j.SessionConfig{DatabaseName: "null", FetchSize: 10})
	defer s.Close(ctx)
	result, err := s.Run(ctx, "null 25 3", nil)
	if err != nil {
		t.Fatal(err)
	}
	columns, rows, err := collect(ctx, result)
	if err != nil || len(columns) != 3 || len(rows) != 25 {
		t.Fatalf("%d columns, %d rows, %v", len(columns), len(rows), err)
	}
	if rows[24][0] != int64(1<<40) || rows[24][1] != strings.Repeat("x", 16) {
		t.Errorf("the last row is %v", rows[24])
	}
	tx, err := s.BeginTransaction(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if result, err = tx.Run(ctx, "null 0 1", nil); err != nil {
		t.Fatal(err)
	}
	if _, err := result.Consume(ctx); err != nil {
		t.Fatal(err)
	}
	if err := tx.Commit(ctx); err != nil {
		t.Fatal(err)
	}
}
