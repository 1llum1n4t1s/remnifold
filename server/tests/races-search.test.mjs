import test, { assert } from "./support/test.mjs";
import {
  baseEnvironment, collector, embedding, getDocument, idle, list, reconcile, revisionOf, save, search, seedEmbedding, send,
  withDatabase,
} from "./support/races.mjs";

const OFF = { AI_ENRICHMENT_MODE: "off" };

function indexMetadata(title, overrides = {}) {
  return { version: 1, title, description: "別件の索引", sections: ["別件"], recallable: true, sourceKind: "conversation", ...overrides };
}

// ---- compact projections (indexOnly / list projection) ----

const PROJECTION_METADATA = {
  title: "Projection index",
  filepath: "docs/projection.md",
  memoryIndex: {
    version: 1,
    title: "Projection index",
    description: "Find the compact projection",
    sections: ["Projection"],
    recallable: true,
    sourceKind: "conversation",
  },
  topics: ["Projection"],
};

async function projectionDocument(callback) {
  await withDatabase(async ({ DB }) => {
    const env = baseEnvironment(DB);
    const { id } = await save(env, idle, {
      containerTag: "projection-space",
      customId: "projection-document",
      content: "Projection needle with full private detail.",
      metadata: PROJECTION_METADATA,
    });
    await callback({ env, id });
  });
}

const presence = (object, fields) => Object.fromEntries(fields.map((field) => [field, field in object]));

test("search without indexOnly returns the full content as content and memory", async () => {
  await projectionDocument(async ({ env }) => {
    const { results: [first] } = await search(env, idle, { containerTag: "projection-space", q: "Projection needle" });

    assert.deepEqual(
      { hasDetail: /full private detail/.test(first.content), memoryIsContent: first.memory === first.content },
      { hasDetail: true, memoryIsContent: true },
    );
  });
});

test("search with indexOnly omits the content, memory and summary and keeps the index fields", async () => {
  await projectionDocument(async ({ env, id }) => {
    const { results: [first] } = await search(env, idle, { containerTag: "projection-space", q: "Projection needle", indexOnly: true });
    const kept = ["metadata", "topics", "provenance", "title", "filepath", "containerTag", "createdAt", "updatedAt", "similarity", "score"];

    assert.deepEqual(
      { id: first.id, omitted: presence(first, ["content", "memory", "summary"]), kept: presence(first, kept) },
      { id, omitted: { content: false, memory: false, summary: false }, kept: Object.fromEntries(kept.map((field) => [field, true])) },
    );
  });
});

test("document list without a projection returns the full content in documents and memoryEntries", async () => {
  await projectionDocument(async ({ env }) => {
    const full = await list(env, idle, { containerTag: "projection-space" });

    assert.deepEqual(
      { hasDetail: /full private detail/.test(full.documents[0].content), entryIsContent: full.memoryEntries[0].content === full.documents[0].content },
      { hasDetail: true, entryIsContent: true },
    );
  });
});

test("document list projection index returns a summary without content, enrichment or memoryEntries", async () => {
  await projectionDocument(async ({ env, id }) => {
    const index = await list(env, idle, { containerTag: "projection-space", projection: "index" });

    assert.deepEqual(
      {
        id: index.documents[0].id,
        summaryHasNeedle: /Projection needle/.test(index.documents[0].summary),
        omitted: presence(index.documents[0], ["content", "enrichment"]),
        hasMemoryEntries: "memoryEntries" in index,
      },
      { id, summaryHasNeedle: true, omitted: { content: false, enrichment: false }, hasMemoryEntries: false },
    );
  });
});

test("document list projection ids returns only the IDs", async () => {
  await projectionDocument(async ({ env, id }) => {
    const ids = await list(env, idle, { containerTag: "projection-space", projection: "ids" });

    assert.deepEqual({ documents: ids.documents, hasMemoryEntries: "memoryEntries" in ids }, { documents: [{ id }], hasMemoryEntries: false });
  });
});

test("document list projection capture returns the IDs with their metadata", async () => {
  await projectionDocument(async ({ env, id }) => {
    const capture = await list(env, idle, { containerTag: "projection-space", projection: "capture" });

    assert.deepEqual(
      { documents: capture.documents, hasMemoryEntries: "memoryEntries" in capture },
      { documents: [{ id, metadata: PROJECTION_METADATA }], hasMemoryEntries: false },
    );
  });
});

test("document list rejects an unknown projection with 400", async () => {
  await projectionDocument(async ({ env }) => {
    const response = await send(env, idle, "/v3/documents/list", { projection: "unknown" });

    assert.equal(response.status, 400);
  });
});

test("search rejects a non-boolean indexOnly with 400", async () => {
  await projectionDocument(async ({ env }) => {
    const response = await send(env, idle, "/v4/search", { containerTag: "projection-space", indexOnly: "yes" });

    assert.equal(response.status, 400);
  });
});

