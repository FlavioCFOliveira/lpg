package main

import (
	"fmt"
	"hash/fnv"
	"math"
	"math/big"
	"sort"
	"strconv"
	"strings"
	"time"

	"github.com/neo4j/neo4j-go-driver/v6/neo4j"
)

// The canonical text of a result, the same as `examples/compare3_inprocess.rs`
// writes: two databases gave the same result when the texts are equal.
//
//   - null `n`; booleans `T` and `F`; integers `i<decimal>`;
//   - floats rounded to 9 significant digits: an integral one below 1e15 as
//     the integer, another as `f<mantissa>e<exponent>`. The databases add
//     floats in different orders, so their last digits differ;
//   - strings `s<bytes>:<text>`; dates `d<yyyy-mm-dd>`;
//   - zoned date-times `t<nanoseconds since the epoch>`, local ones `l<the
//     same, read as UTC>`;
//   - lists `[a,b]`; maps `{key=value,...}` with the keys as strings, sorted.
//
// Anything else (a node, a duration, a point) is an error: no compared
// statement returns one.
func canon(b *strings.Builder, v any) error {
	switch x := v.(type) {
	case nil:
		b.WriteByte('n')
	case bool:
		if x {
			b.WriteByte('T')
		} else {
			b.WriteByte('F')
		}
	case int64:
		b.WriteByte('i')
		b.WriteString(strconv.FormatInt(x, 10))
	case float64:
		b.WriteString(canonFloat(x))
	case string:
		canonString(b, x)
	case neo4j.Date:
		b.WriteByte('d')
		b.WriteString(x.Time().Format("2006-01-02"))
	case time.Time:
		b.WriteByte('t')
		b.WriteString(nanos(x))
	case neo4j.LocalDateTime:
		t := x.Time()
		b.WriteByte('l')
		b.WriteString(nanos(time.Date(t.Year(), t.Month(), t.Day(), t.Hour(), t.Minute(), t.Second(), t.Nanosecond(), time.UTC)))
	case []any:
		b.WriteByte('[')
		for i, e := range x {
			if i > 0 {
				b.WriteByte(',')
			}
			if err := canon(b, e); err != nil {
				return err
			}
		}
		b.WriteByte(']')
	case map[string]any:
		keys := make([]string, 0, len(x))
		for k := range x {
			keys = append(keys, k)
		}
		sort.Strings(keys)
		b.WriteByte('{')
		for i, k := range keys {
			if i > 0 {
				b.WriteByte(',')
			}
			canonString(b, k)
			b.WriteByte('=')
			if err := canon(b, x[k]); err != nil {
				return err
			}
		}
		b.WriteByte('}')
	default:
		return fmt.Errorf("a result holds a %T, which has no canonical text", v)
	}
	return nil
}

func canonString(b *strings.Builder, s string) {
	b.WriteByte('s')
	b.WriteString(strconv.Itoa(len(s)))
	b.WriteByte(':')
	b.WriteString(s)
}

func canonFloat(f float64) string {
	if math.IsNaN(f) {
		return "fNaN"
	}
	if math.IsInf(f, 0) {
		if f > 0 {
			return "f+Inf"
		}
		return "f-Inf"
	}
	text := strconv.FormatFloat(f, 'e', 8, 64)
	rounded, _ := strconv.ParseFloat(text, 64)
	if rounded == math.Trunc(rounded) && math.Abs(rounded) < 1e15 {
		return "i" + strconv.FormatInt(int64(rounded), 10)
	}
	mantissa, exponent, _ := strings.Cut(text, "e")
	e, _ := strconv.Atoi(exponent)
	return "f" + mantissa + "e" + strconv.Itoa(e)
}

// nanos is the exact count of nanoseconds since the epoch: time.UnixNano
// overflows outside 1678 to 2262.
func nanos(t time.Time) string {
	n := new(big.Int).Mul(big.NewInt(t.Unix()), big.NewInt(1_000_000_000))
	return n.Add(n, big.NewInt(int64(t.Nanosecond()))).String()
}

// canonRows is the canonical text of a result, one line per row. Of `q`:
// `columns` selects and orders the compared columns by name (when empty, the
// `first` ones by position, or all when that is 0), the lists of the columns `sets` have no order, and
// neither have the rows unless `ordered`.
func canonRows(q *query, columns []string, rows [][]any) (string, error) {
	at := func(name string) (int, error) {
		for i, c := range columns {
			if c == name {
				return i, nil
			}
		}
		return 0, fmt.Errorf("the result has no column %q but %v", name, columns)
	}
	var pick []int
	for _, name := range q.Columns {
		i, err := at(name)
		if err != nil {
			return "", err
		}
		pick = append(pick, i)
	}
	if pick == nil {
		n := len(columns)
		if q.First > n {
			return "", fmt.Errorf("the result has %d columns, %d are compared", n, q.First)
		}
		if q.First > 0 {
			n = q.First
		}
		for i := range n {
			pick = append(pick, i)
		}
	}
	sets := map[int]bool{}
	for _, name := range q.Sets {
		i, err := at(name)
		if err != nil {
			return "", err
		}
		sets[i] = true
	}
	lines := make([]string, 0, len(rows))
	for _, row := range rows {
		var b strings.Builder
		for n, i := range pick {
			if n > 0 {
				b.WriteByte('|')
			}
			v := row[i]
			if list, ok := v.([]any); ok && sets[i] {
				if err := canonSet(&b, list); err != nil {
					return "", err
				}
				continue
			}
			if err := canon(&b, v); err != nil {
				return "", err
			}
		}
		lines = append(lines, b.String())
	}
	if !q.Ordered {
		sort.Strings(lines)
	}
	return strings.Join(lines, "\n"), nil
}

// canonSet writes a list whose order has no meaning: its elements sorted,
// without the nulls and the lists of nulls that some databases collect for
// an optional match without a row.
func canonSet(b *strings.Builder, list []any) error {
	items := make([]string, 0, len(list))
	for _, e := range list {
		if onlyNulls(e) {
			continue
		}
		var t strings.Builder
		if err := canon(&t, e); err != nil {
			return err
		}
		items = append(items, t.String())
	}
	sort.Strings(items)
	b.WriteByte('[')
	b.WriteString(strings.Join(items, ","))
	b.WriteByte(']')
	return nil
}

func onlyNulls(v any) bool {
	list, ok := v.([]any)
	if !ok {
		return v == nil
	}
	for _, e := range list {
		if e != nil {
			return false
		}
	}
	return true
}

// digest is the 128-bit FNV-1a hash of the canonical text, in hexadecimal.
func digest(text string) string {
	h := fnv.New128a()
	_, _ = h.Write([]byte(text))
	return fmt.Sprintf("%032x", h.Sum(nil))
}
