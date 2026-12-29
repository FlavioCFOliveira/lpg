// Typed JSON (values.json) to driver values and back, and the normal form of
// errors and summaries. The rules are those of ../python/norm.py. The driver
// runs with useBigInt: an integer is a BigInt and a number is a float.

export const typedArrays = {
  INTEGER8: Int8Array, INTEGER16: Int16Array, INTEGER32: Int32Array,
  INTEGER64: BigInt64Array, FLOAT32: Float32Array, FLOAT64: Float64Array
}

// The driver is not installed beside this file, so the suite hands it over.
let neo4j
export const useDriver = d => { neo4j = d }

const mapValues = (o, f) => Object.fromEntries(Object.entries(o).map(([k, v]) => [k, f(v)]))

function clock (text) {
  const [, h, m, s, f = '', sign, oh, om] = /^(\d\d):(\d\d):(\d\d)(?:\.(\d+))?(?:([+-])(\d\d):(\d\d))?$/.exec(text)
  const offset = sign === undefined ? undefined : (Number(oh) * 3600 + Number(om) * 60) * (sign === '-' ? -1 : 1)
  return { parts: [h, m, s, f.padEnd(9, '0')].map(BigInt), offset: offset === undefined ? undefined : BigInt(offset) }
}

export function toDriver (v) {
  if (Array.isArray(v)) return v.map(toDriver)
  if (v === null || typeof v !== 'object') return v
  const [[kind, x]] = Object.entries(v)
  const t = neo4j.types
  const day = text => text.split('-').map(BigInt)
  switch (kind) {
    case 'int': return BigInt(x)
    case 'float': return Number(x)
    case 'bytes': return Int8Array.from(Buffer.from(x, 'hex'))
    case 'map': return mapValues(x, toDriver)
    case 'date': return new t.Date(...day(x))
    case 'local_time': return new t.LocalTime(...clock(x).parts)
    case 'time': {
      const { parts, offset } = clock(x)
      return new t.Time(...parts, offset)
    }
    case 'local_datetime':
    case 'datetime': {
      const [, d, c, zone] = /^([^T]*)T([^[]*)(?:\[(.*)\])?$/.exec(x)
      const { parts, offset } = clock(c)
      return kind === 'datetime'
        ? new t.DateTime(...day(d), ...parts, offset, zone)
        : new t.LocalDateTime(...day(d), ...parts)
    }
    case 'duration': return new t.Duration(...x.map(BigInt))
    case 'point': return new t.Point(BigInt(x[0]), ...x.slice(1).map(Number))
    case 'vector': {
      const read = x.type === 'INTEGER64' ? BigInt : Number
      return neo4j.vector(typedArrays[x.type].from(x.elements, read))
    }
    case 'uuid': return neo4j.uuid(x)
    default: throw new Error(`no value of ${kind}`)
  }
}

// The shortest text that gives the number back, in the form of Python's repr.
export function floating (f) {
  if (!Number.isFinite(f)) return String(f)
  if (f === 0) return Object.is(f, -0) ? '-0.0' : '0.0'
  const [digits, exp] = f.toExponential().split('e')
  if (exp < -4 || exp >= 16) return `${digits}e${exp[0]}${exp.slice(1).padStart(2, '0')}`
  // Number writes 1e-5 to 1e-7 and 1e16 to 1e21 in other forms than Python.
  const text = String(f)
  return text.includes('.') ? text : text + '.0'
}

const pad = (n, width = 2) => String(n).padStart(width, '0')
const date = d => `${pad(d.year, 4)}-${pad(d.month)}-${pad(d.day)}`
const time = t => `${pad(t.hour)}:${pad(t.minute)}:${pad(t.second)}` +
  (Number(t.nanosecond) === 0 ? '' : `.${pad(t.nanosecond, 9)}`.replace(/0+$/, ''))

function offset (seconds) {
  const s = Math.abs(Number(seconds))
  return `${seconds < 0 ? '-' : '+'}${pad(Math.floor(s / 3600))}:${pad(Math.floor(s / 60) % 60)}` + (s % 60 ? `:${pad(s % 60)}` : '')
}

const sorted = o => Object.fromEntries(Object.entries(o).sort(([a], [b]) => (a < b ? -1 : 1)))

// The normal form of the values of one scenario. Element identifiers differ
// between runs, so each becomes e0, e1, … in order of appearance.
export class Norm {
  ids = new Map()

  id (elementId) {
    if (!this.ids.has(elementId)) this.ids.set(elementId, `e${this.ids.size}`)
    return this.ids.get(elementId)
  }

  properties (o) {
    return sorted(mapValues(sorted(o), x => this.value(x)))
  }

  value (v) {
    if (v === null || typeof v === 'boolean' || typeof v === 'string') return v
    if (typeof v === 'bigint') return { int: String(v) }
    if (typeof v === 'number') return { float: floating(v) }
    if (Array.isArray(v)) return v.map(x => this.value(x))
    if (v instanceof Int8Array) return { bytes: Buffer.from(v).toString('hex') }
    if (neo4j.isNode(v)) {
      return { node: { id: this.id(v.elementId), labels: [...v.labels].sort(), properties: this.properties(v.properties) } }
    }
    if (neo4j.isRelationship(v)) {
      return {
        relationship: {
          id: this.id(v.elementId),
          type: v.type,
          start: this.id(v.startNodeElementId),
          end: this.id(v.endNodeElementId),
          properties: this.properties(v.properties)
        }
      }
    }
    if (neo4j.isPath(v)) {
      const nodes = [v.start, ...v.segments.map(s => s.end)]
      return { path: { nodes: nodes.map(x => this.value(x)), relationships: v.segments.map(s => this.value(s.relationship)) } }
    }
    if (neo4j.isDuration(v)) return { duration: [v.months, v.days, v.seconds, v.nanoseconds].map(Number) }
    if (neo4j.isPoint(v)) return { point: [Number(v.srid), ...[v.x, v.y, v.z].filter(x => x !== undefined && x !== null).map(floating)] }
    if (neo4j.isDateTime(v)) {
      const zone = v.timeZoneId
      return { datetime: `${date(v)}T${time(v)}${offset(v.timeZoneOffsetSeconds)}${zone ? `[${zone}]` : ''}` }
    }
    if (neo4j.isLocalDateTime(v)) return { local_datetime: `${date(v)}T${time(v)}` }
    if (neo4j.isDate(v)) return { date: date(v) }
    if (neo4j.isTime(v)) return { time: time(v) + offset(v.timeZoneOffsetSeconds) }
    if (neo4j.isLocalTime(v)) return { local_time: time(v) }
    if (neo4j.isVector(v)) {
      const array = v.asTypedArray()
      const [type] = Object.entries(typedArrays).find(([, c]) => array instanceof c)
      return { vector: { type, elements: Array.from(array, type.startsWith('FLOAT') ? floating : String) } }
    }
    if (neo4j.isUUID(v)) return { uuid: v.toString() }
    if (neo4j.isUnsupportedType(v)) {
      return { unsupported: { name: v.name, message: v.message ?? null, minimum: v.minimumProtocolVersion.split('.').map(Number) } }
    }
    if (Object.getPrototypeOf(v) === Object.prototype) return { map: this.properties(v) }
    throw new Error(`no normal form of ${v.constructor.name}`)
  }
}

// Equal to SCRUB of ../python/norm.py.
const uuids = '[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}'
const scrubs = [
  [new RegExp(`\\b\\d+:${uuids}:\\d+`, 'g'), '<element_id>'],
  [new RegExp(uuids, 'g'), '<uuid>'],
  [/(127\.0\.0\.1|localhost):\d+/g, '<address>'],
  [/\b(transaction|query|bolt|Node|NODE|Relationship|RELATIONSHIP|node|relationship|tx)([-(: ])\d+/g, '$1$2<n>'],
  [/(latest transaction ID is '|Latest database version is )\d+/g, '$1<n>'],
  [/node<\d+>/g, 'node<n>'],
  [/\[B@[0-9a-f]+/g, '[B@<hash>'],
  [/\b(transactionId|clientId)=\d+/g, '$1=<n>']
]

// A text without what differs between two runs.
export const scrub = text => scrubs.reduce((t, [pattern, by]) => t.replace(pattern, by), text)

// A diagnostic record as JSON.
function plain (v) {
  if (typeof v === 'bigint' || neo4j.isInt(v)) return Number(v)
  if (typeof v === 'string') return scrub(v)
  if (Array.isArray(v)) return v.map(plain)
  return v !== null && typeof v === 'object' ? sorted(mapValues(v, plain)) : v
}

// An error: what the server sent, or, for an error of the driver itself, its
// class. This driver has one class for most of them, so its code follows.
export function failure (e) {
  if (!(e instanceof neo4j.Neo4jError) || !/^(Neo|Memgraph)\./.test(e.code)) {
    return { error: { from: 'driver', class: e.constructor.name + (e.code && e.code !== 'N/A' ? ` ${e.code}` : '') } }
  }
  const causes = []
  for (let c = e.cause; c?.gqlStatus !== undefined; c = c.cause) {
    causes.push({
      gql_status: c.gqlStatus,
      description: scrub(c.gqlStatusDescription),
      classification: c.rawClassification ?? null,
      message: scrub(c.message)
    })
  }
  return {
    error: {
      from: 'server',
      code: e.code,
      message: scrub(e.message),
      gql_status: e.gqlStatus,
      description: scrub(e.gqlStatusDescription),
      classification: e.rawClassification ?? null,
      diagnostic_record: plain(e.diagnosticRecord),
      causes,
      retryable: e.retryable
    }
  }
}

const position = p => (p?.line === undefined ? null : [p.line, p.column, p.offset].map(Number))

export function summary (s) {
  const counters = {}
  for (const [k, v] of Object.entries(s.counters.updates())) {
    if (Number(v) !== 0) counters[k.replace(/[A-Z]/g, c => '_' + c.toLowerCase())] = Number(v)
  }
  if (Number(s.counters.systemUpdates()) !== 0) counters.system_updates = Number(s.counters.systemUpdates())
  if (s.counters.containsUpdates()) counters.contains_updates = true
  if (s.counters.containsSystemUpdates()) counters.contains_system_updates = true
  return {
    query_type: s.queryType ?? null,
    database: s.database.name ?? null,
    counters,
    times: [s.resultAvailableAfter, s.resultConsumedAfter].every(t => t >= 0),
    gql: s.gqlStatusObjects.map(g => ({
      gql_status: g.gqlStatus,
      description: scrub(g.statusDescription),
      classification: g.rawClassification ?? null,
      severity: g.rawSeverity ?? null,
      position: position(g.position),
      diagnostic_record: plain(g.diagnosticRecord)
    })),
    notifications: s.notifications.map(n => ({
      code: n.code,
      title: n.title,
      description: scrub(n.description),
      severity: n.rawSeverityLevel ?? null,
      category: n.rawCategory ?? null,
      position: position(n.position)
    }))
  }
}
