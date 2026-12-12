import test, { assert } from "./support/test.mjs";
import {
  baseEnvironment, collector, deferred, embedding, enrichment, forget, freezeDate, getDocument, idle, plain,
  plainRows, save, send, withDatabase,
} from "./support/races.mjs";

const NOW = "2026-09-12T00:00:00.000Z";

function seedFact(database, { id, containerTag, memoryId, predicate, object, status = "active", exclusive = 1, confidence = 0.8 }) {
  database.prepare(
    `INSERT INTO facts(
       id, container_tag, source_memory_id, subject, predicate, object,
       subject_key, predicate_key, object_key, is_exclusive, confidence, status,
       created_at, updated_at
     ) VALUES (?, ?, ?, 'User', ?, ?, 'user', ?, ?, ?, ?, ?, ?, ?)`,
  ).run(id, containerTag, memoryId, predicate, object, predicate, object, exclusive, confidence, status, NOW, NOW);
}

function seedRelation(database, { id, containerTag, from, to, memoryId, confidence = 0.8 }) {
  database.prepare(
    `INSERT INTO fact_relations(
       id, container_tag, from_fact_id, relation, to_fact_id,
       source_memory_id, confidence, created_at
     ) VALUES (?, ?, ?, 'supersedes', ?, ?, ?, ?)`,
  ).run(id, containerTag, from, to, memoryId, confidence, NOW);
}

// 再試行が内容を読んだ後、同じミリ秒に内容の patch が入る。割り込みの中では値を記録するだけにする。
async function retryRacingContentPatch() {
  const restoreDate = freezeDate("2026-09-11T00:00:00.000Z");
  try {
    return await withDatabase(async ({ DB }) => {
      const env = baseEnvironment(DB);
      const { id } = await save(env, idle, {
        containerTag: "legacy-folder",
        customId: "race",
        content: "Old content",
        metadata: { topics: ["Old"] },
      });
      let intercepted = false;
      let patchedStatus;
      DB.interceptFirst(async (sql, row) => {
        const isRetryRead = sql.includes("SELECT id, container_tag,") &&
          sql.includes("metadata_json, updated_at, topic_revision") &&
          sql.includes("FROM memories WHERE id = ? AND is_forgotten = 0");
        if (intercepted || !isRetryRead) return row;
        intercepted = true;
        env.AI_ENRICHMENT_MODE = "off";
        patchedStatus = (await send(env, idle, `/v3/documents/${id}`, { content: "New content" }, "PATCH")).status;
        env.AI_ENRICHMENT_MODE = "on";
        return row;
      });
      env.AI_ENRICHMENT_MODE = "on";
      const retry = await send(env, idle, "/v4/enrich", { id });
      const current = await (await getDocument(env, idle, id)).json();
      return { intercepted, patchedStatus, retryStatus: retry.status, current };
    });
  } finally {
    restoreDate();
  }
}

test("same-millisecond enrich retry: the retry gets 409 after the content patch landed", async () => {
  const { intercepted, patchedStatus, retryStatus } = await retryRacingContentPatch();

  assert.deepEqual({ intercepted, patchedStatus, retryStatus }, { intercepted: true, patchedStatus: 200, retryStatus: 409 });
});

test("same-millisecond enrich retry: the patched content keeps no stale topics", async () => {
  const { current } = await retryRacingContentPatch();

  assert.deepEqual(
    { content: current.content, topics: current.topics, metadataTopics: current.metadata.topics },
    { content: "New content", topics: [], metadataTopics: undefined },
  );
});

test("accepts a maximum-length multibyte document body", async () => {
  await withDatabase(async ({ DB }) => {
    const response = await send(baseEnvironment(DB), idle, "/v3/documents", {
      containerTag: "multibyte-body",
      customId: "maximum-content",
      content: "あ".repeat(200_000),
      entityContext: "文脈".repeat(8_000),
      metadata: { note: "メタデータ".repeat(4_000) },
    });

    assert.equal(response.status, 201);
  });
});