test("indexOnly search of a legacy document summarizes the matching tail without content", async () => {
  await withDatabase(async ({ DB }) => {
    const env = baseEnvironment(DB);
    const legacy = await save(env, idle, {
      containerTag: "legacy-summary-space",
      customId: "legacy-tail",
      content: `${"old prefix ".repeat(700)}\n# Tail heading\nTailNeedle appears near the end.`,
    });

    const { results: [first] } = await search(env, idle, { containerTag: "legacy-summary-space", q: "TailNeedle", indexOnly: true });

    assert.deepEqual(
      {
        id: first.id,
        omitted: presence(first, ["content", "memory", "summary"]),
        indexVersion: first.metadata.memoryIndex.version,
        indexTitle: first.metadata.memoryIndex.title,
        excerptHasTail: /# Tail heading\nTailNeedle/.test(first.searchExcerpt),
        excerptWithinLimit: first.searchExcerpt.length <= 240,
      },
      {
        id: legacy.id, omitted: { content: false, memory: false, summary: false }, indexVersion: 1, indexTitle: "Tail heading",
        excerptHasTail: true, excerptWithinLimit: true,
      },
    );
  });
});

// ---- FTS ranking ----

async function rankedPair(env) {
  const stronger = await save(env, idle, { containerTag: "bm25-order", customId: "stronger", content: "RankNeedle ".repeat(30) });
  const weaker = await save(env, idle, { containerTag: "bm25-order", customId: "weaker", content: `RankNeedle ${"unrelated padding ".repeat(200)}` });
  const ranked = await search(env, idle, { containerTag: "bm25-order", q: "RankNeedle", limit: 5 });
  return { stronger, weaker, results: ranked.results };
}

test("FTS score ranks the stronger match first with lexical similarity below 0.61", async () => {
  await withDatabase(async ({ DB }) => {
    const { stronger, weaker, results } = await rankedPair(baseEnvironment(DB));

    assert.deepEqual(
      { ids: results.map(({ id }) => id), strongerScoresHigher: results[0].similarity > results[1].similarity, allBelow: results.every(({ similarity }) => similarity < 0.61) },
      { ids: [stronger.id, weaker.id], strongerScoresHigher: true, allBelow: true },
    );
  });
});

test("FTS-only results report the lexical similarity as the similarity and no semantic similarity", async () => {
  await withDatabase(async ({ DB }) => {
    const { results } = await rankedPair(baseEnvironment(DB));

    assert.deepEqual(
      { lexical: results.map(({ lexicalSimilarity }) => lexicalSimilarity), semantic: results[0].semanticSimilarity },
      { lexical: results.map(({ similarity }) => similarity), semantic: null },
    );
  });
});

test("indexOnly prioritizes index and topic hits before body excerpts within one bounded FTS read", async () => {
  await withDatabase(async ({ DB }) => {
    let ftsPages = 0;
    DB.interceptAll((sql, rows) => {
      if (sql.includes("FROM memories_fts")) ftsPages += 1;
      return rows;
    });
    const env = baseEnvironment(DB);
    for (let index = 0; index < 70; index += 1) {
      await save(env, idle, {
        containerTag: "index-crowding",
        customId: `body-only-${index}`,
        content: `${"CrowdingNeedle ".repeat(20)}本文だけの候補 ${index}`,
        metadata: { memoryIndex: indexMetadata(`無関係 ${index}`) },
      });
    }
    const indexed = await save(env, idle, {
      containerTag: "index-crowding",
      customId: "indexed",
      content: `CrowdingNeedle 索引にも一致する候補 ${"padding ".repeat(100)}`,
      metadata: { memoryIndex: indexMetadata("CrowdingNeedle の索引") },
    });
    const topic = await save(env, idle, {
      containerTag: "index-crowding",
      customId: "topic",
      content: `CrowdingNeedle topicにも一致する候補 ${"padding ".repeat(100)}`,
      metadata: { memoryIndex: indexMetadata("別名の索引"), topics: ["CrowdingNeedle topic"] },
    });
    ftsPages = 0;

    const { results } = await search(env, idle, { containerTag: "index-crowding", q: "CrowdingNeedle", limit: 20, indexOnly: true });

    assert.deepEqual(
      {
        firstTwo: results.slice(0, 2).map(({ id }) => id).sort(),
        restHaveExcerpt: results.slice(2).every((result) => result.searchExcerpt?.includes("CrowdingNeedle")),
        withoutContent: results.every((result) => !("content" in result) && !("memory" in result)),
        ftsPages,
      },
      { firstTwo: [indexed.id, topic.id].sort(), restHaveExcerpt: true, withoutContent: true, ftsPages: 1 },
    );
  });
});

