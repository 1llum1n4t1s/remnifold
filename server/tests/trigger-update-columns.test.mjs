import test, { assert } from './support/test.mjs';
import { fixture, migrations } from './worker-fixture.mjs';
import worker from '../src/index.ts';

const migration = (prefix) => migrations.find((item) => item.name.startsWith(prefix)).sql;
const identity = { sessionId: 'session-1', turn: 1, part: 1, parts: 1, sm_project_id: 'project' };

const variant = async (body, extra = {}) => {
  const hash = [...new Uint8Array(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(body)))].map((byte) => byte.toString(16).padStart(2, '0')).join('');
  const metadata = { ...identity, title: 'Decision', captureVersion: 2, ...extra };
  metadata.captureKey = `${metadata.sessionId}:${metadata.turn}:${hash}:1:${hash.slice(0, 16)}`;
  return { metadata, content: `# ${metadata.title}\n\n${body}` };
};
const payload = (batch) => ({ batchId: batch.batchId,
  summaries: [{ ref: 's', title: 'Decision', topic: 'Evidence', content: 'The complete verified decision follows from all important reasons.', sources: batch.sources.map((source) => source.id) }],
  coverage: batch.sources.map((source) => ({ id: source.id, revision: source.revision, status: 'complete', summaries: ['s'] })) });

const UUID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}|\b[0-9a-f]{64}\b|\b[0-9a-f]{32}\b/g;
const TIME = /\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?Z/g;
function snapshot(f) {
  const tables = f.db.prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' AND name NOT LIKE '_cf_%' AND name NOT LIKE 'memories_fts%' AND name NOT IN ('memory_embedding_retries', 'memory_extraction_retries', 'memory_extraction_retry_slot') ORDER BY name").all().map((row) => row.name);
  const dump = {};
  for (const name of tables) {
    let rows;
    try { rows = f.db.prepare(`SELECT rowid AS _rowid, * FROM "${name}" ORDER BY rowid`).all(); } catch { rows = f.db.prepare(`SELECT * FROM "${name}"`).all(); }
    dump[name] = rows;
  }
  for (const term of ['alpha', 'unique', 'edited', 'space']) dump[`fts:${term}`] = f.db.prepare('SELECT rowid FROM memories_fts WHERE memories_fts MATCH ? ORDER BY rowid').all(term);
  f.db.exec("INSERT INTO memories_fts(memories_fts, rank) VALUES('integrity-check', 1)");
  const ids = new Map();
  const symbol = (kind) => (value) => ids.has(value) ? ids.get(value) : (ids.set(value, `${kind}${ids.size}`), ids.get(value));
  return JSON.stringify(dump).replace(UUID, symbol('U')).replace(TIME, 'T').replace(/"source_date":[\d.]+/g, '"source_date":"J"');
}

function wipe(f) {
  f.db.close();
}