async function savedImportedDocument(env) {
  const { id } = await save(env, idle, {
    containerTag: "forget-by-id",
    content: "# Imported title\n\nSession: old-session\nTurn: 1\n\nSanitized body.",
    metadata: { captureVersion: 2, title: "Imported title", sessionId: "old-session", turn: 1 },
  });
  return id;
}

test("forget by document ID: another container forgets nothing", async () => {
  await withDatabase(async ({ database, DB }) => {
    const env = baseEnvironment(DB);
    const id = await savedImportedDocument(env);

    const wrongContainer = await send(env, idle, "/v4/memories", { containerTag: "memories", documentId: id }, "DELETE");

    assert.deepEqual(
      { forgottenId: (await wrongContainer.json()).id, isForgotten: database.prepare("SELECT is_forgotten FROM memories WHERE id = ?").get(id).is_forgotten },
      { forgottenId: null, isForgotten: 0 },
    );
  });
});

test("forget by document ID: the named container forgets the document", async () => {
  await withDatabase(async ({ database, DB }) => {
    const env = baseEnvironment(DB);
    const id = await savedImportedDocument(env);

    const forgotten = await send(env, idle, "/v4/memories", { containerTag: "forget-by-id", documentId: id }, "DELETE");

    assert.deepEqual(
      { status: forgotten.status, body: await forgotten.json(), isForgotten: database.prepare("SELECT is_forgotten FROM memories WHERE id = ?").get(id).is_forgotten },
      { status: 200, body: { id, message: "Memory forgotten" }, isForgotten: 1 },
    );
  });
});

const CAPTURE_KEY = "capture-session:forgotten:0123456789abcdef";
const CAPTURE_ID = `codex-turn-v2:${CAPTURE_KEY}`;
const CAPTURE_METADATA = { captureVersion: 2, captureKey: CAPTURE_KEY, sm_project_id: "forgotten-project" };

// 別プロジェクトで忘れた旧 capture があるまま、共有コンテナへ同じ capture を保存して再利用する。
async function reuseNextToForgottenLegacy(database, DB) {
  const env = baseEnvironment(DB);
  const legacy = await save(env, idle, { containerTag: "forgotten-project", customId: CAPTURE_ID, content: "Forgotten legacy capture.", metadata: CAPTURE_METADATA });
  await forget(env, idle, "forgotten-project", { content: "Forgotten legacy capture." });
  const active = await save(env, idle, { containerTag: "memories", customId: CAPTURE_ID, content: "Active shared capture.", metadata: CAPTURE_METADATA });
  const reused = await send(env, idle, "/v3/documents", {
    containerTag: "memories",
    customId: CAPTURE_ID,
    content: "This content must not replace the active capture.",
    metadata: CAPTURE_METADATA,
    reuseExistingCapture: true,
  });
  return { legacyId: legacy.id, activeId: active.id, reused, reusedBody: await reused.json() };
}

test("capture reuse: a forgotten row of another project does not take the reuse", async () => {
  await withDatabase(async ({ database, DB }) => {
    const { activeId, reused, reusedBody } = await reuseNextToForgottenLegacy(database, DB);

    assert.deepEqual(
      { status: reused.status, id: reusedBody.id, reusedExistingCapture: reusedBody.reusedExistingCapture },
      { status: 201, id: activeId, reusedExistingCapture: true },
    );
  });
});

test("capture reuse: the forgotten legacy row stays forgotten and distinct from the active capture", async () => {
  await withDatabase(async ({ database, DB }) => {
    const { legacyId, activeId } = await reuseNextToForgottenLegacy(database, DB);

    assert.deepEqual(
      { distinct: legacyId !== activeId, isForgotten: database.prepare("SELECT is_forgotten FROM memories WHERE id = ?").get(legacyId).is_forgotten },
      { distinct: true, isForgotten: 1 },
    );
  });
});