async function unicodeIndexSpace(env) {
  const ecole = await save(env, idle, { containerTag: "unicode-index", customId: "ecole", content: "école lexical body", metadata: { memoryIndex: indexMetadata("ÉCOLE deployment") } });
  const athens = await save(env, idle, { containerTag: "unicode-index", customId: "athens", content: "αθήνα lexical body", metadata: { memoryIndex: indexMetadata("別名の索引"), topics: ["ΑΘΉΝΑ"] } });
  return { ecole, athens };
}

test("indexOnly finds a document by its accented index title", async () => {
  await withDatabase(async ({ DB }) => {
    const env = baseEnvironment(DB);
    const { ecole } = await unicodeIndexSpace(env);

    const found = await search(env, idle, { containerTag: "unicode-index", q: "école", indexOnly: true });

    assert.deepEqual(found.results.map(({ id }) => id), [ecole.id]);
  });
});

test("indexOnly finds a document by its Greek topic", async () => {
  await withDatabase(async ({ DB }) => {
    const env = baseEnvironment(DB);
    const { athens } = await unicodeIndexSpace(env);

    const found = await search(env, idle, { containerTag: "unicode-index", q: "αθήνα", indexOnly: true });

    assert.deepEqual(found.results.map(({ id }) => id), [athens.id]);
  });
});

test("indexOnly falls back to exact matching when normalized FTS accepts only an ASCII distractor", async () => {
  await withDatabase(async ({ DB }) => {
    let ftsPages = 0;
    let instrPages = 0;
    DB.interceptAll((sql, rows) => {
      if (sql.includes("FROM memories_fts")) ftsPages += 1;
      if (sql.includes("instr(lower(content)")) instrPages += 1;
      return rows;
    });
    const env = baseEnvironment(DB);
    const target = await save(env, idle, { containerTag: "fts-instr-fallback", customId: "fullwidth-target", content: "ＡＢＣ の設定", metadata: { memoryIndex: indexMetadata("ＡＢＣ の設定") } });
    await save(env, idle, { containerTag: "fts-instr-fallback", customId: "ascii-body-only", content: "ABC の unrelated body", metadata: { memoryIndex: indexMetadata("別件の索引") } });
    ftsPages = 0;
    instrPages = 0;

    const { results } = await search(env, idle, { containerTag: "fts-instr-fallback", q: "ＡＢＣ", indexOnly: true });

    assert.deepEqual(
      { ids: results.map(({ id }) => id), lexical: results[0].lexicalSimilarity, similarity: results[0].similarity, sawFts: ftsPages > 0, sawInstr: instrPages > 0 },
      { ids: [target.id], lexical: 0, similarity: 0, sawFts: true, sawInstr: true },
    );
  });
});

// ---- indexOnly SQL projects v1 content away ----

const V1_CONTENT = "FtsNeedle Qz v1 private body";
const LEGACY_CONTENT = "FtsNeedle Qz legacy body retained for summary";
const BOOLEAN_CONTENT = "FtsNeedle Qz boolean version remains legacy";
const UNKNOWN_CONTENT = "FtsNeedle Qz unknown version remains legacy";

// v1 の索引を持つ記録と、持たない（版が不正な）3 件を保存し、D1 が返す content の列を記録する。
async function contentProjection(DB) {
  const selected = [];
  const fixtureIds = new Set();
  DB.interceptAll((_sql, rows, values) => {
    const fixtureRows = rows.filter((row) => fixtureIds.has(row.id) && Object.hasOwn(row, "content"));
    if (fixtureRows.length > 0) {
      // 後段の全文取得は、選抜済み文書 ID だけを束ねて渡す。候補取得はスコープ等も渡す。
      const hydration = values.length === fixtureIds.size && new Set(values).size === fixtureIds.size &&
        values.every((value) => fixtureIds.has(value));
      selected.push({ hydration, rows: fixtureRows.map(({ id, content }) => ({ id, content })) });
    }
    return rows;
  });
  const env = baseEnvironment(DB);
  const v1 = await save(env, idle, {
    containerTag: "content-projection", customId: "v1", content: V1_CONTENT,
    metadata: { memoryIndex: { version: 1, title: "FtsNeedle Qz index", description: "projection path", sections: [], recallable: true, sourceKind: "conversation" } },
  });
  const legacy = await save(env, idle, { containerTag: "content-projection", customId: "legacy", content: LEGACY_CONTENT });
  const booleanVersion = await save(env, idle, { containerTag: "content-projection", customId: "boolean-version", content: BOOLEAN_CONTENT, metadata: { memoryIndex: { version: true, title: "FtsNeedle Qz boolean" } } });
  const unknownVersion = await save(env, idle, { containerTag: "content-projection", customId: "unknown-version", content: UNKNOWN_CONTENT, metadata: { memoryIndex: { version: "future", title: "FtsNeedle Qz unknown" } } });
  const expectedContent = new Map([[v1.id, ""], [legacy.id, LEGACY_CONTENT], [booleanVersion.id, BOOLEAN_CONTENT], [unknownVersion.id, UNKNOWN_CONTENT]]);
  for (const id of expectedContent.keys()) fixtureIds.add(id);
  const ids = [v1.id, legacy.id, booleanVersion.id, unknownVersion.id];
  const outcome = () => {
    const hydration = selected.filter((record) => record.hydration);
    const candidates = selected.filter((record) => !record.hydration);
    return {
      hydrations: hydration.length,
      hydratedV1Content: hydration[0]?.rows.find((row) => row.id === v1.id)?.content,
      oneResultHasEveryRow: candidates.some(({ rows }) => expectedContent.size === new Set(rows.map(({ id }) => id)).size),
      unexpectedContent: candidates.flatMap(({ rows }) => rows.filter(({ id, content }) => content !== expectedContent.get(id)).map(({ id }) => id)),
    };
  };
  return { env, ids, v1, booleanVersion, unknownVersion, outcome };
}

