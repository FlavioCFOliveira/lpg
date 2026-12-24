package main

import (
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"reflect"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"time"
	_ "time/tzdata"

	"github.com/neo4j/neo4j-go-driver/v6/neo4j"
	"github.com/neo4j/neo4j-go-driver/v6/neo4j/dbtype"
)

// Typed JSON (values.json) to driver values and back, and the normal form of
// errors and summaries. The rules are those of ../python/norm.py.

type m = map[string]any

func must[T any](v T, err error) T {
	if err != nil {
		panic(err)
	}
	return v
}

func num(v any) int64 { return must(v.(json.Number).Int64()) }

func toFloat(s string) float64 {
	return must(strconv.ParseFloat(s, 64))
}

// toDriver gives the driver's value of a typed JSON value.
func toDriver(v any) any {
	switch x := v.(type) {
	case []any:
		out := make([]any, len(x))
		for i, y := range x {
			out[i] = toDriver(y)
		}
		return out
	case m:
		for kind, y := range x {
			return typed(kind, y)
		}
	}
	return v
}

func clock(s string) string {
	if strings.Contains(s, "+") || strings.Contains(s, "-") {
		return "15:04:05-07:00"
	}
	return "15:04:05"
}

func typed(kind string, v any) any {
	switch kind {
	case "int":
		return must(strconv.ParseInt(v.(string), 10, 64))
	case "float":
		return toFloat(v.(string))
	case "bytes":
		return must(hex.DecodeString(v.(string)))
	case "map":
		out := m{}
		for k, y := range v.(m) {
			out[k] = toDriver(y)
		}
		return out
	case "date":
		return neo4j.DateOf(must(time.Parse("2006-01-02", v.(string))))
	case "local_time":
		return neo4j.LocalTimeOf(must(time.Parse("15:04:05", v.(string))))
	case "time":
		return neo4j.OffsetTimeOf(must(time.Parse("15:04:05-07:00", v.(string))))
	case "local_datetime":
		return neo4j.LocalDateTimeOf(must(time.Parse("2006-01-02T15:04:05", v.(string))))
	case "datetime":
		text, zone, named := strings.Cut(strings.TrimSuffix(v.(string), "]"), "[")
		t := must(time.Parse("2006-01-02T15:04:05-07:00", text))
		if named {
			return t.In(must(time.LoadLocation(zone)))
		}
		return t.In(time.FixedZone("Offset", offsetOf(t)))
	case "duration":
		d := v.([]any)
		return neo4j.DurationOf(num(d[0]), num(d[1]), num(d[2]), int(num(d[3])))
	case "point":
		p := v.([]any)
		srid := uint32(num(p[0]))
		x, y := toFloat(p[1].(string)), toFloat(p[2].(string))
		if len(p) == 3 {
			return dbtype.Point2D{X: x, Y: y, SpatialRefId: srid}
		}
		return dbtype.Point3D{X: x, Y: y, Z: toFloat(p[3].(string)), SpatialRefId: srid}
	case "vector":
		e := v.(m)["elements"].([]any)
		switch v.(m)["type"] {
		case "INTEGER8":
			return vector[int8](e)
		case "INTEGER16":
			return vector[int16](e)
		case "INTEGER32":
			return vector[int32](e)
		case "INTEGER64":
			return vector[int64](e)
		case "FLOAT32":
			return vector[float32](e)
		case "FLOAT64":
			return vector[float64](e)
		}
	case "uuid":
		return must(dbtype.ParseUUID(v.(string)))
	}
	panic("no typed value " + kind)
}

func vector[T dbtype.VectorElement](texts []any) dbtype.Vector[T] {
	out := make([]T, len(texts))
	for i, t := range texts {
		if n, err := strconv.ParseInt(t.(string), 10, 64); err == nil {
			out[i] = T(n)
		} else {
			out[i] = T(toFloat(t.(string)))
		}
	}
	return dbtype.Vector[T]{Elems: out}
}

func offsetOf(t time.Time) int {
	_, s := t.Zone()
	return s
}

// float writes a number as Python's repr does.
func float(f float64) string {
	switch {
	case math.IsNaN(f):
		return "NaN"
	case math.IsInf(f, 1):
		return "Infinity"
	case math.IsInf(f, -1):
		return "-Infinity"
	}
	e := strconv.FormatFloat(f, 'e', -1, 64)
	exp := must(strconv.Atoi(e[strings.IndexByte(e, 'e')+1:]))
	if exp < -4 || exp >= 16 {
		return e
	}
	s := strconv.FormatFloat(f, 'f', -1, 64)
	if !strings.Contains(s, ".") {
		s += ".0"
	}
	return s
}

func offset(t time.Time) string {
	if offsetOf(t)%60 != 0 {
		return t.Format("-07:00:00")
	}
	return t.Format("-07:00")
}

const (
	isoDate = "2006-01-02"
	isoTime = "15:04:05.999999999"
)