// 忘れた共有 capture へ reuseExistingCapture 付きで保存し直す。
async function saveAgainAfterForget(DB) {
  const key = "capture-session:restore:fedcba9876543210";
  const customId = `codex-turn-v2:${key}`;
  const metadata = { captureVersion: 2, captureKey: key, sm_project_id: "memories" };
  const env = baseEnvironment(DB);
  const original = await save(env, idle, { containerTag: "memories", customId, content: "Capture before forget.", metadata });
  await forget(env, idle, "memories", { content: "Capture before forget." });
  const restored = await send(env, idle, "/v3/documents", {
    containerTag: "memories", customId, content: "Capture after forget.", metadata, reuseExistingCapture: true,
  });
  return { env, originalId: original.id, restored, restoredBody: await restored.json() };
}

test("capture reuse: a forgotten shared capture is restored under its own ID without the reuse flag", async () => {
  await withDatabase(async ({ DB }) => {
    const { originalId, restored, restoredBody } = await saveAgainAfterForget(DB);

    assert.deepEqual(
      { status: restored.status, id: restoredBody.id, reusedExistingCapture: restoredBody.reusedExistingCapture },
      { status: 201, id: originalId, reusedExistingCapture: undefined },
    );
  });
});

test("capture reuse: the restored capture serves and stores the new content", async () => {
  await withDatabase(async ({ database, DB }) => {
    const { env, originalId } = await saveAgainAfterForget(DB);

    const served = await getDocument(env, idle, originalId);

    assert.deepEqual(
      { status: served.status, content: (await served.json()).content, row: plain(database.prepare("SELECT is_forgotten, content FROM memories WHERE id = ?").get(originalId)) },
      { status: 200, content: "Capture after forget.", row: { is_forgotten: 0, content: "Capture after forget." } },
    );
  });
});

test("patch rejects forgotten documents without changing them", async () => {
  await withDatabase(async ({ database, DB }) => {
    const env = baseEnvironment(DB);
    const { id } = await save(env, idle, { containerTag: "forgotten-patch", customId: "target", content: "Original forgotten content.", metadata: { note: "original" } });
    await forget(env, idle, "forgotten-patch", { content: "Original forgotten content." });
    const beforePatch = plain(database.prepare("SELECT * FROM memories WHERE id = ?").get(id));

    const patched = await send(env, idle, `/v3/documents/${id}`, { content: "Mutated forgotten content.", metadata: { note: "mutated" } }, "PATCH");

    assert.deepEqual(
      { status: patched.status, row: plain(database.prepare("SELECT * FROM memories WHERE id = ?").get(id)) },
      { status: 404, row: beforePatch },
    );
  });
});

// patch が最初の読み取りを終えた後、同じミリ秒に忘却が入る。
async function patchRacingForget() {
  const restoreDate = freezeDate("2026-09-11T01:00:00.000Z");
  try {
    return await withDatabase(async ({ database, DB }) => {
      const env = baseEnvironment(DB);
      const { id } = await save(env, idle, { containerTag: "forget-patch-race", customId: "target", content: "Original race content.", metadata: { note: "original" } });
      let intercepted = false;
      let forgetStatus;
      let rowAfterForget;
      DB.interceptFirst(async (sql, row) => {
        if (intercepted || !sql.includes("SELECT container_tag, content, metadata_json, updated_at, topic_revision FROM memories WHERE id = ? AND is_forgotten = 0")) {
          return row;
        }
        intercepted = true;
        forgetStatus = (await send(env, idle, "/v4/memories", { containerTag: "forget-patch-race", content: "Original race content." }, "DELETE")).status;
        rowAfterForget = plain(database.prepare("SELECT * FROM memories WHERE id = ?").get(id));
        return row;
      });
      const patched = await send(env, idle, `/v3/documents/${id}`, { content: "Race mutation must not persist.", metadata: { note: "mutated" } }, "PATCH");
      return {
        intercepted, forgetStatus, patchStatus: patched.status, rowAfterForget,
        finalRow: plain(database.prepare("SELECT * FROM memories WHERE id = ?").get(id)),
      };
    });
  } finally {
    restoreDate();
  }
}

test("patch racing a same-millisecond forget: the patch gets 409", async () => {
  const { intercepted, forgetStatus, patchStatus } = await patchRacingForget();

  assert.deepEqual({ intercepted, forgetStatus, patchStatus }, { intercepted: true, forgetStatus: 200, patchStatus: 409 });
});

