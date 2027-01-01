import test, {assert} from './support/test.mjs';
import {fixture} from './worker-fixture.mjs';
import {buildMemoryIndex} from '../src/shared/memory-index.ts';
import {beforeStatement} from './search-projection.test.mjs';

const LONG_PROMPT = '検索APIでD1の負荷が高い原因を調査して、記憶整理コマンドと東京の設計メモ、Orion transport の検証手順、CAFÉ evidence と İstanbul の分類も確認して最適化して';

const legacyFor = (sql) => beforeStatement(sql);

test('index and topic matching keeps legacy rows and order while reading far fewer rows', { timeout: 120_000 }, async () => {
  const f = fixture();
  try {
    const titles = ['検索APIの負荷 調査', '記憶整理 コマンド', 'CAFÉ 東京 Evidence', 'İstanbul transport', 'Orion 設計', '負荷 試験 手順', 'plain note'];
    const ids = [];
    for (let i = 0; i < 90; i++) {
      const title = `${titles[i % titles.length]} ${i % 4}`;
      const memoryIndex = i % 5 === 4 ? { version: 'legacy' } : i % 11 === 10 ? { version: 2, title } : i % 7 === 6 ? undefined : buildMemoryIndex({ title, request: `${title} の説明`, sourceUpdatedAt: '2026-10-01T00:00:00Z' });
      const r = await f.api('/v3/documents', { containerTag: ['space-a', 'space-b', 'space-c'][i % 3], content: `# ${title}\n本文 ${i} 負荷と D1 の調査 evidence café 東京 alpha`,
        metadata: { title, ...(memoryIndex ? { memoryIndex } : {}), sm_scope: i % 2 ? 'public' : 'private' } });
      assert.equal(r.status, 201, JSON.stringify(r.body));
      ids.push(r.body.id);
    }
    await f.drain();
    f.db.prepare("UPDATE memories SET updated_at = CASE WHEN rowid % 3 = 0 THEN '2026-10-02T00:00:00.000Z' ELSE updated_at END, topic_revision = 'r1'").run();
    const topic = f.db.prepare('INSERT INTO memory_topics (memory_id, source_revision, topic, topic_key, created_at) VALUES (?, ?, ?, ?, ?)');
    ids.forEach((id, i) => {
      topic.run(id, i % 6 === 0 ? 'stale' : 'r1', ['Validation', 'ÉCOLE 分類', 'Transport', 'D1 最適化'][i % 4], `k-${i % 4}`, '2026-10-01T00:00:00Z');
      if (i % 3 === 0) topic.run(id, 'r1', 'Unicode İ topic', 'k-extra', '2026-10-01T00:00:00Z');
    });
    f.db.prepare("UPDATE memories SET is_forgotten = 1 WHERE id = ?").run(ids[5]);
    f.env.AI_ENRICHMENT_MODE = 'on';
    f.env.MEMORY_VECTORS.query = async () => ({ matches: [], count: 0 });

    const captured = [];
    f.DB.hooks.all = (sql, values) => { if (legacyFor(sql)) captured.push({ sql, values }); };
    const kinds = new Set();
    const bodies = [];
    for (const q of ['検索APIの負荷を減らす方法は？（D1）', 'evidence café 東京 alpha', 'ecole validation', 'istanbul İstanbul', '最適化', 'これ それ', 'Orion transport plain',
      LONG_PROMPT])
      for (const scope of [{ allContainers: true }, { containerTag: 'space-b' }, { allContainers: true, filters: { AND: [{ key: 'sm_scope', filterType: 'metadata', value: 'public' }] } }])
        for (const indexOnly of [true, false]) bodies.push({ q, limit: 40, indexOnly, ...scope });
    let legacyRows = 0, currentRows = 0;
    const violations = [];
    const byKind = {};
    for (const body of bodies) {
      captured.length = 0;
      const response = await f.api('/v4/search', body);
      assert.equal(response.status, 200, JSON.stringify(response.body));
      for (const statement of captured) {
        const legacy = legacyFor(statement.sql);
        assert.ok(legacy, statement.sql);
        kinds.add(legacy.kind);
        const current = f.db.storage.sql.exec(statement.sql, ...statement.values);
        const currentIds = current.toArray().map((row) => row.id);
        const old = f.db.storage.sql.exec(legacy.sql, ...statement.values);
        const oldIds = old.toArray().map((row) => row.id);
        assert.deepEqual(currentIds, oldIds, `${legacy.kind} ${JSON.stringify(body)}`);
        legacyRows += old.rowsRead; currentRows += current.rowsRead;
        const tally = byKind[`${legacy.kind} ${body.q.slice(0, 12)}`] ??= { current: 0, legacy: 0 };
        tally.current += current.rowsRead; tally.legacy += old.rowsRead;
        if (current.rowsRead > old.rowsRead) violations.push(`${legacy.kind} ${JSON.stringify(body)} rows ${current.rowsRead} > ${old.rowsRead}`);
      }
    }
    assert.deepEqual([...kinds].sort(), ['fts', 'indexed', 'instr']);
    console.log(JSON.stringify({ event: 'search_rows_read', current: currentRows, legacy: legacyRows, byKind, violations }));
    assert.deepEqual(violations, [], 'rows read must not exceed the pre-0014 statements');
    assert.ok(currentRows * 3 < legacyRows * 2, `rowsRead current=${currentRows} legacy=${legacyRows}`);
    const longPrompt = byKind[`indexed ${LONG_PROMPT.slice(0, 12)}`];
    assert.ok(longPrompt.current * 3 < longPrompt.legacy * 2, JSON.stringify(longPrompt));
  } finally { f.DB.hooks.all = undefined; await f.drain(); }
});

