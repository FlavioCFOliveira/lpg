// The scenarios of ../scenarios.json with the official JavaScript driver.
//
//     node suite.mjs --modules dir --address host:port --user u --password p
//         --dialect cypher|gql|memgraph --database name --inputs inputs.json
//         --phase auth|noauth|generated --out file [--only prefix]
//
// `--modules` is the directory where package-lock.json was installed.

import { readFileSync, writeFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { join } from 'node:path'
import { setTimeout as sleep } from 'node:timers/promises'
import { Norm, failure, scrub, summary, toDriver, useDriver } from './norm.mjs'

const a = Object.fromEntries(process.argv.slice(2).reduce((all, x, i, l) => (i % 2 ? all : [...all, [x.slice(2), l[i + 1]]]), []))
const require = createRequire(join(a.modules, 'package.json'))
const neo4j = require('neo4j-driver')
const version = require('neo4j-driver/package.json').version
useDriver(neo4j)

const read = path => JSON.parse(readFileSync(path, 'utf8'))
const here = new URL('..', import.meta.url).pathname
const queries = read(join(here, 'queries.json')).queries
const catalogue = read(join(here, 'scenarios.json'))
const inputs = read(a.inputs)

class NotInDialect extends Error {}

// The text of a statement in the server's dialect.
function q (key) {
  const e = queries[key]
  const text = a.dialect in e ? e[a.dialect] : e.text
  if (text === null || text === undefined) throw new NotInDialect(e.why)
  return text
}

const basic = neo4j.auth.basic
const none = { scheme: 'none', credentials: '' }
const ownAuth = a.phase === 'noauth' ? undefined : basic(a.user, a.password)
const wrongAuth = basic('nobody', 'wrong-password')
const driver = (scheme = 'bolt', auth = ownAuth, config = {}) =>
  neo4j.driver(`${scheme}://${a.address}`, auth, { useBigInt: true, maxTransactionRetryTime: 20000, ...config })

const d = driver()
let norm = new Norm()

// Runs f with something to close, and closes it.
async function using (x, f) {
  try {
    return await f(x)
  } finally {
    await x.close()
  }
}
const session = (f, config, from = d) => using(from.session(config), f)
const transaction = (f, config) => session(async x => using(await x.beginTransaction(config), t => f(t, x)))

const range = (from, n) => Array.from({ length: n }, (_, i) => BigInt(from + i))
const simple = v => (typeof v === 'bigint' ? Number(v) : v)
// Rows as the driver gives them, with integers as numbers.
const raw = async result => (await result).records.map(r => Array.from(r.values(), simple))
const rows = async (x, key, p) => (await x.run(q(key), p)).records.map(r => Array.from(r.values(), v => norm.value(v)))
// One statement in a session of its own.
const run = (key, p) => { const text = q(key); return session(async x => (await x.run(text, p)).records.map(r => Array.from(r.values(), v => norm.value(v)))) }
const one = async x => rows(x, 'one')

const k = async (i, x) => (x ? await rows(x, 'get_k', { i: BigInt(i) }) : await run('get_k', { i: BigInt(i) }))[0][0]
const count = async () => Number((await run('count_n'))[0][0].int)
const numbers = n => run('insert_many', { l: range(1, n) })
const insert = i => ({ i: BigInt(i) })
const set = (i, value) => ({ i: BigInt(i), k: BigInt(value) })

// The result of f, or the normal form of its error.
async function attempt (f) {
  try {
    return await f()
  } catch (e) {
    if (e instanceof NotInDialect) throw e
    return failure(e)
  }
}
const outcome = f => attempt(async () => { await f(); return 'ok' })
const since = at => (performance.now() - at) / 1000

// Empties the graph. A transaction that an earlier scenario left running may
// hold its locks: it gets 30 s to end.
async function wipe () {
  const at = performance.now()
  while (true) {
    try {
      return await run('wipe')
    } catch (e) {
      if (!e.retryable || since(at) > 30) throw e
      await sleep(200)
    }
  }
}

const scenarios = {}
const on = (name, f) => { scenarios[name] = f }

// Connection and authentication

async function info (x) {
  const i = await x.getServerInfo()
  return {
    agent: i.agent,
    protocol: [Number(i.protocolVersion.major ?? String(i.protocolVersion).split('.')[0]),
      Number(i.protocolVersion.minor ?? String(i.protocolVersion).split('.')[1])],
    address_is_the_one_given: i.address === a.address
  }
}
const login = (auth, scheme) => using(driver(scheme, auth), x => outcome(() => x.getServerInfo()))

// The rows of a statement, and the database that its summary names.
async function rowsAndDatabase (x) {
  const r = await x.run(q('one'))
  return { rows: r.records.map(y => Array.from(y.values(), simple)), database: r.summary.database.name }
}
const inDatabase = database => attempt(() => session(rowsAndDatabase, { database }))

// One statement with `auth` for its session, on a pool that has a connection,
// then one with the driver's own.
const sessionAuth = auth => using(driver(), async x => {
  await x.verifyConnectivity()
  const out = []
  for (const own of [auth, undefined]) {
    out.push(await session(y => attempt(() => raw(y.run(q('one')))), { auth: own }, x))
  }
  return out
})

on('connect.bolt', () => info(d))
on('connect.neo4j', () => using(driver('neo4j'), async x => {
  const out = await info(x)
  out.write = await session(async y => simple((await y.executeWrite(t => t.run(q('insert_n_return'), insert(1)))).records[0].get(0)), {}, x)
  await session(async y => {
    const r = await y.run(q('count_n'))
    out.read = simple(r.records[0].get(0))
    out.database = r.summary.database.name
  }, { defaultAccessMode: neo4j.session.READ }, x)
  return out
}))
on('connect.neo4j_database', () => using(driver('neo4j'), x => session(rowsAndDatabase, { database: a.database }, x)))
on('connect.neo4j_unknown_database', () => using(driver('neo4j'), x =>
  session(y => attempt(() => raw(y.run(q('one')))), { database: 'nosuchdb' }, x)))
on('connect.execute_query', async () => {
  const r = await d.executeQuery(q('insert_n_return'), insert(7))
  return { keys: r.keys, rows: r.records.map(x => norm.value([...x.values()])), summary: summary(r.summary) }
})

on('auth.basic', () => login(ownAuth))
on('auth.wrong_password', async () => ({ bolt: await login(basic(a.user, 'wrong-password')) }))
on('auth.unknown_user', async () => ({ bolt: await login(wrongAuth), neo4j: await login(wrongAuth, 'neo4j') }))
on('auth.none_refused', () => login(none))
on('auth.unknown_scheme', () => login(neo4j.auth.custom('u', 'c', '', 'nosuchscheme')))
on('auth.verify', async () => {
  const right = await attempt(() => d.verifyAuthentication({ auth: ownAuth }))
  // The driver says true, and asks nothing, when the last message of the
  // connection was a LOGON: a statement makes it ask.
  await run('one')
  return { right, wrong: await attempt(() => d.verifyAuthentication({ auth: wrongAuth })) }
})
on('auth.session', () => sessionAuth(basic(a.user, a.password, 'native')))
on('auth.session_wrong', () => sessionAuth(wrongAuth))

// Values

on('value.scalar_literals', () => run('scalar_literals'))
on('value.temporal_literals', () => attempt(() => run('temporal_literals')))
on('value.vector_literal', () => attempt(() => run('vector_literal')))
on('value.uuid_literal', () => attempt(() => run('uuid_literal')))
on('value.elements', () => run('insert_element_values'))
on('value.path', async () => {
  await run('insert_element_values')
  return { path: await run('path'), path_reversed: await run('path_reversed'), path_zero: await run('path_zero') }
})
on('value.path_undirected', async () => {
  await run('insert_undirected')
  const out = {}
  for (const k of ['path_undirected', 'path_undirected_reversed', 'path_undirected_loop']) out[k] = await run(k)
  return out
})
on('value.elements_nested', async () => {
  await run('insert_element_values')
  return run('elements_nested')
})
// f with a session of a driver of its own: when the driver refuses a parameter,
// a part of the RUN message stays in its buffer and spoils the next message of
// the connection.
const alone = f => using(driver(), y => session(f, {}, y))
on('value.node_as_parameter', () => alone(async x => {
  const v = (await x.run(q('insert_element_values'))).records[0].get(0)
  return attempt(() => rows(x, 'echo', { v }))
}))
const parameter = v => () => alone(x => attempt(async () => (await rows(x, 'echo', { v: toDriver(v) }))[0][0]))

// Transactions

on('tx.autocommit', async () => {
  await run('insert_n', insert(1))
  return run('read_n')
})
on('tx.commit', async () => {
  const out = await transaction(async t => {
    await t.run(q('insert_n'), insert(1))
    const seen = { inside: await rows(t, 'read_n'), outside: await run('read_n') }
    await t.commit()
    return seen
  })
  return { ...out, after: await run('read_n') }
})
on('tx.rollback', async () => {
  await transaction(async t => {
    await t.run(q('insert_n'), insert(1))
    await t.rollback()
  })
  return count()
})
on('tx.close', () => session(async x => {
  const t = await x.beginTransaction()
  await t.run(q('insert_n'), insert(1))
  await t.close()
  return { count: await count(), session_goes_on: await one(x) }
}))
on('tx.session_close', async () => {
  await session(async x => (await x.beginTransaction()).run(q('insert_n'), insert(1)).keys())
  return count()
})
on('tx.run_after_commit', () => session(async x => {
  const t = await x.beginTransaction()
  await t.commit()
  return { run: await outcome(() => t.run(q('one'))), commit: await outcome(() => t.commit()) }
}))
on('tx.second_begin', () => transaction((t, x) => outcome(() => x.beginTransaction())))
on('tx.repeatable_read', async () => {
  await run('insert_n', insert(1))
  await run('set_n', set(1, 1))
  return transaction(async t => {
    const first = await k(1, t)
    await run('set_n', set(1, 2))
    return { first, second: await k(1, t), commit: await outcome(() => t.commit()) }
  })
})
on('tx.gql_statements', async () => {
  const out = {}
  for (const key of ['gql_start_transaction', 'gql_commit', 'gql_rollback', 'gql_session_set', 'gql_session_close']) {
    out[key] = await attempt(() => run(key))
  }
  await session(async x => {
    const t = await x.beginTransaction()
    out.commit_inside_a_transaction = await attempt(() => rows(t, 'gql_commit'))
  })
  return out
})

// Streams

const readAll = fetchSize => session(async x => {
  const got = await raw(x.run(q('range'), { l: range(0, 5000) }))
  return { rows: got.length, in_order: got.every(([v], i) => v === i) }
}, { fetchSize })

async function take (iterator, n) {
  const got = []
  for (let i = 0; i < n; i++) got.push(simple((await iterator.next()).value.get(0)))
  return got
}

on('stream.small_fetch', () => readAll(7))
on('stream.fetch_all', () => readAll(neo4j.session.FETCH_ALL ?? -1))
on('stream.partial_consume', () => session(async x => {
  const r = x.run(q('range'), { l: range(0, 5000) })
  const iterator = r[Symbol.asyncIterator]()
  const got = await take(iterator, 3)
  // return() discards the rest and gives the summary.
  return { read: got, summary: summary((await iterator.return()).value), next: await one(x) }
}, { fetchSize: 2 }))
on('stream.several_open', () => session(async x => {
  const t = await x.beginTransaction()
  const open = [0, 10, 20].map(b => t.run(q('range'), { l: range(b, 7) })[Symbol.asyncIterator]())
  const turns = []
  for (let i = 0; i < 7; i++) {
    const turn = []
    for (const r of open) turn.push(...await take(r, 1))
    turns.push(turn)
  }
  return { turns, commit: await outcome(() => t.commit()) }
}, { fetchSize: 2 }))
on('stream.empty', () => session(async x => {
  const r = x.run(q('empty'))
  const { records, summary: s } = await r
  return { keys: await r.keys(), rows: records, summary: summary(s) }
}))
on('stream.columns', () => session(async x => {
  const r = x.run(q('columns'))
  return { keys: await r.keys(), rows: await raw(r) }
}))
on('stream.duplicate_columns', () => attempt(() => run('duplicate_columns')))
on('stream.large_value', () => session(async x => {
  const text = 'é0123456789abcde'.repeat(65536)
  const got = (await x.run(q('echo'), { v: text })).records[0].get(0)
  return { bytes: Buffer.byteLength(got), equal: got === text }
}))
on('stream.many_columns', () => session(async x => {
  const all = range(0, 300)
  const text = 'RETURN ' + all.map(i => `$p${i} AS c${i}`).join(', ')
  const row = (await x.run(text, Object.fromEntries(all.map(i => [`p${i}`, i])))).records[0]
  return { keys: row.keys.length, equal: [...row.values()].every((v, i) => v === BigInt(i)) && row.length === 300 }
}))

// Summaries

const summarise = (key, p, from) => { const text = q(key); return session(async x => summary((await x.run(text, p)).summary), {}, from) }

on('summary.insert', async () => ({ node: await summarise('insert_n', insert(1)), graph: await summarise('insert_element_values') }))
on('summary.insert_return', () => summarise('insert_n_return', insert(1)))
on('summary.set', async () => {
  await numbers(2)
  return {
    property: await summarise('set_n', set(1, 5)),
    no_match: await summarise('set_n', set(9, 5)),
    same_value: await summarise('set_n', set(1, 5)),
    label: await summarise('set_label'),
    remove: await summarise('remove_label_property')
  }
})
on('summary.delete', async () => {
  await run('insert_element_values')
  return summarise('detach_delete_n')
})
on('summary.read', async () => ({ no_rows: await summarise('empty'), rows: await summarise('one') }))
on('summary.schema', async () => {
  try {
    return await summarise('schema_change')
  } finally {
    if (q('schema_undo')) await run('schema_undo')
  }
})
on('summary.notification', () => summarise('unknown_label'))
on('summary.warning', () => summarise('sum_with_null'))
on('summary.cartesian', async () => {
  await numbers(2)
  return summarise('cartesian')
})
const filtered = (minimumSeverityLevel, f) => using(driver('bolt', ownAuth, { notificationFilter: { minimumSeverityLevel } }), f)
on('summary.notifications_off', async () => {
  await numbers(2)
  return filtered('OFF', x => attempt(() => summarise('unknown_label', {}, x)))
})
on('summary.notifications_severity', async () => {
  await numbers(2)
  return filtered('WARNING', async x => ({
    warning: await attempt(() => summarise('unknown_label', {}, x)),
    information: await attempt(() => summarise('cartesian', {}, x))
  }))
})

// Errors

for (const [name, key, p] of [
  ['syntax', 'syntax_error'], ['missing_parameter', 'missing_parameter'], ['type', 'type_error'],
  ['type_runtime', 'type_error_runtime', { v: true }], ['division', 'division', { v: 0n }],
  ['unknown_function', 'unknown_function'], ['unknown_variable', 'unknown_variable'], ['unknown_procedure', 'unknown_procedure']
]) on(`error.${name}`, () => attempt(() => run(key, p)))

on('error.mid_stream', () => session(async x => {
  const r = x.run(q('division_mid_stream'), { l: [...Array(10).fill(1n), 0n, 1n] })
  const started = await attempt(() => r.keys())
  if (started.error) return { at: 'run', ...started }
  let n = 0
  const end = await attempt(async () => { for await (const row of r) n += row.length; return {} })
  return { at: 'stream', rows_before: n, ...end }
}, { fetchSize: 2 }))
on('error.constraint', async () => {
  if (q('constraint_create')) await run('constraint_create')
  await run('constraint_insert', { k: 1n })
  const out = { autocommit: await attempt(() => run('constraint_insert', { k: 1n })) }
  await session(async x => {
    const t = await x.beginTransaction()
    out.statement = await outcome(() => t.run(q('constraint_insert'), { k: 1n }))
    out.commit = await outcome(() => t.commit())
  })
  return out
})
on('error.delete_connected', async () => {
  await run('insert_element_values')
  return attempt(() => run('delete_n'))
})
on('error.in_schema', async () => {
  if (q('create_schema')) await run('create_schema')
  try {
    return await attempt(() => run('unknown_variable_in_schema'))
  } finally {
    if (q('drop_schema')) await run('drop_schema')
  }
})
on('error.empty_text', () => session(async x => ({
  empty: await attempt(() => raw(x.run(''))), space: await attempt(() => raw(x.run(' ')))
})))
on('error.connection_after', () => using(driver('bolt', ownAuth, { maxConnectionPoolSize: 1 }), y => session(async x => ({
  failed: await outcome(() => x.run(q('syntax_error'))) !== 'ok',
  same_session: await raw(x.run(q('one'))),
  explicit: await x.executeRead(t => raw(t.run(q('one'))))
}), {}, y)))
on('error.in_transaction', async () => {
  const out = await session(async x => {
    const t = await x.beginTransaction()
    await t.run(q('insert_n'), insert(1))
    return {
      failure: await outcome(() => t.run(q('division'), { v: 0n })) !== 'ok',
      next_run: await outcome(() => t.run(q('one'))),
      commit: await outcome(() => t.commit()),
      session_goes_on: await one(x)
    }
  })
  return { ...out, stored: await count() }
})

// Bookmarks

on('bookmark.commit', () => session(async x => {
  const marks = () => x.lastBookmarks()
  const written = async (i, end) => {
    const t = await x.beginTransaction()
    await t.run(q('insert_n'), insert(i))
    await t[end]()
    return marks()
  }
  const different = (p, r) => JSON.stringify(p) !== JSON.stringify(r)
  const start = marks()
  const m1 = await written(1, 'commit')
  await x.run(q('insert_n'), insert(2))
  const m2 = marks()
  await x.run(q('one'))
  const m3 = marks()
  const m4 = await written(3, 'rollback')
  await outcome(() => x.run(q('syntax_error')))
  const m5 = marks()
  return {
    new_session: start.length,
    commit: m1.length,
    autocommit: m2.length,
    autocommit_new: different(m1, m2),
    read: m3.length,
    read_new: different(m2, m3),
    rollback_new: different(m3, m4),
    failure_new: different(m4, m5)
  }
}))
const marksOfWrite = (i, bookmarks) => session(async x => {
  await x.run(q('insert_n'), insert(i))
  return x.lastBookmarks()
}, { bookmarks })
const countAfter = bookmarks => session(async x => simple((await x.run(q('count_n'))).records[0].get(0)), { bookmarks })
on('bookmark.chain', async () => {
  const seen = []
  let b
  for (let i = 1; i < 6; i++) {
    b = await marksOfWrite(i, b)
    seen.push(await countAfter(b))
  }
  return seen
})
on('bookmark.several', async () => {
  const b = [...await marksOfWrite(1), ...await marksOfWrite(2)]
  return { given: b.length, count: await countAfter(b) }
})

async function withBookmark (text) {
  const out = {}
  for (const name of ['autocommit', 'begin']) {
    const at = performance.now()
    out[name] = await session(x => outcome(async () => (name === 'begin' ? await x.beginTransaction() : x).run(q('one'))), { bookmarks: [text] })
    out[name + '_waited'] = since(at) > 1
  }
  return out
}

// As in ../python/suite.py.
function altered (mark, foreign) {
  if (mark.startsWith('FB:')) {
    let b = Buffer.from(mark.slice(3), 'base64')
    if (foreign) b[5] ^= 0xFF
    else b = Buffer.concat([b.subarray(0, 19), Buffer.from('ca7fffff0090', 'hex')])
    return 'FB:' + b.toString('base64')
  }
  const at = mark.lastIndexOf(':')
  if (foreign) return at < 0 ? null : (mark.startsWith('00000000') ? '11111111' : '00000000') + mark.slice(8)
  return mark.slice(0, at + 1) + (BigInt(mark.slice(at + 1)) + 1000000000n)
}
async function alteredBookmark (foreign) {
  const [mark] = await marksOfWrite(1)
  if (!mark) return 'the server gives no bookmark'
  const text = altered(mark, foreign)
  return text === null ? "the server's bookmarks do not name a database" : withBookmark(text)
}
on('bookmark.malformed', async () => ({
  word: await withBookmark('garbage'),
  uuid_and_number: await withBookmark('0190b5c0-0000-7000-8000-000000000000:12'),
  empty: await withBookmark('')
}))
on('bookmark.foreign', () => alteredBookmark(true))
on('bookmark.future', () => alteredBookmark(false))

// Access mode, database, impersonation, metadata and timeout

on('mode.read', async () => {
  const out = await session(async x => ({
    write: await outcome(() => x.run(q('insert_n'), insert(1))), read: await one(x)
  }), { defaultAccessMode: neo4j.session.READ })
  return { ...out, stored: await count() }
})
on('mode.read_transaction', async () => {
  const write = await session(x => outcome(() => x.executeRead(t => t.run(q('insert_n'), insert(1)))))
  return { write, stored: await count() }
})
on('db.named', () => inDatabase(a.database))
on('db.name_case', () => inDatabase(a.database.toUpperCase()))
on('db.illegal_name', () => inDatabase('no such/db!'))
on('db.unknown', async () => ({
  autocommit: await inDatabase('nosuchdb'),
  begin: await session(x => outcome(() => x.beginTransaction()), { database: 'nosuchdb' })
}))
const impersonate = impersonatedUser => session(x => attempt(() => raw(x.run(q('one')))), { impersonatedUser })
on('impersonation.self', () => impersonate(a.user))
on('impersonation.other', () => impersonate('nobody'))

async function seenMetadata (metadata) {
  const text = q('transactions_metadata')
  const column = r => r.records.map(x => norm.value(x.get(0)))
  return {
    autocommit: await session(x => attempt(async () => column(await x.run(text, {}, { metadata })))),
    begin: await transaction(t => attempt(async () => column(await t.run(text))), { metadata })
  }
}
on('metadata.visible', () => seenMetadata({ app: 'x' }))
on('metadata.types', () => seenMetadata({ n: 1n, l: [1n, 'a'], m: { k: null } }))

on('timeout.autocommit', async () => {
  await numbers(200)
  return session(async x => {
    const at = performance.now()
    const result = await attempt(() => raw(x.run(q('long'), {}, { timeout: 500 })))
    return { result, within_10_s: since(at) < 10, session_goes_on: await one(x) }
  })
})
on('timeout.transaction', async () => {
  await numbers(200)
  return session(async x => {
    const t = await x.beginTransaction({ timeout: 500 })
    return {
      run: await attempt(() => raw(t.run(q('long')))), commit: await outcome(() => t.commit()), session_goes_on: await one(x)
    }
  })
})
on('timeout.idle', async () => {
  const out = await session(async x => {
    const t = await x.beginTransaction({ timeout: 500 })
    await t.run(q('insert_n'), insert(1))
    await sleep(3000)
    return {
      run: await attempt(() => raw(t.run(q('one')))), commit: await outcome(() => t.commit()), session_goes_on: await one(x)
    }
  })
  return { ...out, stored: await count() }
})
on('timeout.not_reached', () => session(x => raw(x.run(q('one'), {}, { timeout: 30000 }))))
on('timeout.zero', () => session(x => attempt(() => raw(x.run(q('one'), {}, { timeout: 0 })))))

// Cancellation and concurrency

on('cancel.running', async () => {
  await numbers(200)
  const x = d.session()
  let state = 'finished'
  const work = (async () => {
    const t = await x.beginTransaction()
    await t.run(q('set_n'), set(1, 99))
    await t.run(q('long'))
  })().catch(() => { state = 'cancelled' })
  await sleep(1500)
  // The driver has no cancellation: to close the session resets the connection.
  const closed = x.close()
  await Promise.race([work, sleep(20000)])
  const at = performance.now()
  const out = {
    client: state,
    k_after: await k(1),
    lock: await outcome(() => run('set_n', set(1, 1))),
    free_within_10_s: since(at) < 10
  }
  await closed
  return out
})
on('cancel.stream', () => using(driver('bolt', ownAuth, { maxConnectionPoolSize: 1 }), async y => {
  await session(async x => {
    const t = await x.beginTransaction()
    await t.run(q('range'), { l: range(0, 5000) })[Symbol.asyncIterator]().next()
  }, { fetchSize: 2 }, y)
  return session(x => raw(x.run(q('one'))), {}, y)
}))
on('concurrent.sessions', async () => {
  const outcomes = await Promise.all(range(0, 8).map(b => outcome(() => session(async x => {
    for (let i = 0n; i < 10n; i++) await x.run(q('insert_n'), { i: b * 10n + i })
  }))))
  return { outcomes, count: await count() }
})
on('concurrent.readers_during_write', async () => {
  await numbers(1)
  await run('set_n', set(1, 1))
  const out = await transaction(async t => {
    await t.run(q('set_n'), set(1, 2))
    const at = performance.now()
    return { read: await k(1), waited: since(at) > 1, commit: await outcome(() => t.commit()) }
  })
  return { ...out, after: await k(1) }
})
on('concurrent.write_conflict', async () => {
  await numbers(1)
  const out = await transaction(async t => {
    await t.run(q('set_n'), set(1, 1))
    const other = outcome(() => run('set_n', set(1, 2)))
    const waits = await Promise.race([other.then(() => false), sleep(1000, true)])
    return { second_waits: waits, first_commit: await outcome(() => t.commit()), second: await other }
  })
  return { ...out, k: await k(1) }
})
on('concurrent.deadlock', async () => {
  await numbers(2)
  const out = await session(x => session(async y => {
    const [t, u] = [await x.beginTransaction(), await y.beginTransaction()]
    await t.run(q('set_n'), set(1, 1))
    await u.run(q('set_n'), set(2, 2))
    const cross = (tx, p, wait) => outcome(async () => {
      await sleep(wait)
      await tx.run(q('set_n'), p)
      await tx.commit()
    })
    return Promise.all([cross(t, set(2, 1), 0), cross(u, set(1, 2), 500)])
  }))
  const failed = out.filter(o => o !== 'ok')
  return { failed: failed.length, error: failed[0] ?? null, same_winner: (await k(1)).int === (await k(2)).int }
})
on('concurrent.write_skew', async () => {
  await numbers(2)
  return session(x => session(async y => {
    const [t, u] = [await x.beginTransaction(), await y.beginTransaction()]
    return {
      first_read: await k(1, t),
      second_read: await k(2, u),
      first_write: await outcome(() => t.run(q('set_n'), set(2, 1))),
      second_write: await outcome(() => u.run(q('set_n'), set(1, 1))),
      first_commit: await outcome(() => t.commit()),
      second_commit: await outcome(() => u.commit())
    }
  }))
})

// Managed transactions, and the other phases

on('retry.managed', async () => {
  await numbers(2)
  let attempts = 0
  let arrived = 0
  let open
  const gate = new Promise(resolve => { open = resolve })
  const crossing = (i, j, wait) => {
    let first = true
    return outcome(() => session(x => x.executeWrite(async t => {
      attempts++
      await t.run(q('set_n'), set(i, i))
      if (first) {
        first = false
        if (++arrived === 2) open()
        await gate
        await sleep(wait)
      }
      await t.run(q('set_n'), set(j, i))
    })))
  }
  const outcomes = await Promise.all([crossing(1, 2, 0), crossing(2, 1, 500)])
  return { outcomes, attempts, same_winner: (await k(1)).int === (await k(2)).int }
})
on('retry.client_error', async () => {
  let attempts = 0
  const out = await session(x => outcome(() => x.executeWrite(t => { attempts++; return t.run(q('syntax_error')) })))
  return { attempts, failed: out !== 'ok' }
})
on('retry.unmanaged_error', async () => {
  let attempts = 0
  await session(x => outcome(() => x.executeWrite(async t => {
    attempts++
    await t.run(q('insert_n'), insert(1))
    throw new RangeError()
  })))
  return { attempts, stored: await count() }
})

on('noauth.none', () => login(none))
on('noauth.basic', () => login(basic('anyone', 'anything')))
on('generated.values', () => session(async x => {
  const values = []
  const changed = []
  for (const [i, v] of inputs.generated_values.entries()) {
    const got = await attempt(async () => norm.value((await x.run(q('echo'), { v: toDriver(v) })).records[0].get(0)))
    if (JSON.stringify(got) !== JSON.stringify(new Norm().value(toDriver(v)))) changed.push(i)
    values.push(got)
  }
  return { values, changed }
}))
on('generated.graph', () => session(async x => {
  for (const key of ['nodes', 'edges']) {
    const all = inputs.generated_graph[key].map(r => toDriver({ map: r }))
    await x.run(q('generated_' + key), { rows: all })
  }
  return { nodes: await rows(x, 'generated_read_nodes'), edges: await rows(x, 'generated_read_edges'), degree: await rows(x, 'generated_read_degree') }
}))

async function main () {
  const results = {}
  const known = Object.keys(catalogue.scenarios).filter(x => !catalogue.not_possible[x]?.javascript)
  const differ = [...known.filter(x => !(x in scenarios)), ...Object.keys(scenarios).filter(x => !known.includes(x))]
  if (differ.length) throw new Error(`javascript suite and scenarios.json differ: ${differ}`)
  for (const [name, v] of Object.entries(inputs.values)) scenarios[`value.param.${name}`] = parameter(v)
  for (const [name, why] of Object.entries(catalogue.not_possible)) {
    if (why.javascript && a.phase === 'auth' && name.startsWith(a.only ?? '')) results[name] = { not_possible: why.javascript }
  }
  let broken = 0
  for (const [name, f] of Object.entries(scenarios)) {
    if ((catalogue.scenarios[name]?.phase ?? 'auth') !== a.phase || !name.startsWith(a.only ?? '')) continue
    const at = performance.now()
    try {
      norm = new Norm()
      if (a.phase !== 'noauth') await wipe()
      results[name] = await f()
    } catch (e) {
      if (e instanceof NotInDialect) {
        results[name] = { not_in_dialect: e.message }
        continue
      }
      // A broken scenario is a result too.
      console.error(`javascript: ${name} is broken: ${a.only ? e.stack : e}`)
      broken++
      results[name] = { broken: scrub(String(e)).slice(0, 600) }
    }
    if (since(at) > 5) console.error(`javascript: ${name} took ${since(at).toFixed(1)} s`)
  }
  if (a.phase !== 'noauth') await wipe()
  await d.close()
  writeFileSync(a.out, JSON.stringify(results) + '\n')
  console.log(`javascript ${version}: ${Object.keys(results).length} scenarios of phase ${a.phase}, ${broken} broken`)
}

await main()