test("patch racing a same-millisecond forget: the row stays as the forget left it", async () => {
  const { finalRow, rowAfterForget } = await patchRacingForget();

  assert.deepEqual(finalRow, rowAfterForget);
});

function enrichingEnvironment(DB, facts, topics) {
  return baseEnvironment(DB, {
    AI_ENRICHMENT_MODE: "on",
    AI: { run: async (model) => model.includes("bge-m3") ? { data: [embedding()] } : enrichment(facts, topics) },
    MEMORY_VECTORS: { upsert: async () => ({ mutationId: "topic-empty" }) },
  });
}

test("enrichment with only empty normalized topics: topics fail while the valid fact is stored", async () => {
  await withDatabase(async ({ database, DB }) => {
    const { ctx, settle } = collector();
    const fact = { subject: "User", predicate: "uses", object: "D1", confidence: 0.9, exclusive: false };
    const env = enrichingEnvironment(DB, [fact], ["__unclassified__", "0123456789abcdef"]);
    const { id } = await save(env, ctx, { containerTag: "empty-topics", customId: "facts-survive", content: "The user uses D1." });
    await settle();

    assert.deepEqual(
      {
        statuses: plain(database.prepare("SELECT fact_status, topic_status FROM memories WHERE id = ?").get(id)),
        facts: plainRows(database.prepare("SELECT subject, predicate, object FROM facts WHERE source_memory_id = ?").all(id)),
        topics: plainRows(database.prepare("SELECT topic FROM memory_topics WHERE memory_id = ?").all(id)),
      },
      { statuses: { fact_status: "done", topic_status: "failed" }, facts: [{ subject: "User", predicate: "uses", object: "D1" }], topics: [] },
    );
  });
});

test("enrichment with only empty normalized topics: explicit topics are stored as done", async () => {
  await withDatabase(async ({ database, DB }) => {
    const { ctx, settle } = collector();
    const fact = { subject: "User", predicate: "uses", object: "D1", confidence: 0.9, exclusive: false };
    const env = enrichingEnvironment(DB, [fact], ["__unclassified__", "0123456789abcdef"]);
    const { id } = await save(env, ctx, { containerTag: "empty-topics", customId: "explicit-topics", content: "The user uses D1.", metadata: { topics: ["Database"] } });
    await settle();

    assert.deepEqual(
      {
        topicStatus: database.prepare("SELECT topic_status FROM memories WHERE id = ?").get(id).topic_status,
        topics: database.prepare("SELECT topic FROM memory_topics WHERE memory_id = ?").all(id).map((row) => row.topic),
      },
      { topicStatus: "done", topics: ["Database"] },
    );
  });
});

// 前の記録の事実を、対象の記録の事実が置き換えた状態を作る。
async function seedSupersededColor(database, env, suffix) {
  const previous = await save(env, idle, { containerTag: "fact-updates", customId: "previous", content: "The color was green." });
  const target = await save(env, idle, { containerTag: "fact-updates", customId: "target", content: "The color is blue." });
  seedFact(database, { id: `previous-${suffix}`, containerTag: "fact-updates", memoryId: previous.id, predicate: "color", object: "green", status: "superseded" });
  seedFact(database, { id: `target-${suffix}`, containerTag: "fact-updates", memoryId: target.id, predicate: "color", object: "blue", confidence: 0.9 });
  seedRelation(database, { id: `relation-${suffix}`, containerTag: "fact-updates", from: `target-${suffix}`, to: `previous-${suffix}`, memoryId: target.id });
  return { targetId: target.id, previousFactId: `previous-${suffix}` };
}

function derivedFactState(database, targetId, previousFactId) {
  return {
    derivedFacts: database.prepare("SELECT COUNT(*) AS count FROM facts WHERE source_memory_id = ?").get(targetId).count,
    previousFact: database.prepare("SELECT status FROM facts WHERE id = ?").get(previousFactId).status,
  };
}