// norm holds the identifiers of one scenario: they differ between runs, so
// each becomes e0, e1, … in order of appearance.
type norm struct{ ids map[string]string }

func newNorm() *norm { return &norm{map[string]string{}} }

func (n *norm) id(elementID string) string {
	if _, ok := n.ids[elementID]; !ok {
		n.ids[elementID] = fmt.Sprintf("e%d", len(n.ids))
	}
	return n.ids[elementID]
}

func (n *norm) props(p m) m {
	keys := make([]string, 0, len(p))
	for k := range p {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	out := m{}
	for _, k := range keys {
		out[k] = n.value(p[k])
	}
	return out
}

func (n *norm) list(vs []any) []any {
	out := make([]any, len(vs))
	for i, v := range vs {
		out[i] = n.value(v)
	}
	return out
}

func (n *norm) node(x dbtype.Node) m {
	labels := append([]string{}, x.Labels...)
	sort.Strings(labels)
	return m{"node": m{"id": n.id(x.ElementId), "labels": labels, "properties": n.props(x.Props)}}
}

func (n *norm) relationship(x dbtype.Relationship) m {
	id := n.id(x.ElementId)
	start := n.id(x.StartElementId)
	return m{"relationship": m{"id": id, "type": x.Type, "start": start,
		"end": n.id(x.EndElementId), "properties": n.props(x.Props)}}
}

func (n *norm) value(v any) any {
	switch x := v.(type) {
	case nil, bool, string:
		return x
	case int64:
		return m{"int": strconv.FormatInt(x, 10)}
	case float64:
		return m{"float": float(x)}
	case []byte:
		return m{"bytes": hex.EncodeToString(x)}
	case []any:
		return n.list(x)
	case m:
		return m{"map": n.props(x)}
	case dbtype.Node:
		return n.node(x)
	case dbtype.Relationship:
		return n.relationship(x)
	case dbtype.Path:
		nodes, rels := []any{}, []any{}
		for _, y := range x.Nodes {
			nodes = append(nodes, n.node(y))
		}
		for _, y := range x.Relationships {
			rels = append(rels, n.relationship(y))
		}
		return m{"path": m{"nodes": nodes, "relationships": rels}}
	case dbtype.Date:
		return m{"date": x.Time().Format(isoDate)}
	case dbtype.LocalTime:
		return m{"local_time": x.Time().Format(isoTime)}
	case dbtype.Time:
		return m{"time": x.Time().Format(isoTime) + offset(x.Time())}
	case dbtype.LocalDateTime:
		return m{"local_datetime": x.Time().Format(isoDate + "T" + isoTime)}
	case time.Time:
		text := x.Format(isoDate+"T"+isoTime) + offset(x)
		if zone := x.Location().String(); zone != "Offset" {
			text += "[" + zone + "]"
		}
		return m{"datetime": text}
	case dbtype.Duration:
		return m{"duration": []any{x.Months, x.Days, x.Seconds, x.Nanos}}
	case dbtype.Point2D:
		return m{"point": []any{x.SpatialRefId, float(x.X), float(x.Y)}}
	case dbtype.Point3D:
		return m{"point": []any{x.SpatialRefId, float(x.X), float(x.Y), float(x.Z)}}
	case dbtype.Vector[int8]:
		return elements("INTEGER8", x.Elems)
	case dbtype.Vector[int16]:
		return elements("INTEGER16", x.Elems)
	case dbtype.Vector[int32]:
		return elements("INTEGER32", x.Elems)
	case dbtype.Vector[int64]:
		return elements("INTEGER64", x.Elems)
	case dbtype.Vector[float32]:
		return elements("FLOAT32", x.Elems)
	case dbtype.Vector[float64]:
		return elements("FLOAT64", x.Elems)
	case dbtype.UUID:
		return m{"uuid": x.String()}
	case dbtype.UnsupportedType:
		return unsupported(&x)
	case *dbtype.UnsupportedType:
		return unsupported(x)
	case *dbtype.InvalidValue:
		return m{"invalid": scrub(x.Err.Error())}
	}
	panic(fmt.Sprintf("no normal form of %T", v))
}

func unsupported(x *dbtype.UnsupportedType) m {
	v := x.MinimumProtocolVersion
	return m{"unsupported": m{"name": x.Name, "message": x.Message, "minimum": []int{v.Major, v.Minor}}}
}

func elements[T dbtype.VectorElement](kind string, es []T) m {
	out := make([]string, len(es))
	for i, e := range es {
		switch any(e).(type) {
		case float32, float64:
			out[i] = float(float64(e))
		default:
			out[i] = fmt.Sprint(e)
		}
	}
	return m{"vector": m{"type": kind, "elements": out}}
}

const uuids = `[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}`

var scrubs = []struct {
	pattern *regexp.Regexp
	by      string
}{
	{regexp.MustCompile(`\b\d+:` + uuids + `:\d+`), "<element_id>"},
	{regexp.MustCompile(uuids), "<uuid>"},
	{regexp.MustCompile(`(127\.0\.0\.1|localhost):\d+`), "<address>"},
	{regexp.MustCompile(`\b(transaction|query|bolt|Node|NODE|Relationship|RELATIONSHIP|node|relationship|tx)([-(: ])\d+`), "${1}${2}<n>"},
	{regexp.MustCompile(`(latest transaction ID is '|Latest database version is )\d+`), "${1}<n>"},
	{regexp.MustCompile(`node<\d+>`), "node<n>"},
	{regexp.MustCompile(`\[B@[0-9a-f]+`), "[B@<hash>"},
	{regexp.MustCompile(`\b(transactionId|clientId)=\d+`), "${1}=<n>"},
}

// scrub gives a text without what differs between two runs.
func scrub(s string) string {
	for _, x := range scrubs {
		s = x.pattern.ReplaceAllString(s, x.by)
	}
	return s
}

// plain gives a diagnostic record as JSON.
func plain(v any) any {
	switch x := v.(type) {
	case m:
		out := m{}
		for k, y := range x {
			out[k] = plain(y)
		}
		return out
	case []any:
		out := make([]any, len(x))
		for i, y := range x {
			out[i] = plain(y)
		}
		return out
	case string:
		return scrub(x)
	}
	return v
}

func orNil(s string) any {
	if s == "" {
		return nil
	}
	return s
}

// failure gives the normal form of an error: what the server sent, or, for
// an error of the driver itself, its type.
func failure(err error) m {
	var e *neo4j.Neo4jError
	if !errors.As(err, &e) {
		t := reflect.TypeOf(err)
		if t.Kind() == reflect.Pointer {
			t = t.Elem()
		}
		return m{"error": m{"from": "driver", "class": t.Name()}}
	}
	causes := []any{}
	for c := e.GqlCause; c != nil; c = c.GqlCause {
		causes = append(causes, m{"gql_status": c.GqlStatus, "description": scrub(c.GqlStatusDescription),
			"classification": orNil(c.GqlRawClassification), "message": scrub(c.Msg)})
	}
	return m{"error": m{
		"from": "server", "code": e.Code, "message": scrub(e.Msg), "gql_status": e.GqlStatus,
		"description": scrub(e.GqlStatusDescription), "classification": orNil(e.GqlRawClassification),
		"diagnostic_record": plain(e.GqlDiagnosticRecord), "causes": causes,
		"retryable": neo4j.IsRetryable(err)}}
}

func position(p neo4j.InputPosition) any {
	if p == nil || reflect.ValueOf(p).IsNil() {
		return nil
	}
	return []int{p.Line(), p.Column(), p.Offset()}
}

func summary(s neo4j.ResultSummary) m {
	c := s.Counters()
	counters := m{}
	for k, v := range map[string]int{
		"nodes_created": c.NodesCreated(), "nodes_deleted": c.NodesDeleted(),
		"relationships_created": c.RelationshipsCreated(), "relationships_deleted": c.RelationshipsDeleted(),
		"properties_set": c.PropertiesSet(), "labels_added": c.LabelsAdded(), "labels_removed": c.LabelsRemoved(),
		"indexes_added": c.IndexesAdded(), "indexes_removed": c.IndexesRemoved(),
		"constraints_added": c.ConstraintsAdded(), "constraints_removed": c.ConstraintsRemoved(),
		"system_updates": c.SystemUpdates(),
	} {
		if v != 0 {
			counters[k] = v
		}
	}
	if c.ContainsUpdates() {
		counters["contains_updates"] = true
	}
	if c.ContainsSystemUpdates() {
		counters["contains_system_updates"] = true
	}
	gql, notes := []any{}, []any{}
	for _, g := range s.GqlStatusObjects() {
		gql = append(gql, m{"gql_status": g.GqlStatus(), "description": scrub(g.StatusDescription()),
			"classification": orNil(g.RawClassification()), "severity": orNil(g.RawSeverity()),
			"position": position(g.Position()), "diagnostic_record": plain(g.DiagnosticRecord())})
	}
	for _, x := range s.Notifications() {
		notes = append(notes, m{"code": x.Code(), "title": x.Title(), "description": scrub(x.Description()),
			"severity": x.RawSeverityLevel(), "category": orNil(x.RawCategory()), "position": position(x.Position())})
	}
	kinds := map[neo4j.QueryType]string{neo4j.QueryTypeReadOnly: "r", neo4j.QueryTypeReadWrite: "rw",
		neo4j.QueryTypeWriteOnly: "w", neo4j.QueryTypeSchemaWrite: "s"}
	return m{"query_type": orNil(kinds[s.QueryType()]), "database": s.Database().Name(), "counters": counters,
		"times": s.ResultAvailableAfter() >= 0 && s.ResultConsumedAfter() >= 0, "gql": gql, "notifications": notes}
}