async function scenario(f) {
  const steps = [];
  const mark = (name) => steps.push([name, snapshot(f)]);
  const save = async (body) => { const response = await f.api('/v3/documents', body); assert.ok(response.status < 300, JSON.stringify(response.body)); await f.drain(); return response.body.id; };
  const row = (id) => f.db.prepare('SELECT * FROM memories WHERE id = ?').get(id);
  f.env.AI_ENRICHMENT_MODE = 'on';
  const a = await save({ containerTag: 'memories', customId: 'plain-a', content: 'alpha unique body', metadata: { title: 'A', sm_project_id: 'project' } });
  const b = await save({ containerTag: 'memories', customId: 'plain-b', content: 'bravo unique body', metadata: { title: 'B', sm_project_id: 'project' } });
  const c = await save({ containerTag: 'space-b', customId: 'plain-c', content: 'charlie unique body', metadata: { title: 'C' } });
  mark('insert');
  await save({ containerTag: 'memories', customId: 'plain-a', content: 'alpha unique edited body', metadata: { title: 'A', sm_project_id: 'project' } });
  await save({ containerTag: 'memories', customId: 'plain-b', content: 'bravo unique body', metadata: { title: 'B2', sm_project_id: 'project', extra: 1 } });
  await save({ containerTag: 'space-b', customId: 'plain-c', content: 'charlie unique body', metadata: { title: 'C' } });
  mark('upsert');
  assert.equal((await f.api(`/v3/documents/${b}`, { content: 'bravo unique edited body' }, 'PATCH')).status, 200);
  await f.drain();
  mark('patch');
  f.db.prepare("UPDATE memories SET vector_status = 'indexed', vector_mutation_id = 'm1', vector_attempted_at = '2026-01-01T00:00:00.000Z' WHERE id = ?").run(a);
  f.db.prepare("UPDATE memories SET embedding_status = 'failed', enrichment_error = 'x', fact_status = 'failed' WHERE id = ?").run(b);
  mark('state');
  f.db.prepare("UPDATE memories SET topic_revision = 'revision-x' WHERE id = ?").run(c);
  f.db.prepare("UPDATE memories SET updated_at = '2026-02-02T00:00:00.000Z' WHERE id = ?").run(b);
  f.db.prepare("UPDATE memories SET created_at = '2026-01-02T00:00:00.000Z' WHERE id = ?").run(a);
  f.db.prepare("INSERT INTO container_tags(tag, name, created_at, updated_at) VALUES ('space-c', 'space-c', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z')").run();
  f.db.prepare("UPDATE memories SET container_tag = 'space-c' WHERE id = ?").run(c);
  mark('columns');
  f.db.prepare('DELETE FROM memory_topics WHERE memory_id = ?').run(a);
  f.db.prepare("INSERT INTO memory_topics(memory_id, source_revision, topic, topic_key, created_at) VALUES (?, ?, 'Replaced', 'replaced', '2026-01-01T00:00:00.000Z')").run(a, row(a).topic_revision ?? '');
  f.db.prepare("UPDATE memory_topics SET topic = 'Renamed' WHERE memory_id = ?").run(a);
  mark('topics');
  assert.equal((await f.api('/v4/memories', { containerTag: 'memories', documentId: a }, 'DELETE')).status, 200);
  await f.drain();
  mark('forget');
  await save({ containerTag: 'memories', customId: 'plain-a', content: 'alpha unique edited body', metadata: { title: 'A', sm_project_id: 'project' } });
  mark('revive');
  f.db.prepare('UPDATE memories SET is_forgotten = 1 WHERE id = ?').run(b);
  f.db.prepare('UPDATE memories SET is_forgotten = 0 WHERE id = ?').run(b);
  mark('toggle');
  const first = await variant('First independent conclusion.');
  const second = await variant('Second unresolved contradictory conclusion.');
  const ids = [await save({ containerTag: 'memories', content: first.content, metadata: first.metadata }), await save({ containerTag: 'memories', content: second.content, metadata: second.metadata })];
  mark('conflict');
  const prepared = await f.api('/v4/organize/prepare', { sourceIds: ids });
  assert.equal(prepared.status, 200, JSON.stringify(prepared.body));
  assert.equal((await f.api('/v4/organize/commit', payload(prepared.body))).status, 200);
  await f.drain();
  mark('organize');
  assert.equal((await f.api(`/v3/documents/${ids[0]}`, { content: `${first.content} edited` }, 'PATCH')).status, 200);
  await f.drain();
  mark('source-edit');
  assert.equal((await f.api('/v4/memories', { containerTag: 'memories', documentId: ids[1] }, 'DELETE')).status, 200);
  await f.drain();
  mark('conflict-forget');
  for (const id of [c, ids[0]]) assert.equal((await f.api(`/v3/documents/${id}`, undefined, 'DELETE')).status, 204);
  await f.drain();
  mark('hard-delete');
  return steps;
}

let explained = 0;
const hasProgram = (f, sql, ...values) => f.db.storage.sql.exec(`EXPLAIN /* ${++explained} */ ${sql}`, ...values).toArray().some((instruction) => instruction.opcode === 'Program');

for (const recursive of [false, true]) {
  test(`0016/0017 keep every table and full-text match identical with recursive_triggers ${recursive ? 'ON' : 'OFF'}`, { timeout: 120_000 }, async () => {
    const runs = {};
    for (const [state, options] of [['0015', { beforeMigration: '0016_' }], ['0017', {}]]) {
      const f = fixture(options);
      try {
        f.db.exec(`PRAGMA recursive_triggers = ${recursive ? 'ON' : 'OFF'}`);
        if (state === '0017') {
          const names = f.db.prepare("SELECT name FROM sqlite_master WHERE type = 'index' AND name IN ('idx_memories_custom_id', 'idx_memories_vector_sweep') ORDER BY name").all().map((row) => row.name);
          assert.deepEqual(names, ['idx_memories_custom_id', 'idx_memories_vector_sweep']);
        }
        runs[state] = await scenario(f);
      } finally { await f.drain(); wipe(f); }
    }
    assert.deepEqual(runs['0017'].map(([name]) => name), runs['0015'].map(([name]) => name));
    runs['0017'].forEach(([name, state], index) => {
      if (state !== runs['0015'][index][1]) {
        const before = runs['0015'][index][1], after = state;
        let at = 0;
        while (before[at] === after[at]) at++;
        assert.ok(false, `step ${name} differs at ${at}: before ${before.slice(Math.max(0, at - 160), at + 160)} / after ${after.slice(Math.max(0, at - 160), at + 160)}`);
      }
    });
    const finalState = JSON.parse(runs['0017'].at(-1)[1]);
    assert.ok(Object.values(finalState).flat().length > 20 && finalState.memory_organization_summaries.length > 0 && finalState.facts.length > 0);
  });
}