test("upsert without enrichment clears the derived facts and restores the superseded fact", async () => {
  await withDatabase(async ({ database, DB }) => {
    const env = baseEnvironment(DB);
    const { targetId, previousFactId } = await seedSupersededColor(database, env, "upsert");

    const upserted = await send(env, idle, "/v3/documents", { containerTag: "fact-updates", customId: "target", content: "The color changed without enrichment." });

    assert.deepEqual(
      { status: upserted.status, ...derivedFactState(database, targetId, previousFactId) },
      { status: 201, derivedFacts: 0, previousFact: "active" },
    );
  });
});

test("patch without enrichment clears the derived facts and relations and restores the superseded fact", async () => {
  await withDatabase(async ({ database, DB }) => {
    const env = baseEnvironment(DB);
    const { targetId, previousFactId } = await seedSupersededColor(database, env, "patch");

    const patched = await send(env, idle, `/v3/documents/${targetId}`, { content: "The color changed again without enrichment." }, "PATCH");

    assert.deepEqual(
      { status: patched.status, ...derivedFactState(database, targetId, previousFactId), relations: database.prepare("SELECT COUNT(*) AS count FROM fact_relations").get().count },
      { status: 200, derivedFacts: 0, previousFact: "active", relations: 0 },
    );
  });
});

// 古い enrichment の結果が戻る直前に、内容の patch と新しい事実の書き込みが入る。
async function staleEnrichmentRace() {
  return withDatabase(async ({ database, DB }) => {
    const { ctx, settle } = collector();
    const env = baseEnvironment(DB);
    const previous = await save(env, ctx, { containerTag: "fact-race", customId: "previous", content: "The color was green." });
    const target = await save(env, ctx, { containerTag: "fact-race", customId: "target", content: "The color is blue." });
    seedFact(database, { id: "previous-green", containerTag: "fact-race", memoryId: previous.id, predicate: "color", object: "green" });

    const embeddingResult = deferred();
    const enrichmentResult = deferred();
    const aiStarted = deferred();
    let aiCalls = 0;
    let vectorUpserts = 0;
    env.AI_ENRICHMENT_MODE = "on";
    env.AI = {
      run: async (model) => {
        aiCalls += 1;
        if (aiCalls === 2) aiStarted.resolve();
        return model.includes("bge-m3") ? embeddingResult.promise : enrichmentResult.promise;
      },
    };
    env.MEMORY_VECTORS = { upsert: async () => { vectorUpserts += 1; return { mutationId: "stale" }; } };

    const retry = await send(env, ctx, "/v4/enrich", { id: target.id });
    await aiStarted.promise;
    let raced = false;
    let patchedStatus;
    DB.interceptRun(async (sql) => {
      if (raced || !sql.includes("SET embedding_status = 'done'")) return;
      raced = true;
      env.AI_ENRICHMENT_MODE = "off";
      patchedStatus = (await send(env, ctx, `/v3/documents/${target.id}`, { content: "The current color is red." }, "PATCH")).status;
      seedFact(database, { id: "current-red", containerTag: "fact-race", memoryId: target.id, predicate: "color", object: "red", confidence: 0.95 });
      database.prepare("UPDATE facts SET status = 'superseded' WHERE id = 'previous-green'").run();
      seedRelation(database, { id: "current-relation", containerTag: "fact-race", from: "current-red", to: "previous-green", memoryId: target.id });
      env.AI_ENRICHMENT_MODE = "on";
    });
    embeddingResult.resolve({ data: [embedding()] });
    enrichmentResult.resolve(enrichment([{ subject: "User", predicate: "color", object: "blue", confidence: 0.9, exclusive: true }], ["Color"]));
    await settle();

    return {
      retryStatus: retry.status, raced, patchedStatus, vectorUpserts,
      facts: plainRows(database.prepare("SELECT id, object, status FROM facts ORDER BY id").all()),
      relations: plainRows(database.prepare("SELECT id, from_fact_id, to_fact_id FROM fact_relations").all()),
    };
  });
}

test("stale enrichment result: the racing patch lands and no vector is enqueued", async () => {
  const { retryStatus, raced, patchedStatus, vectorUpserts } = await staleEnrichmentRace();

  assert.deepEqual({ retryStatus, raced, patchedStatus, vectorUpserts }, { retryStatus: 202, raced: true, patchedStatus: 200, vectorUpserts: 0 });
});