const PROJECTED = { hydrations: 1, hydratedV1Content: V1_CONTENT, oneResultHasEveryRow: true, unexpectedContent: [] };

test("indexOnly recent listing projects the v1 content away in SQL and hydrates the selected document once", async () => {
  await withDatabase(async ({ DB }) => {
    const { env, outcome } = await contentProjection(DB);

    await send(env, idle, "/v4/search", { containerTag: "content-projection", q: "", indexOnly: true, limit: 10 });

    assert.deepEqual(outcome(), PROJECTED);
  });
});

test("indexOnly lexical search projects the v1 content away in SQL and keeps legacy-version descriptions", async () => {
  await withDatabase(async ({ DB }) => {
    const { env, booleanVersion, unknownVersion, outcome } = await contentProjection(DB);

    const { results } = await search(env, idle, { containerTag: "content-projection", q: "FtsNeedle", indexOnly: true, limit: 10 });

    assert.deepEqual(
      {
        ...outcome(),
        booleanDescription: /boolean version/.test(results.find(({ id }) => id === booleanVersion.id)?.metadata.memoryIndex.description ?? ""),
        unknownDescription: /unknown version/.test(results.find(({ id }) => id === unknownVersion.id)?.metadata.memoryIndex.description ?? ""),
      },
      { ...PROJECTED, booleanDescription: true, unknownDescription: true },
    );
  });
});

test("indexOnly short-word lexical search projects the v1 content away in SQL", async () => {
  await withDatabase(async ({ DB }) => {
    const { env, outcome } = await contentProjection(DB);

    await send(env, idle, "/v4/search", { containerTag: "content-projection", q: "Qz", indexOnly: true, limit: 10 });

    assert.deepEqual(outcome(), PROJECTED);
  });
});

test("indexOnly semantic fallback projects the v1 content away in SQL for every document", async () => {
  await withDatabase(async ({ database, DB }) => {
    const { ids, outcome } = await contentProjection(DB);
    for (const id of ids) seedEmbedding(database, id, embedding(1, 0), "failed");
    const env = baseEnvironment(DB, {
      AI_ENRICHMENT_MODE: "on",
      AI: { run: async () => ({ data: [embedding(1, 0)] }) },
      MEMORY_VECTORS: { query: async () => ({ matches: [], count: 0 }) },
    });

    const { results } = await search(env, idle, { containerTag: "content-projection", q: "MeaningNeedle", indexOnly: true, limit: 10 });

    assert.deepEqual(
      { ...outcome(), results: results.length, semanticSimilarities: results.map((result) => result.semanticSimilarity) },
      { ...PROJECTED, results: 4, semanticSimilarities: [1, 1, 1, 1] },
    );
  });
});

test("indexOnly vector hydration projects the v1 content away in SQL for every Vectorize hit", async () => {
  await withDatabase(async ({ database, DB }) => {
    const { ids, outcome } = await contentProjection(DB);
    for (const id of ids) seedEmbedding(database, id, embedding(1, 0), "indexed");
    const env = baseEnvironment(DB, {
      AI_ENRICHMENT_MODE: "on",
      AI: { run: async () => ({ data: [embedding(1, 0)] }) },
      MEMORY_VECTORS: {
        query: async () => ({
          matches: ids.map((id) => ({ id, score: 0.9, metadata: { topic_revision: revisionOf(database, id) } })),
          count: 4,
        }),
      },
    });

    const { results } = await search(env, idle, { containerTag: "content-projection", q: "VectorNeedle", indexOnly: true, limit: 10 });

    assert.deepEqual(
      { ...outcome(), results: results.length, semanticSimilarities: results.map((result) => result.semanticSimilarity) },
      { ...PROJECTED, results: 4, semanticSimilarities: [0.9, 0.9, 0.9, 0.9] },
    );
  });
});