test('active checkpoint topics are read once per row while mixing indexed and unindexed checkpoints', async () => {
  const f = fixture();
  try {
    const timestamp = '2026-10-01T00:00:00.000Z';
    const ids = [];
    for (let i = 0; i < 4; i++) {
      const title = `Nebula checkpoint ${i}`;
      const r = await f.api('/v3/documents', { containerTag: 'checkpoints', customId: `checkpoint-${i}`, content: `# ${title}\nNebula evidence ${i}`,
        metadata: { title, sm_consolidation: true, ...(i % 2 ? {} : { memoryIndex: buildMemoryIndex({ title, request: title, sourceUpdatedAt: timestamp }) }) } });
      assert.equal(r.status, 201, JSON.stringify(r.body));
      ids.push(r.body.id);
    }
    await f.drain();
    f.db.prepare("UPDATE memories SET topic_revision = 'r1'").run();
    const topic = f.db.prepare('INSERT INTO memory_topics (memory_id, source_revision, topic, topic_key, created_at) VALUES (?, ?, ?, ?, ?)');
    ids.forEach((id, i) => {
      topic.run(id, 'r1', `Nebula topic ${i}`, `k-${i}`, timestamp);
      f.db.prepare(`INSERT INTO memory_consolidation_projects (project_key, source_container_tag, revision, created_at, updated_at) VALUES (?, 'checkpoints', 1, ?, ?)`)
        .run(`project-${i}`, timestamp, timestamp);
      f.db.prepare(`INSERT INTO memory_consolidations (id, project_key, memory_id, revision, status, created_at, updated_at) VALUES (?, ?, ?, 1, 'active', ?, ?)`)
        .run(`consolidation-${i}`, `project-${i}`, id, timestamp, timestamp);
    });
    const reads = [];
    f.DB.hooks.all = (sql, values) => { if (sql.includes('FROM memory_topics AS mt')) reads.push(...values); };
    const response = await f.api('/v4/search', { q: 'nebula', containerTag: 'checkpoints', indexOnly: true, limit: 10 });
    assert.equal(response.status, 200, JSON.stringify(response.body));
    const returned = new Set(response.body.results.map((row) => row.id));
    for (const id of ids) assert.ok(returned.has(id), `checkpoint ${id} missing`);
    for (const row of response.body.results) {
      const stored = f.db.prepare(`SELECT topic FROM memory_topics WHERE memory_id = ? ORDER BY topic_key`).all(row.id).map((entry) => entry.topic);
      assert.deepEqual(row.topics, stored, row.id);
    }
    for (const id of ids) assert.equal(reads.filter((value) => value === id).length, 2, `${id} topic reads`);
  } finally { f.DB.hooks.all = undefined; await f.drain(); }
});