test("stale enrichment result: the current facts and relations stay unchanged", async () => {
  const { facts, relations } = await staleEnrichmentRace();

  assert.deepEqual({ facts, relations }, {
    facts: [{ id: "current-red", object: "red", status: "active" }, { id: "previous-green", object: "green", status: "superseded" }],
    relations: [{ id: "current-relation", from_fact_id: "current-red", to_fact_id: "previous-green" }],
  });
});

test("fact replacement limits candidates before relation classification and supersedes only related facts", async () => {
  await withDatabase(async ({ database, DB }) => {
    const plainEnv = baseEnvironment(DB);
    const previousFacts = [
      ["non-match-old", "preference", "match"],
      ["non-recent-3", "preference", "other-3"],
      ["non-recent-2", "preference", "other-2"],
      ["non-recent-1", "preference", "other-1"],
      ["exclusive-old-c", "backend", "old-c"],
      ["exclusive-old-b", "backend", "old-b"],
      ["exclusive-old-a", "backend", "old-a"],
      ["exclusive-same", "backend", "new"],
    ];
    for (const [index, [customId, predicate, object]] of previousFacts.entries()) {
      const { id } = await save(plainEnv, idle, { containerTag: "fact-candidates", customId, content: `${predicate}: ${object}` });
      const at = `2026-01-0${index + 1}T00:00:00.000Z`;
      database.prepare(
        `INSERT INTO facts(
           id, container_tag, source_memory_id, subject, predicate, object,
           subject_key, predicate_key, object_key, is_exclusive, confidence, status,
           created_at, updated_at
         ) VALUES (?, 'fact-candidates', ?, 'User', ?, ?, 'user', ?, ?, 0, 0.8, 'active', ?, ?)`,
      ).run(`fact-${customId}`, id, predicate, object, predicate, object, at, at);
    }
    const target = await save(plainEnv, idle, { containerTag: "fact-candidates", customId: "target", content: "Current durable facts.", metadata: { topics: ["Facts"] } });
    const { ctx, settle } = collector();
    const env = baseEnvironment(DB, {
      AI_ENRICHMENT_MODE: "on",
      AI: {
        run: async (model) => model.includes("bge-m3")
          ? { data: [embedding()] }
          : enrichment([
            { subject: "User", predicate: "preference", object: "match", confidence: 0.9, exclusive: false },
            { subject: "User", predicate: "backend", object: "new", confidence: 0.95, exclusive: true },
          ], ["Facts"]),
      },
      MEMORY_VECTORS: { upsert: async () => ({ mutationId: "facts" }) },
    });

    const retry = await send(env, ctx, "/v4/enrich", { id: target.id });
    await settle();

    assert.deepEqual(
      {
        retryStatus: retry.status,
        relations: plainRows(database.prepare(
          `SELECT newer.predicate, relation.relation, older.object
           FROM fact_relations AS relation
           JOIN facts AS newer ON newer.id = relation.from_fact_id
           JOIN facts AS older ON older.id = relation.to_fact_id
           WHERE relation.source_memory_id = ?
           ORDER BY newer.predicate, relation.relation, older.object`,
        ).all(target.id)),
        backendFacts: plainRows(database.prepare(
          "SELECT object, status FROM facts WHERE predicate = 'backend' AND source_memory_id <> ? ORDER BY object",
        ).all(target.id)),
        preferenceRelations: database.prepare(
          "SELECT COUNT(*) AS count FROM fact_relations AS r JOIN facts AS f ON f.id = r.from_fact_id WHERE f.predicate = 'preference'",
        ).get().count,
      },
      {
        retryStatus: 202,
        relations: [
          { predicate: "backend", relation: "supersedes", object: "old-a" },
          { predicate: "backend", relation: "supersedes", object: "old-b" },
          { predicate: "backend", relation: "supports", object: "new" },
        ],
        backendFacts: [
          { object: "new", status: "active" },
          { object: "old-a", status: "superseded" },
          { object: "old-b", status: "superseded" },
          { object: "old-c", status: "active" },
        ],
        preferenceRelations: 0,
      },
    );
  });
});