// ---- list and semantic fallback ----

async function classificationSpace(env, database) {
  const eligible = await save(env, idle, { containerTag: "classification-space", customId: "eligible", content: "Older enrichment target." });
  const excluded = await save(env, idle, { containerTag: "classification-space", customId: "excluded", content: "Newer manual-only target.", metadata: { memoryIndex: { version: 1, title: "Manual only", recallable: false } } });
  database.prepare("UPDATE memories SET created_at = ?, updated_at = ? WHERE id = ?").run("2026-01-01T00:00:00.000Z", "2026-01-01T00:00:00.000Z", eligible.id);
  database.prepare("UPDATE memories SET created_at = ?, updated_at = ? WHERE id = ?").run("2026-02-01T00:00:00.000Z", "2026-02-01T00:00:00.000Z", excluded.id);
  return { eligible, excluded };
}

const UNCLASSIFIED_PAGE = { containerTag: "classification-space", topic: "__unclassified__", projection: "ids", page: 1, limit: 1 };

test("the unclassified list pages through every document including recallable-false rows", async () => {
  await withDatabase(async ({ database, DB }) => {
    const env = baseEnvironment(DB);
    const { excluded } = await classificationSpace(env, database);

    const ordinary = await list(env, idle, UNCLASSIFIED_PAGE);

    assert.deepEqual({ documents: ordinary.documents, totalItems: ordinary.pagination.totalItems }, { documents: [{ id: excluded.id }], totalItems: 2 });
  });
});

test("the enrichment-eligible list skips newer recallable-false rows and advances to older targets", async () => {
  await withDatabase(async ({ database, DB }) => {
    const env = baseEnvironment(DB);
    const { eligible } = await classificationSpace(env, database);

    const eligibleOnly = await list(env, idle, { ...UNCLASSIFIED_PAGE, enrichmentEligible: true });

    assert.deepEqual({ documents: eligibleOnly.documents, totalItems: eligibleOnly.pagination.totalItems }, { documents: [{ id: eligible.id }], totalItems: 1 });
  });
});

async function fallbackSpace(database, DB) {
  const base = baseEnvironment(DB);
  const ids = {};
  for (const [customId, content] of [["indexed", "Archived alpha."], ["failed", "Archived beta."]]) {
    ids[customId] = (await save(base, idle, { containerTag: "fallback-space", customId, content })).id;
    seedEmbedding(database, ids[customId], embedding(1, 0), customId);
  }
  let failVectorQuery = false;
  const env = baseEnvironment(DB, {
    AI_ENRICHMENT_MODE: "on",
    AI: { run: async () => ({ data: [embedding(1, 0)] }) },
    MEMORY_VECTORS: {
      query: async () => {
        if (failVectorQuery) throw new Error("Vectorize unavailable");
        return { matches: [], count: 0 };
      },
    },
  });
  return { ids, env, failQueries: () => { failVectorQuery = true; } };
}

test("semantic fallback scans only unindexed rows after Vectorize succeeds", async () => {
  await withDatabase(async ({ database, DB }) => {
    const { ids, env } = await fallbackSpace(database, DB);

    const found = await search(env, idle, { containerTag: "fallback-space", q: "semantic needle" });

    assert.deepEqual(found.results.map((result) => result.id), [ids.failed]);
  });
});

test("semantic fallback scans every row when Vectorize fails", async () => {
  await withDatabase(async ({ database, DB }) => {
    const { ids, env, failQueries } = await fallbackSpace(database, DB);
    failQueries();

    const found = await search(env, idle, { containerTag: "fallback-space", q: "semantic needle" });

    assert.deepEqual(found.results.map((result) => result.id).sort(), [ids.indexed, ids.failed].sort());
  });
});

test("scope search D1 fallback retains indexed rows when other scopes occupy Vectorize matches", async () => {
  await withDatabase(async ({ database, DB }) => {
    const base = baseEnvironment(DB);
    const target = await save(base, idle, { containerTag: "scope-space", customId: "target-scope", content: "Archived alpha.", metadata: { sm_scope: "target" } });
    const foreign = await save(base, idle, { containerTag: "scope-space", customId: "foreign-scope", content: "Archived beta.", metadata: { sm_scope: "foreign" } });
    for (const id of [target.id, foreign.id]) seedEmbedding(database, id, embedding(1, 0), "indexed");
    const foreignRevision = revisionOf(database, foreign.id);
    const env = baseEnvironment(DB, {
      AI_ENRICHMENT_MODE: "on",
      AI: { run: async () => ({ data: [embedding(1, 0)] }) },
      MEMORY_VECTORS: { query: async () => ({ matches: [{ id: foreign.id, score: 0.99, metadata: { topic_revision: foreignRevision } }], count: 1 }) },
    });

    const found = await search(env, idle, {
      containerTag: "scope-space", q: "semantic needle", filters: { AND: [{ key: "sm_scope", filterType: "metadata", value: "target" }] },
    });

    assert.deepEqual(
      { ids: found.results.map((result) => result.id), similarity: found.results[0].similarity },
      { ids: [target.id], similarity: 0.99 },
    );
  });
});