test('0016 triggers are column-limited with unchanged bodies, keep their relative order, and skip expansion for state-only updates', { timeout: 60_000 }, async () => {
  const names = ['memories_after_update', 'memory_organization_source_update', 'memory_organization_capture_conflict_update', 'memory_search_projection_memory_update'];
  const columns = {
    memories_after_update: ['content', 'container_tag'],
    memory_organization_source_update: ['content', 'metadata_json', 'container_tag', 'topic_revision', 'is_forgotten', 'status'],
    memory_organization_capture_conflict_update: ['content', 'metadata_json', 'container_tag', 'is_forgotten'],
    memory_search_projection_memory_update: ['metadata_json', 'topic_revision', 'is_forgotten', 'container_tag', 'created_at', 'updated_at', 'id'],
  };
  const f = fixture({ beforeMigration: '0016_' });
  try {
    const read = () => Object.fromEntries(f.db.prepare("SELECT name, sql FROM sqlite_master WHERE type = 'trigger' AND tbl_name = 'memories' ORDER BY rowid").all().map((row) => [row.name, row.sql]));
    const before = read();
    const order = (triggers) => f.db.prepare("SELECT name FROM sqlite_master WHERE type = 'trigger' AND tbl_name = 'memories' ORDER BY rowid").all().map((row) => row.name).filter((name) => names.includes(name));
    const orderBefore = order();
    const state = [["UPDATE memories SET vector_status = 'queued', vector_mutation_id = ?, vector_attempted_at = ? WHERE id = ?", 'm', 't', 'x'],
      ["UPDATE memories SET embedding_status = 'processing', vector_status = 'pending', vector_mutation_id = NULL, vector_attempted_at = NULL WHERE id = ?", 'x'],
      ["UPDATE memories SET embedding_json = ?, enrichment_error = ?, embedded_at = ?, fact_status = 'done', topic_status = 'done' WHERE id = ?", 'e', null, 't', 'x']];
    const bodies = [["UPDATE memories SET content = ? WHERE id = ?", 'c', 'x'], ["UPDATE memories SET metadata_json = ?, updated_at = ? WHERE id = ?", '{}', 't', 'x'],
      ["UPDATE memories SET is_forgotten = 1, status = 'superseded', vector_status = 'pending' WHERE id = ?", 'x'], ["UPDATE memories SET topic_revision = ? WHERE id = ?", 'r', 'x'],
      ["UPDATE memories SET container_tag = ? WHERE id = ?", 'space', 'x']];
    for (const [sql, ...values] of state) assert.ok(hasProgram(f, sql, ...values), `before 0016: ${sql}`);
    f.db.exec(migration('0016_'));
    const after = read();
    assert.deepEqual(order(), orderBefore, 'relative order of the four triggers is preserved');
    for (const name of names) {
      const stripped = after[name].replace(/AFTER UPDATE OF [a-z_, ]+ ON memories/, 'AFTER UPDATE ON memories');
      assert.equal(stripped, before[name], `${name} body and WHEN are unchanged`);
      const found = /AFTER UPDATE OF ([a-z_, ]+) ON memories/.exec(after[name])?.[1].split(', ');
      assert.deepEqual(found, columns[name]);
      const when = after[name].slice(0, after[name].indexOf('\nBEGIN'));
      const compared = [...when.matchAll(/(?:OLD|NEW|old|new)\.([a-z_]+)\s+IS\s+NOT\s+(?:NEW|new)\./g)].map((match) => match[1]).filter((column) => column !== 'rowid');
      assert.deepEqual([...new Set(compared)].sort(), [...columns[name]].sort());
    }
    for (const [sql, ...values] of state) assert.ok(!hasProgram(f, sql, ...values), `after 0016 (no trigger expansion): ${sql}`);
    for (const [sql, ...values] of bodies) assert.ok(hasProgram(f, sql, ...values), `after 0016 (trigger expanded): ${sql}`);
  } finally { await f.drain(); f.db.close(); }
});

