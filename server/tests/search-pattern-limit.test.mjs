import test, { assert } from './support/test.mjs';
import { fixture } from './worker-fixture.mjs';
import { buildMemoryIndex } from '../src/shared/memory-index.ts';

const LIMIT = 50;
const bytes = (value) => new TextEncoder().encode(value).length;

function enforceD1PatternLimit(f) {
  const statements = [];
  f.DB.hooks.all = (sql, values) => {
    if (!sql.includes(' GLOB ?')) return;
    const patterns = values.filter((value) => typeof value === 'string' && value.startsWith('*') && value.endsWith('*'));
    statements.push({ sql, patterns });
    if (patterns.some((pattern) => bytes(pattern) > LIMIT)) throw Error('D1_ERROR: LIKE or GLOB pattern too complex: SQLITE_ERROR');
  };
  return statements;
}

async function search(f, statements, q) {
  statements.length = 0;
  const response = await f.api('/v4/search', { allContainers: true, q, indexOnly: true });
  assert.equal(response.status, 200, JSON.stringify(response.body));
  assert.ok(statements.length > 0, `no GLOB statement for ${q}`);
  const weighted = statements.find(({ sql }) => /GLOB \? THEN \d+ ELSE 0 END/.test(sql));
  assert.ok(weighted, `no weighted GLOB statement for ${q}`);
  for (const { patterns } of statements) assert.deepEqual(patterns, weighted.patterns);
  const weights = [...weighted.sql.matchAll(/GLOB \? THEN (\d+) ELSE 0 END/g)].map((match) => Number(match[1]));
  assert.equal(weights.length, weighted.patterns.length);
  return { response, patterns: weighted.patterns, weights };
}

test('search index patterns stay within the D1 LIKE/GLOB byte limit', async () => {
  const f = fixture();
  try {
    const ascii = 'abcdefghij'.repeat(8);
    const saved = await f.api('/v3/documents', { containerTag: 'space-a', content: `# long\n${ascii}`,
      metadata: { title: ascii, type: 'conversation', memoryIndex: buildMemoryIndex({ title: ascii, request: ascii, sourceUpdatedAt: '2026-10-01T00:00:00Z' }) } });
    assert.equal(saved.status, 201, JSON.stringify(saved.body));
    await f.drain();
    const statements = enforceD1PatternLimit(f);

    const short = await search(f, statements, 'alpha привет');
    assert.deepEqual(short.patterns, ['*alpha*', '*[пП][рР][иИ][вВ][еЕ][тТ]*']);
    assert.deepEqual(short.weights, [5, 6]);
    assert.deepEqual((await search(f, statements, 'a'.repeat(48))).patterns, [`*${'a'.repeat(48)}*`]);
    assert.deepEqual((await search(f, statements, 'a'.repeat(49))).patterns, [`*${'a'.repeat(48)}*`]);

    const long = await search(f, statements, ascii);
    assert.deepEqual(long.patterns, [`*${ascii.slice(0, 48)}*`]);
    assert.deepEqual(long.weights, [12]);
    assert.deepEqual(long.response.body.results.map((row) => row.id), [saved.body.id]);
    assert.ok(statements.some(({ sql }) => sql.includes('WITH fts AS')), 'full-text path');
    await search(f, statements, 'z'.repeat(80));
    assert.ok(statements.some(({ sql }) => sql.includes(') AS lexical')), 'substring path');

    const japanese = 'インフラストラクチャーコミュニケーション';
    const compound = await search(f, statements, japanese);
    assert.deepEqual(compound.patterns, [`*${japanese.slice(0, 16)}*`]);
    assert.deepEqual(compound.weights, [12]);
    assert.equal(bytes(compound.patterns[0]), LIMIT);

    const cyrillic = await search(f, statements, 'программирование'.repeat(2));
    assert.deepEqual(cyrillic.patterns, ['*[пП][рР][оО][гГ][рР][аА][мМ][мМ]*']);
    assert.deepEqual(cyrillic.weights, [12]);
    const mixed = await search(f, statements, `${'a'.repeat(45)}яz`);
    assert.deepEqual(mixed.patterns, [`*${'a'.repeat(45)}*`]);
    const theta = await search(f, statements, 'θ'.repeat(30));
    assert.deepEqual(theta.patterns, [`*${'[θΘϴ]'.repeat(6)}*`]);
  } finally { await f.drain(); f.db.close(); }
});