test("Vectorize hits are hydrated even when the speculative D1 fallback query fails", async () => {
  await withDatabase(async ({ database, DB }) => {
    const { id } = await save(baseEnvironment(DB), idle, { containerTag: "fallback-error", customId: "vector-hit", content: "Stored without lexical query terms." });
    seedEmbedding(database, id, embedding(1, 0), "indexed");
    const revision = revisionOf(database, id);
    let fallbackFailed = false;
    const failingDB = {
      ...DB,
      prepare(sql) {
        // 非表示行がない場合の fallback は状態で絞る（IN 句）ため、本体の SQL を embedding_json の条件で特定する。
        if (sql.includes("embedding_json IS NOT NULL")) {
          return {
            bind() { return this; },
            async all() {
              fallbackFailed = true;
              throw new Error("D1 fallback unavailable");
            },
          };
        }
        return DB.prepare(sql);
      },
    };
    const env = baseEnvironment(failingDB, {
      AI_ENRICHMENT_MODE: "on",
      AI: { run: async () => ({ data: [embedding(1, 0)] }) },
      MEMORY_VECTORS: { query: async () => ({ matches: [{ id, score: 0.98, metadata: { topic_revision: revision } }], count: 1 }) },
    });

    const found = await search(env, idle, { containerTag: "fallback-error", q: "semantic needle" });

    assert.deepEqual(
      { fallbackFailed, id: found.results[0].id, similarity: found.results[0].similarity },
      { fallbackFailed: true, id, similarity: 0.98 },
    );
  });
});

// 埋め込みは、記録の revision が Vectorize の hit と食い違う（古い・欠落）ときだけ D1 から運ぶ。
const HYDRATION_SCENARIOS = [
  { name: "current", revision: "current", hits: ["current"], projected: false, score: 0.8 },
  { name: "stale", revision: "current", hits: ["stale"], projected: true, score: 0 },
  { name: "missing", revision: "current", hits: [null], projected: true, score: 0 },
  { name: "null-as-empty", revision: null, hits: [""], projected: false, score: 0.8 },
  { name: "missing-vs-null", revision: null, hits: [null], projected: true, score: 0 },
  { name: "empty", revision: "", hits: [""], projected: false, score: 0.8 },
  { name: "duplicate-current-first", revision: "current", hits: ["current", "stale"], projected: true, score: 0.8 },
  { name: "duplicate-stale-first", revision: "current", hits: ["stale", "current"], projected: true, score: 0.8 },
];

for (const scenario of HYDRATION_SCENARIOS) {
  test(`vector hydration (${scenario.name}): the embedding is ${scenario.projected ? "transferred" : "not transferred"} and the semantic similarity is ${scenario.score}`, async () => {
    await withDatabase(async ({ database, DB }) => {
      const { id } = await save(baseEnvironment(DB), idle, { containerTag: "revision-projection", customId: scenario.name, content: "Unrelated document." });
      database.prepare("UPDATE memories SET topic_revision = ?, embedding_json = ?, vector_status = 'indexed' WHERE id = ?").run(scenario.revision, JSON.stringify(embedding(0, 1)), id);
      const matches = scenario.hits.map((revision) => ({ id, score: revision === "stale" ? 0.99 : 0.8, ...(revision === null ? {} : { metadata: { topic_revision: revision } }) }));
      const hydrations = [];
      DB.interceptAll((sql, rows) => {
        if (sql.includes("json_each(?) AS hit")) hydrations.push(rows.find((row) => row.id === id)?.embedding_json !== null);
        return rows;
      });
      const env = baseEnvironment(DB, {
        AI_ENRICHMENT_MODE: "on",
        AI: { run: async () => ({ data: [embedding(1, 0)] }) },
        MEMORY_VECTORS: { query: async () => ({ matches, count: matches.length }) },
      });

      const found = await search(env, idle, { containerTag: "revision-projection", q: "SemanticNeedle", limit: 20 });

      assert.deepEqual(
        { hydrations, semanticSimilarity: found.results.find((result) => result.id === id).semanticSimilarity },
        { hydrations: [scenario.projected], semanticSimilarity: scenario.score },
      );
    });
  });
}