test('0017 indexes change only the reconcile indexed branch and the reuse lookup plans', { timeout: 120_000 }, async () => {
  const f = fixture({ beforeMigration: '0016_' });
  try {
    f.env.AI_ENRICHMENT_MODE = 'on';
    f.env.MEMORY_VECTORS.describe = async () => ({ vectorCount: 0 });
    const captured = [];
    const capture = (sql, values) => captured.push({ sql, values });
    Object.assign(f.DB.hooks, { all: capture, first: capture });
    const metadata = { captureVersion: 2, captureKey: 'reuse-key', sm_project_id: 'project', sessionId: 'session-1', turn: 1, part: 1, parts: 1 };
    const body = { containerTag: 'memories', customId: 'codex-turn-v2:reuse-key', content: 'alpha unique body', metadata };
    for (let i = 0; i < 6; i++) {
      assert.equal((await f.api('/v3/documents', { containerTag: i % 2 ? 'space-a' : 'memories', customId: `doc-${i}`, content: `alpha unique ${i}`, metadata: { title: `T${i}` } })).status, 201);
    }
    assert.equal((await f.api('/v3/documents', body)).status, 201);
    await f.drain();
    f.db.prepare("UPDATE memories SET vector_status = 'indexed' WHERE custom_id = 'doc-1'").run();
    captured.length = 0;
    f.env.MEMORY_VECTORS.query = async () => ({ matches: [], count: 0 });
    assert.equal((await f.api('/v4/search', { q: 'alpha unique', allContainers: true, limit: 5 })).status, 200);
    f.env.MEMORY_VECTORS.query = async () => { throw new Error('vector-unavailable'); };
    assert.equal((await f.api('/v4/search', { q: 'alpha unique', containerTag: 'memories', limit: 5 })).status, 200);
    assert.equal((await f.api('/v3/documents', { containerTag: 'memories', customId: 'doc-0', content: 'alpha unique 0 again', metadata: { title: 'again' } })).status, 201);
    assert.equal((await f.api('/v3/documents', { ...body, reuseExistingCapture: true })).status, 201);
    assert.equal((await f.api('/v4/vector-status', undefined, 'GET')).status, 200);
    worker.scheduled({ cron: '*/5 * * * *' }, f.env, f.ctx);
    await f.drain();
    const kinds = {
      semanticFallback: (sql) => /embedding_json IS NOT NULL\s+AND vector_status IN/.test(sql),
      semanticFullFallback: (sql) => /embedding_json IS NOT NULL\s+ORDER BY updated_at DESC LIMIT/.test(sql),
      containerCustom: (sql) => /m\.container_tag=\? AND m\.custom_id=\?/.test(sql),
      count: (sql) => /GROUP BY vector_status/.test(sql),
      containers: (sql) => /SELECT DISTINCT container_tag/.test(sql),
      reuse: (sql) => /WHERE custom_id = \?\s+AND is_forgotten = 0/.test(sql),
      reconcile: (sql) => /vector_status <> 'indexed'/.test(sql) && /UNION ALL/.test(sql),
    };
    const statements = {};
    for (const [kind, matches] of Object.entries(kinds)) {
      const found = captured.filter(({ sql }) => matches(sql));
      assert.ok(found.length > 0, `statement captured: ${kind}`);
      if (kind === 'reconcile') {
        const parts = found[0].sql.split(/\n\s*UNION ALL\n/);
        assert.equal(parts.length, 2, 'reconcile has exactly two branches');
        statements.reconcileOther = { sql: parts[0], values: [] };
        statements.reconcileIndexed = { sql: parts[1], values: [] };
      } else statements[kind] = found[0];
    }
    const plan = ({ sql, values }) => f.db.storage.sql.exec(`EXPLAIN QUERY PLAN /* ${++explained} */ ${sql}`, ...values).toArray().map((row) => row.detail);
    const before = Object.fromEntries(Object.entries(statements).map(([kind, statement]) => [kind, plan(statement)]));
    f.db.exec(migration('0016_'));
    f.db.exec(migration('0017_'));
    const after = Object.fromEntries(Object.entries(statements).map(([kind, statement]) => [kind, plan(statement)]));
    const changed = Object.keys(statements).filter((kind) => JSON.stringify(before[kind]) !== JSON.stringify(after[kind])).sort();
    assert.deepEqual(changed, ['reconcileIndexed', 'reuse'], JSON.stringify({ before, after }));
    assert.ok(after.reconcileIndexed.some((detail) => detail.includes('idx_memories_vector_sweep')), JSON.stringify(after.reconcileIndexed));
    assert.ok(after.reuse.some((detail) => detail.includes('idx_memories_custom_id')), JSON.stringify(after.reuse));
    assert.ok(!before.reuse.some((detail) => detail.includes('idx_memories_custom_id')));
    console.log(JSON.stringify({ event: 'trigger_update_columns_plans', before, after }));
  } finally { await f.drain(); f.db.close(); }
});