// 8文書と重複ヒットを1回の検索で流す。ヒットは1回の D1 呼び出しでまとめて運ばれ、ID ごとの問い合わせにならない。
test("vector hydration of all eight documents runs once and projects embeddings only for stale or missing revisions", async () => {
  await withDatabase(async ({ database, DB }) => {
    const scenarios = HYDRATION_SCENARIOS.map((scenario) => ({ ...scenario }));
    const matches = [];
    for (const scenario of scenarios) {
      const { id } = await save(baseEnvironment(DB), idle, { containerTag: "revision-projection", customId: scenario.name, content: "Unrelated document." });
      scenario.id = id;
      database.prepare("UPDATE memories SET topic_revision = ?, embedding_json = ?, vector_status = 'indexed' WHERE id = ?").run(scenario.revision, JSON.stringify(embedding(0, 1)), id);
      matches.push(...scenario.hits.map((revision) => ({ id, score: revision === "stale" ? 0.99 : 0.8, ...(revision === null ? {} : { metadata: { topic_revision: revision } }) })));
    }
    let calls = 0;
    const projected = {};
    DB.interceptAll((sql, rows) => {
      if (sql.includes("json_each(?) AS hit")) {
        calls++;
        for (const scenario of scenarios) projected[scenario.name] = rows.find((row) => row.id === scenario.id)?.embedding_json !== null;
      }
      return rows;
    });
    const env = baseEnvironment(DB, {
      AI_ENRICHMENT_MODE: "on",
      AI: { run: async () => ({ data: [embedding(1, 0)] }) },
      MEMORY_VECTORS: { query: async () => ({ matches, count: matches.length }) },
    });

    const found = await search(env, idle, { containerTag: "revision-projection", q: "SemanticNeedle", limit: 20 });

    assert.deepEqual(
      {
        calls,
        projected,
        scores: Object.fromEntries(scenarios.map((scenario) => [scenario.name, found.results.find((result) => result.id === scenario.id)?.semanticSimilarity])),
      },
      {
        calls: 1,
        projected: Object.fromEntries(scenarios.map((scenario) => [scenario.name, scenario.projected])),
        scores: Object.fromEntries(scenarios.map((scenario) => [scenario.name, scenario.score])),
      },
    );
  });
});

// ---- recent tasks ----

async function recentTaskSpace(env) {
  const content = "😀あ".repeat(2000);
  const metadata = { type: "conversation", sessionId: "shared", sm_project_id: "project", extra: "large".repeat(8000), sourceTimestamp: "2026-10-20T10:00:00Z", turn: 1, part: 1 };
  const ids = [];
  for (const [index, changes] of [[0, { turn: 1 }], [1, { turn: 2, part: 2 }], [2, { turn: 2, part: 1 }], [3, { sessionId: "older", sourceTimestamp: "2026-10-19T10:00:00Z" }]]) {
    ids.push((await save(env, idle, { containerTag: "memories", content, metadata: { ...metadata, ...changes }, customId: `recent-${index}` })).id);
  }
  return { ids, content, extra: metadata.extra };
}

async function recentPage(env, page) {
  const response = await list(env, idle, { projection: "index", recentTasks: true, page, limit: 1 });
  return { totalItems: response.pagination.totalItems, count: response.documents.length, id: response.documents[0].id, extra: response.documents[0].metadata.extra, summary: response.documents[0].summary };
}

test("recent tasks page 1 holds the newest session's representative with its large metadata and Unicode preview", async () => {
  await withDatabase(async ({ DB }) => {
    const env = baseEnvironment(DB);
    const { ids, content, extra } = await recentTaskSpace(env);

    const page = await recentPage(env, 1);

    assert.deepEqual(page, { totalItems: 2, count: 1, id: ids[2], extra, summary: [...content].slice(0, 300).join("") });
  });
});

test("recent tasks page 2 holds the older session's representative with its large metadata and Unicode preview", async () => {
  await withDatabase(async ({ DB }) => {
    const env = baseEnvironment(DB);
    const { ids, content, extra } = await recentTaskSpace(env);

    const page = await recentPage(env, 2);

    assert.deepEqual(page, { totalItems: 2, count: 1, id: ids[3], extra, summary: [...content].slice(0, 300).join("") });
  });
});

// ---- recallable false ----

const MANUAL_METADATA = { memoryIndex: { version: 1, title: "Manual memory", recallable: false }, topics: ["Manual topic"] };

// AI とベクターを呼ぶ回数を数える環境。recallable: false の文書は、どちらも呼ばない。
async function manualDocument(database, DB) {
  const counts = { ai: 0, vector: 0 };
  const work = collector();
  const env = baseEnvironment(DB, {
    AI_ENRICHMENT_MODE: "on",
    AI: { run: async () => { counts.ai += 1; return { data: [embedding()] }; } },
    MEMORY_VECTORS: {
      getByIds: async () => { counts.vector += 1; return []; },
      upsert: async () => { counts.vector += 1; return { mutationId: "unexpected" }; },
    },
  });
  const saveManual = (content) => send(env, work.ctx, "/v3/documents", { containerTag: "manual-space", customId: "manual-document", content, metadata: MANUAL_METADATA }).then((response) => response.json());
  const first = await saveManual("Manual searchable first version.");
  return { env, counts, work, first, saveManual };
}

test("recallable false: the first save skips enrichment and keeps the explicit topics", async () => {
  await withDatabase(async ({ database, DB }) => {
    const { first } = await manualDocument(database, DB);

    assert.deepEqual(
      { enrichmentStatus: first.enrichmentStatus, topicStatus: first.topicStatus, topics: first.topics },
      { enrichmentStatus: "disabled", topicStatus: "done", topics: ["Manual topic"] },
    );
  });
});

test("recallable false: saving again keeps the ID and still skips enrichment and AI", async () => {
  await withDatabase(async ({ database, DB }) => {
    const { counts, work, first, saveManual } = await manualDocument(database, DB);

    const second = await saveManual("Manual searchable second version.");

    assert.deepEqual(
      { sameId: second.id === first.id, enrichmentStatus: second.enrichmentStatus, scheduled: work.scheduledCount(), aiCalls: counts.ai },
      { sameId: true, enrichmentStatus: "disabled", scheduled: 0, aiCalls: 0 },
    );
  });
});

test("recallable false: the stored document keeps the explicit topics and every enrichment disabled", async () => {
  await withDatabase(async ({ database, DB }) => {
    const { env, first } = await manualDocument(database, DB);

    const stored = await (await getDocument(env, idle, first.id)).json();

    assert.deepEqual(
      { topics: stored.topics, enrichment: { embeddingStatus: stored.enrichment.embeddingStatus, factStatus: stored.enrichment.factStatus, vectorStatus: stored.enrichment.vectorStatus, topicStatus: stored.enrichment.topicStatus } },
      { topics: ["Manual topic"], enrichment: { embeddingStatus: "disabled", factStatus: "disabled", vectorStatus: "disabled", topicStatus: "done" } },
    );
  });
});

test("recallable false: a content patch disables every enrichment status without calling AI", async () => {
  await withDatabase(async ({ database, DB }) => {
    const { env, counts, work, first } = await manualDocument(database, DB);

    const patched = await (await send(env, work.ctx, `/v3/documents/${first.id}`, { content: "Patched manual keyword." }, "PATCH")).json();

    assert.deepEqual(
      { enrichment: { embeddingStatus: patched.enrichment.embeddingStatus, factStatus: patched.enrichment.factStatus, vectorStatus: patched.enrichment.vectorStatus, topicStatus: patched.enrichment.topicStatus }, scheduled: work.scheduledCount(), aiCalls: counts.ai },
      { enrichment: { embeddingStatus: "disabled", factStatus: "disabled", vectorStatus: "disabled", topicStatus: "disabled" }, scheduled: 0, aiCalls: 0 },
    );
  });
});

test("recallable false: an enrich retry is refused with 409 as excluded without calling AI", async () => {
  await withDatabase(async ({ database, DB }) => {
    const { env, counts, work, first } = await manualDocument(database, DB);

    const retry = await send(env, work.ctx, "/v4/enrich", { id: first.id });

    assert.deepEqual(
      { status: retry.status, mentionsExcluded: /excluded/.test((await retry.json()).error.message), scheduled: work.scheduledCount(), aiCalls: counts.ai },
      { status: 409, mentionsExcluded: true, scheduled: 0, aiCalls: 0 },
    );
  });
});

test("recallable false: reconciliation never calls the vector index for a failed vector", async () => {
  await withDatabase(async ({ database, DB }) => {
    const { env, counts, first } = await manualDocument(database, DB);
    database.prepare("UPDATE memories SET embedding_json = ?, vector_status = 'failed' WHERE id = ?").run(JSON.stringify(embedding()), first.id);

    await reconcile(env);

    assert.equal(counts.vector, 0);
  });
});

test("recallable false: manual search finds the patched content lexically and no facts exist", async () => {
  await withDatabase(async ({ database, DB }) => {
    const { env, first } = await manualDocument(database, DB);
    await send(env, idle, `/v3/documents/${first.id}`, { content: "Patched manual keyword." }, "PATCH");

    const { results: [found] } = await search({ ...env, ...OFF }, idle, { containerTag: "manual-space", q: "Patched manual keyword" });

    assert.deepEqual(
      {
        id: found.id, contentMatches: /Patched manual keyword/.test(found.content), lexicalIsNumber: typeof found.lexicalSimilarity === "number",
        semantic: found.semanticSimilarity, facts: database.prepare("SELECT COUNT(*) AS count FROM facts").get().count,
      },
      { id: first.id, contentMatches: true, lexicalIsNumber: true, semantic: null, facts: 0 },
    );
  });
});
