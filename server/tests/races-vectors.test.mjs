import test, { assert } from "./support/test.mjs";
import {
  baseEnvironment, collector, deferred, embedding, enrichment, idle, plain, reconcile, revisionOf,
  save, search, seedEmbedding, send, startReconcile, vectorStatusOf, withDatabase,
} from "./support/races.mjs";

const RESTORE_AI = {
  run: async (model) => model.includes("bge-m3") ? { data: [embedding(0, 1)] } : enrichment([], ["Restore race"]),
};

function memoryRow(database, id, columns) {
  return plain(database.prepare(`SELECT ${columns} FROM memories WHERE id = ?`).get(id));
}

// 忘却の削除が止まっている間に同じ文書を保存し直す。
async function forgetThenRecreate() {
  return withDatabase(async ({ database, DB }) => {
    const deleteStarted = deferred();
    const releaseDelete = deferred();
    const upserts = [];
    let storedVector;
    const env = baseEnvironment(DB, {
      AI_ENRICHMENT_MODE: "on",
      AI: RESTORE_AI,
      MEMORY_VECTORS: {
        deleteByIds: async () => {
          deleteStarted.resolve();
          await releaseDelete.promise;
          storedVector = undefined;
          return { mutationId: "forgotten-delete" };
        },
        upsert: async (vectors) => {
          upserts.push(vectors);
          [storedVector] = vectors;
          return { mutationId: `restore-${upserts.length}` };
        },
      },
    });
    env.AI_ENRICHMENT_MODE = "off";
    const { id } = await save(env, idle, { containerTag: "forget-vector-race", customId: "canonical", content: "Original memory." });
    const originalRevision = revisionOf(database, id);
    storedVector = { id, values: embedding(1, 0), metadata: { topic_revision: originalRevision } };
    env.AI_ENRICHMENT_MODE = "on";
    const forgetting = collector();
    const forgetResponse = await send(env, forgetting.ctx, "/v4/memories", { containerTag: "forget-vector-race", documentId: id }, "DELETE");
    await deleteStarted.promise;

    const restoring = collector();
    const restored = await send(env, restoring.ctx, "/v3/documents", { containerTag: "forget-vector-race", customId: "canonical", content: "Restored memory." });
    const restoredBody = await restored.json();
    await restoring.settle();
    const restoredRevision = revisionOf(database, id);
    const beforeRelease = { vectorRevisionMatches: storedVector.metadata.topic_revision === restoredRevision };

    releaseDelete.resolve();
    await forgetting.settle();
    return {
      forgetStatus: forgetResponse.status, restoredStatus: restored.status, sameId: restoredBody.id === id,
      revisionChanged: restoredRevision !== originalRevision, beforeRelease,
      upserts: upserts.length,
      vectorRevisionMatches: storedVector.metadata.topic_revision === restoredRevision,
      vectorValues: storedVector.values,
      row: memoryRow(database, id, "is_forgotten, vector_status, vector_mutation_id"),
    };
  });
}

test("forget then recreate while the vector delete is pending: the document returns under the same ID", async () => {
  const { forgetStatus, restoredStatus, sameId } = await forgetThenRecreate();

  assert.deepEqual({ forgetStatus, restoredStatus, sameId }, { forgetStatus: 200, restoredStatus: 201, sameId: true });
});

test("forget then recreate while the vector delete is pending: the new revision is upserted before the delete completes", async () => {
  const { revisionChanged, beforeRelease } = await forgetThenRecreate();

  assert.deepEqual({ revisionChanged, ...beforeRelease }, { revisionChanged: true, vectorRevisionMatches: true });
});

test("forget then recreate while the vector delete is pending: the delete finishing keeps the restored vector", async () => {
  const { upserts, vectorRevisionMatches, vectorValues, row } = await forgetThenRecreate();

  assert.deepEqual(
    { upserts, vectorRevisionMatches, vectorValues, row },
    {
      upserts: 2, vectorRevisionMatches: true, vectorValues: embedding(0, 1),
      row: { is_forgotten: 0, vector_status: "queued", vector_mutation_id: "restore-2" },
    },
  );
});

test("a second forget during the repair upsert deletes the repaired vector", async () => {
  await withDatabase(async ({ database, DB }) => {
    const firstDeleteStarted = deferred();
    const releaseFirstDelete = deferred();
    const repairStarted = deferred();
    const releaseRepair = deferred();
    let deletes = 0;
    let upserts = 0;
    let storedVector;
    const env = baseEnvironment(DB, {
      AI_ENRICHMENT_MODE: "on",
      AI: RESTORE_AI,
      MEMORY_VECTORS: {
        deleteByIds: async () => {
          deletes += 1;
          if (deletes === 1) {
            firstDeleteStarted.resolve();
            await releaseFirstDelete.promise;
          }
          storedVector = undefined;
          return { mutationId: `delete-${deletes}` };
        },
        upsert: async (vectors) => {
          upserts += 1;
          if (upserts === 2) {
            repairStarted.resolve();
            await releaseRepair.promise;
          }
          [storedVector] = vectors;
          return { mutationId: `upsert-${upserts}` };
        },
      },
    });
    env.AI_ENRICHMENT_MODE = "off";
    const { id } = await save(env, idle, { containerTag: "forget-vector-twice", customId: "canonical", content: "Original memory." });
    env.AI_ENRICHMENT_MODE = "on";
    const firstForget = collector();
    await send(env, firstForget.ctx, "/v4/memories", { containerTag: "forget-vector-twice", documentId: id }, "DELETE");
    await firstDeleteStarted.promise;
    const restore = collector();
    await send(env, restore.ctx, "/v3/documents", { containerTag: "forget-vector-twice", customId: "canonical", content: "Restored memory." });
    await restore.settle();
    releaseFirstDelete.resolve();
    await repairStarted.promise;
    const secondForget = collector();
    await send(env, secondForget.ctx, "/v4/memories", { containerTag: "forget-vector-twice", documentId: id }, "DELETE");
    await secondForget.settle();

    releaseRepair.resolve();
    await firstForget.settle();

    assert.deepEqual(
      { isForgotten: database.prepare("SELECT is_forgotten FROM memories WHERE id = ?").get(id).is_forgotten, upserts, deletes, storedVector },
      { isForgotten: 1, upserts: 2, deletes: 3, storedVector: undefined },
    );
  });
});

// 修復の upsert が失敗した後、cron が再 upsert するまで。
async function failedRepairThenReconcile() {
  return withDatabase(async ({ database, DB }) => {
    const deleteStarted = deferred();
    const releaseDelete = deferred();
    let upserts = 0;
    const env = baseEnvironment(DB, {
      AI_ENRICHMENT_MODE: "on",
      AI: RESTORE_AI,
      MEMORY_VECTORS: {
        deleteByIds: async () => {
          deleteStarted.resolve();
          await releaseDelete.promise;
          return { mutationId: "delete" };
        },
        upsert: async () => {
          upserts += 1;
          if (upserts === 2) throw new Error("Vectorize repair unavailable");
          return { mutationId: "restore" };
        },
      },
    });
    env.AI_ENRICHMENT_MODE = "off";
    const { id } = await save(env, idle, { containerTag: "forget-vector-retry", customId: "canonical", content: "Original memory." });
    env.AI_ENRICHMENT_MODE = "on";
    const forgetting = collector();
    await send(env, forgetting.ctx, "/v4/memories", { containerTag: "forget-vector-retry", documentId: id }, "DELETE");
    await deleteStarted.promise;
    const restoring = collector();
    await send(env, restoring.ctx, "/v3/documents", { containerTag: "forget-vector-retry", customId: "canonical", content: "Restored memory." });
    await restoring.settle();
    releaseDelete.resolve();
    await forgetting.settle();
    const afterRace = memoryRow(database, id, "is_forgotten, vector_status, vector_mutation_id, vector_attempted_at");

    env.MEMORY_VECTORS = {
      getByIds: async () => [],
      upsert: async () => {
        upserts += 1;
        return { mutationId: "reconciled" };
      },
    };
    await reconcile(env);
    return { afterRace, upserts, vectorStatus: vectorStatusOf(database, id) };
  });
}

test("a failed repair upsert after forget cleanup leaves the document live and immediately eligible", async () => {
  const { afterRace } = await failedRepairThenReconcile();

  assert.deepEqual(afterRace, { is_forgotten: 0, vector_status: "failed", vector_mutation_id: null, vector_attempted_at: null });
});

test("reconciliation re-upserts a document whose forget-cleanup repair failed", async () => {
  const { upserts, vectorStatus } = await failedRepairThenReconcile();

  assert.deepEqual({ upserts, vectorStatus }, { upserts: 3, vectorStatus: "queued" });
});

// 忘却の後に、止まっていた enrichment の upsert が通る。
async function upsertAcceptedAfterForget() {
  return withDatabase(async ({ database, DB }) => {
    const upsertStarted = deferred();
    const releaseUpsert = deferred();
    let deleteCalls = 0;
    let storedVector;
    const env = baseEnvironment(DB, {
      AI_ENRICHMENT_MODE: "on",
      AI: { run: async (model) => model.includes("bge-m3") ? { data: [embedding()] } : enrichment([], ["Late vector"]) },
      MEMORY_VECTORS: {
        upsert: async (vectors) => {
          upsertStarted.resolve();
          await releaseUpsert.promise;
          [storedVector] = vectors;
          return { mutationId: "late-upsert" };
        },
        deleteByIds: async () => {
          deleteCalls += 1;
          if (deleteCalls === 2) throw new Error("late cleanup unavailable");
          storedVector = undefined;
          return { mutationId: `delete-${deleteCalls}` };
        },
        getByIds: async () => storedVector ? [storedVector] : [],
      },
    });
    const enriching = collector();
    const { id } = await save(env, enriching.ctx, { containerTag: "late-forgotten-vector", customId: "canonical", content: "Forget while vector upsert is waiting." });
    await upsertStarted.promise;
    const forgetting = collector();
    await send(env, forgetting.ctx, "/v4/memories", { containerTag: "late-forgotten-vector", documentId: id }, "DELETE");
    await forgetting.settle();
    releaseUpsert.resolve();
    await enriching.settle();
    const afterUpsert = { vectorId: storedVector.id === id, vectorStatus: vectorStatusOf(database, id) };

    await reconcile(env);
    return { afterUpsert, deleteCalls, storedVector };
  });
}

test("an enrichment upsert accepted after forget cleanup leaves a pending vector for the forgotten document", async () => {
  const { afterUpsert } = await upsertAcceptedAfterForget();

  assert.deepEqual(afterUpsert, { vectorId: true, vectorStatus: "pending" });
});

test("reconciliation removes an enrichment upsert accepted after forget cleanup", async () => {
  const { deleteCalls, storedVector } = await upsertAcceptedAfterForget();

  assert.deepEqual({ deleteCalls, storedVector }, { deleteCalls: 3, storedVector: undefined });
});

// AI が無効の環境で、ベクターの削除が失敗した後に cron が再試行する。
async function disabledForgetWithFailingDelete() {
  return withDatabase(async ({ DB }) => {
    let deleteCalls = 0;
    let storedVector;
    const env = baseEnvironment(DB, {
      MEMORY_VECTORS: {
        deleteByIds: async () => {
          deleteCalls += 1;
          if (deleteCalls === 1) throw new Error("Vectorize unavailable");
          storedVector = undefined;
          return { mutationId: "retried-delete" };
        },
        getByIds: async () => storedVector ? [storedVector] : [],
      },
    });
    const { id } = await save(env, idle, { containerTag: "disabled-forget-vector", customId: "canonical", content: "Stored without enrichment." });
    storedVector = { id, values: embedding(), metadata: { topic_revision: "legacy" } };
    const forgetting = collector();
    await send(env, forgetting.ctx, "/v4/memories", { containerTag: "disabled-forget-vector", documentId: id }, "DELETE");
    await forgetting.settle();
    const afterForget = { deleteCalls, vectorId: storedVector.id === id };
    await reconcile(env);
    return { afterForget, deleteCalls, storedVector };
  });
}

test("AI-disabled forget: a failed vector deletion leaves the vector after the first attempt", async () => {
  const { afterForget } = await disabledForgetWithFailingDelete();

  assert.deepEqual(afterForget, { deleteCalls: 1, vectorId: true });
});

test("AI-disabled forget: reconciliation retries the failed vector deletion", async () => {
  const { deleteCalls, storedVector } = await disabledForgetWithFailingDelete();

  assert.deepEqual({ deleteCalls, storedVector }, { deleteCalls: 2, storedVector: undefined });
});

// Vectorize が受け付けた削除が、3 回目の確認で見えるようになる。
async function asynchronousDelete() {
  return withDatabase(async ({ DB }) => {
    let deleteCalls = 0;
    let storedVector;
    const env = baseEnvironment(DB, {
      MEMORY_VECTORS: {
        deleteByIds: async () => {
          deleteCalls += 1;
          if (deleteCalls === 3) storedVector = undefined;
          return { mutationId: `delete-${deleteCalls}` };
        },
        getByIds: async () => storedVector ? [storedVector] : [],
      },
    });
    const { id } = await save(env, idle, { containerTag: "async-forget-vector", customId: "canonical", content: "Deletion becomes visible later." });
    storedVector = { id, values: embedding(), metadata: { topic_revision: "legacy" } };
    const forgetting = collector();
    await send(env, forgetting.ctx, "/v4/memories", { containerTag: "async-forget-vector", documentId: id }, "DELETE");
    await forgetting.settle();
    const afterForget = deleteCalls;
    await reconcile(env);
    await reconcile(env);
    return { afterForget, deleteCalls, storedVector };
  });
}

test("forgotten reconciliation: the forget itself submits one vector delete", async () => {
  const { afterForget } = await asynchronousDelete();

  assert.equal(afterForget, 1);
});

test("forgotten reconciliation rechecks an accepted asynchronous delete until the vector disappears", async () => {
  const { deleteCalls, storedVector } = await asynchronousDelete();

  assert.deepEqual({ deleteCalls, storedVector }, { deleteCalls: 3, storedVector: undefined });
});

// 忘れた文書の cron 走査が検索した後、一括削除の前に同じ文書が保存し直される。
async function restoredBetweenLookupAndDelete() {
  return withDatabase(async ({ database, DB }) => {
    const { id } = await save(baseEnvironment(DB), idle, { containerTag: "forgotten-scan-restore", customId: "canonical", content: "Original memory." });
    const originalRevision = revisionOf(database, id);
    database.prepare("UPDATE memories SET is_forgotten = 1, vector_status = 'pending', vector_attempted_at = NULL WHERE id = ?").run(id);
    const lookupStarted = deferred();
    const releaseLookup = deferred();
    const oldVector = { id, values: embedding(1, 0), metadata: { topic_revision: originalRevision } };
    let storedVector = oldVector;
    let lookups = 0;
    const upserts = [];
    const env = baseEnvironment(DB, {
      AI_ENRICHMENT_MODE: "on",
      AI: RESTORE_AI,
      MEMORY_VECTORS: {
        getByIds: async () => {
          lookups += 1;
          if (lookups > 1) return storedVector ? [storedVector] : [];
          lookupStarted.resolve();
          await releaseLookup.promise;
          return [oldVector];
        },
        deleteByIds: async () => {
          storedVector = undefined;
          return { mutationId: "bulk-delete" };
        },
        upsert: async (vectors) => {
          upserts.push(vectors);
          [storedVector] = vectors;
          return { mutationId: `restore-${upserts.length}` };
        },
      },
    });
    const reconciling = collector();
    startReconcile(env, reconciling.ctx);
    await lookupStarted.promise;
    const restoring = collector();
    const restored = await send(env, restoring.ctx, "/v3/documents", { containerTag: "forgotten-scan-restore", customId: "canonical", content: "Restored memory." });
    const sameId = (await restored.json()).id === id;
    await restoring.settle();
    const restoredRevision = revisionOf(database, id);
    const beforeRelease = storedVector.metadata.topic_revision === restoredRevision;
    releaseLookup.resolve();
    await reconciling.settle();
    return {
      sameId, beforeRelease, revisionChanged: restoredRevision !== originalRevision, upserts: upserts.length,
      vectorRevisionMatches: storedVector.metadata.topic_revision === restoredRevision, vectorValues: storedVector.values,
    };
  });
}

test("forgotten reconciliation: a document saved again during the lookup keeps its ID and gets its vector at once", async () => {
  const { sameId, beforeRelease } = await restoredBetweenLookupAndDelete();

  assert.deepEqual({ sameId, beforeRelease }, { sameId: true, beforeRelease: true });
});

test("forgotten reconciliation repairs a canonical vector restored after lookup but before bulk delete", async () => {
  const { revisionChanged, upserts, vectorRevisionMatches, vectorValues } = await restoredBetweenLookupAndDelete();

  assert.deepEqual(
    { revisionChanged, upserts, vectorRevisionMatches, vectorValues },
    { revisionChanged: true, upserts: 2, vectorRevisionMatches: true, vectorValues: embedding(0, 1) },
  );
});

test("AI-disabled hard delete still submits vector deletion", async () => {
  await withDatabase(async ({ database, DB }) => {
    let deletedIds;
    const env = baseEnvironment(DB, {
      MEMORY_VECTORS: { deleteByIds: async (ids) => { deletedIds = ids; return { mutationId: "hard-delete" }; } },
    });
    const { id } = await save(env, idle, { containerTag: "disabled-hard-delete", customId: "canonical", content: "Stored without enrichment." });
    const deleting = collector();

    const deleted = await send(env, deleting.ctx, `/v3/documents/${id}`, undefined, "DELETE");
    await deleting.settle();

    assert.deepEqual(
      { status: deleted.status, deletedIds, row: database.prepare("SELECT id FROM memories WHERE id = ?").get(id) },
      { status: 204, deletedIds: [id], row: undefined },
    );
  });
});

// 検索が古いリビジョンのベクターを無視し、cron が現在のリビジョンへ置き換える。
async function staleVectorRevision() {
  return withDatabase(async ({ database, DB }) => {
    const { id } = await save(baseEnvironment(DB), idle, { containerTag: "vector-revision", customId: "semantic", content: "Unrelated stored text." });
    const revision = revisionOf(database, id);
    seedEmbedding(database, id, embedding(0, 1));
    let storedVector = { id, values: embedding(1, 0), metadata: { topic_revision: "stale-revision" } };
    const upserts = [];
    let queryOptions;
    const env = baseEnvironment(DB, {
      AI_ENRICHMENT_MODE: "on",
      AI: { run: async () => ({ data: [embedding(1, 0)] }) },
      MEMORY_VECTORS: {
        query: async (_vector, options) => {
          queryOptions = options;
          return { matches: [{ id, score: 0.99, metadata: storedVector.metadata }], count: 1 };
        },
        getByIds: async () => [storedVector],
        upsert: async (vectors) => {
          upserts.push(vectors);
          [storedVector] = vectors;
          return { mutationId: "reconciled" };
        },
      },
    });
    const query = { containerTag: "vector-revision", q: "semantic needle" };
    const stale = await search(env, idle, query);
    const staleSearch = {
      count: stale.results.length, similarity: stale.results[0].similarity,
      semanticSimilarity: stale.results[0].semanticSimilarity, returnMetadata: queryOptions.returnMetadata,
    };
    await reconcile(env);
    const firstReconcile = { upserts: upserts.length, upsertedRevisionIsCurrent: upserts[0][0].metadata.topic_revision === revision, vectorStatus: vectorStatusOf(database, id) };
    await reconcile(env);
    const secondReconcile = { upserts: upserts.length, vectorStatus: vectorStatusOf(database, id) };
    const current = await search(env, idle, query);
    return {
      staleSearch, firstReconcile, secondReconcile,
      currentSearch: { similarity: current.results[0].similarity, semanticSimilarity: current.results[0].semanticSimilarity },
    };
  });
}

test("semantic search ignores a vector with a stale revision", async () => {
  const { staleSearch } = await staleVectorRevision();

  assert.deepEqual(staleSearch, { count: 1, similarity: 0, semanticSimilarity: 0, returnMetadata: "all" });
});

test("reconciliation upserts the current revision over a stale vector and queues it", async () => {
  const { firstReconcile } = await staleVectorRevision();

  assert.deepEqual(firstReconcile, { upserts: 1, upsertedRevisionIsCurrent: true, vectorStatus: "queued" });
});

test("a second reconciliation indexes the queued vector without upserting again", async () => {
  const { secondReconcile } = await staleVectorRevision();

  assert.deepEqual(secondReconcile, { upserts: 1, vectorStatus: "indexed" });
});

test("semantic search scores the reconciled vector", async () => {
  const { currentSearch } = await staleVectorRevision();

  assert.deepEqual(currentSearch, { similarity: 0.99, semanticSimilarity: 0.99 });
});

// 45 件の queued 記録と、取得した ID の束を記録する Vectorize。
function batchedVectors(database, DB) {
  database.prepare("INSERT INTO container_tags(tag, name, created_at, updated_at) VALUES (?, ?, ?, ?)").run("vector-batches", "Vector batches", "2026-01-01", "2026-01-01");
  const insert = database.prepare(
    `INSERT INTO memories(
       id, custom_id, container_tag, content, metadata_json, status, is_forgotten,
       embedding_status, fact_status, embedding_json, vector_status, topic_status,
       topic_revision, created_at, updated_at
     ) VALUES (?, ?, 'vector-batches', 'Stored memory', '{}', 'done', 0,
       'done', 'done', ?, 'queued', 'done', ?, '2026-01-01', '2026-01-01')`,
  );
  for (let index = 0; index < 45; index += 1) {
    const id = `vector-batch-${index}`;
    insert.run(id, id, JSON.stringify(embedding()), `revision-${index}`);
  }
  const batches = [];
  const env = baseEnvironment(DB, {
    AI_ENRICHMENT_MODE: "on",
    MEMORY_VECTORS: {
      describe: async () => ({ name: "test-index" }),
      getByIds: async (ids) => {
        batches.push(ids.length);
        return ids.map((id) => ({ id, metadata: { topic_revision: `revision-${id.slice("vector-batch-".length)}` } }));
      },
    },
  });
  return { env, batches };
}

test("vector status splits Vectorize lookups into batches of 20", async () => {
  await withDatabase(async ({ database, DB }) => {
    const { env, batches } = batchedVectors(database, DB);

    const status = await send(env, idle, "/v4/vector-status", undefined, "GET");

    assert.deepEqual(
      { status: status.status, visibleActiveVectors: (await status.json()).visibleActiveVectors, batches },
      { status: 200, visibleActiveVectors: 45, batches: [20, 20, 5] },
    );
  });
});

test("reconciliation splits Vectorize lookups into batches of 20 and indexes every vector", async () => {
  await withDatabase(async ({ database, DB }) => {
    const { env, batches } = batchedVectors(database, DB);

    await reconcile(env);

    assert.deepEqual(
      { batches, indexed: database.prepare("SELECT COUNT(*) AS count FROM memories WHERE vector_status = 'indexed'").get().count },
      { batches: [20, 20, 5], indexed: 45 },
    );
  });
});

test("reconciliation status updates cannot overwrite a newer document revision", async () => {
  await withDatabase(async ({ database, DB }) => {
    const env = baseEnvironment(DB);
    const { id } = await save(env, idle, { containerTag: "reconcile-race", customId: "race", content: "Old vector content." });
    const oldRevision = revisionOf(database, id);
    seedEmbedding(database, id, embedding());
    const getResult = deferred();
    const getStarted = deferred();
    const upserts = [];
    env.AI_ENRICHMENT_MODE = "on";
    env.MEMORY_VECTORS = {
      getByIds: async () => {
        getStarted.resolve();
        return getResult.promise;
      },
      upsert: async (vectors) => {
        upserts.push(vectors);
        return { mutationId: "old-revision" };
      },
    };
    const reconciling = collector();
    startReconcile(env, reconciling.ctx);
    await getStarted.promise;
    env.AI_ENRICHMENT_MODE = "off";
    const patched = await send(env, idle, `/v3/documents/${id}`, { content: "New vector content." }, "PATCH");
    getResult.resolve([{ id, values: embedding(), metadata: { topic_revision: "stale" } }]);
    await reconciling.settle();

    assert.deepEqual(
      {
        patchStatus: patched.status, upserts: upserts.length, upsertedRevision: upserts[0][0].metadata.topic_revision,
        row: memoryRow(database, id, "embedding_json, vector_status"),
      },
      { patchStatus: 200, upserts: 1, upsertedRevision: oldRevision, row: { embedding_json: null, vector_status: "disabled" } },
    );
  });
});

test("reconciliation deletes a stale vector upsert that completes after hard delete", async () => {
  await withDatabase(async ({ database, DB }) => {
    const { id } = await save(baseEnvironment(DB), idle, { containerTag: "reconcile-hard-delete", customId: "canonical", content: "Stored memory." });
    seedEmbedding(database, id, embedding());
    const upsertStarted = deferred();
    const releaseUpsert = deferred();
    let deleteCalls = 0;
    let storedVector = { id, values: embedding(0, 1), metadata: { topic_revision: "stale" } };
    const env = baseEnvironment(DB, {
      AI_ENRICHMENT_MODE: "on",
      MEMORY_VECTORS: {
        getByIds: async () => [storedVector].filter(Boolean),
        upsert: async (vectors) => {
          upsertStarted.resolve();
          await releaseUpsert.promise;
          [storedVector] = vectors;
          return { mutationId: "stale-upsert" };
        },
        deleteByIds: async () => {
          deleteCalls += 1;
          storedVector = undefined;
          return { mutationId: `delete-${deleteCalls}` };
        },
      },
    });
    const reconciling = collector();
    startReconcile(env, reconciling.ctx);
    await upsertStarted.promise;
    const deleting = collector();
    const deleted = await send(env, deleting.ctx, `/v3/documents/${id}`, undefined, "DELETE");
    await deleting.settle();
    releaseUpsert.resolve();
    await reconciling.settle();

    assert.deepEqual(
      { status: deleted.status, deleteCalls, storedVector, row: database.prepare("SELECT id FROM memories WHERE id = ?").get(id) },
      { status: 204, deleteCalls: 2, storedVector: undefined, row: undefined },
    );
  });
});

test("reconciliation repairs a stale upsert when the active revision changes", async () => {
  await withDatabase(async ({ database, DB }) => {
    const { id } = await save(baseEnvironment(DB), idle, { containerTag: "reconcile-new-revision", customId: "canonical", content: "Old memory." });
    const oldRevision = revisionOf(database, id);
    seedEmbedding(database, id, embedding(1, 0));
    const lookupStarted = deferred();
    const releaseLookup = deferred();
    const upserts = [];
    const env = baseEnvironment(DB, {
      AI_ENRICHMENT_MODE: "on",
      MEMORY_VECTORS: {
        getByIds: async () => {
          lookupStarted.resolve();
          return releaseLookup.promise;
        },
        upsert: async (vectors) => {
          upserts.push(vectors);
          return { mutationId: `revision-${upserts.length}` };
        },
      },
    });
    const reconciling = collector();
    startReconcile(env, reconciling.ctx);
    await lookupStarted.promise;
    database.prepare(
      `UPDATE memories
       SET content = 'Current memory.', embedding_json = ?, vector_status = 'pending', topic_revision = 'current-revision'
       WHERE id = ?`,
    ).run(JSON.stringify(embedding(0, 1)), id);
    releaseLookup.resolve([{ id, values: embedding(), metadata: { topic_revision: "stale" } }]);
    await reconciling.settle();

    assert.deepEqual(
      {
        upsertedRevisions: upserts.map(([vector]) => vector.metadata.topic_revision),
        revisionsDiffer: oldRevision !== "current-revision",
        currentValues: upserts[1][0].values,
        vectorStatus: vectorStatusOf(database, id),
      },
      { upsertedRevisions: [oldRevision, "current-revision"], revisionsDiffer: true, currentValues: embedding(0, 1), vectorStatus: "queued" },
    );
  });
});

// 201 件の旧ベクター（メタデータなし）を持つ空間。
function legacyVectorSpace(database, DB) {
  const containerTag = "legacy-vectors";
  database.prepare("INSERT INTO container_tags(tag, name, created_at, updated_at) VALUES (?, ?, ?, ?)").run(containerTag, "Legacy vectors", "2026-01-01T00:00:00.000Z", "2026-01-01T00:00:00.000Z");
  const insert = database.prepare(
    `INSERT INTO memories(
       id, custom_id, container_tag, content, metadata_json, status, is_forgotten,
       embedding_status, fact_status, embedding_json, vector_status, topic_status,
       topic_revision, created_at, updated_at
     ) VALUES (?, ?, ?, ?, '{}', 'done', 0, 'done', 'done', ?, 'indexed', 'done', ?, ?, ?)`,
  );
  const vectors = new Map();
  database.transaction(() => {
    for (let index = 0; index < 201; index += 1) {
      const suffix = String(index).padStart(3, "0");
      const id = `legacy-${suffix}`;
      const timestamp = new Date(Date.UTC(2026, 0, 1, 0, 0, index)).toISOString();
      const values = index === 0 ? embedding(1, 0) : embedding(0, 1);
      insert.run(id, id, containerTag, `Stored legacy memory ${suffix}.`, JSON.stringify(values), `revision-${suffix}`, timestamp, timestamp);
      vectors.set(id, { id, values, metadata: {} });
    }
  });
  const migrated = new Set();
  const env = baseEnvironment(DB, {
    AI_ENRICHMENT_MODE: "on",
    AI: { run: async () => ({ data: [embedding(1, 0)] }) },
    MEMORY_VECTORS: {
      query: async () => ({ matches: [{ id: "legacy-000", score: -0.5, metadata: {} }], count: 1 }),
      getByIds: async (ids) => ids.map((id) => vectors.get(id)).filter(Boolean),
      upsert: async (nextVectors) => {
        for (const vector of nextVectors) {
          vectors.set(vector.id, vector);
          migrated.add(vector.id);
        }
        return { mutationId: `legacy-${migrated.size}` };
      },
    },
  });
  return { containerTag, env, vectors, migrated };
}

test("a legacy vector hit beyond the D1 scan is cosine-scored", async () => {
  await withDatabase(async ({ database, DB }) => {
    const { containerTag, env } = legacyVectorSpace(database, DB);

    const found = await search(env, idle, { containerTag, q: "semantic needle" });

    assert.deepEqual({ id: found.results[0].id, similarity: found.results[0].similarity }, { id: "legacy-000", similarity: 0.99 });
  });
});

test("indexed legacy vectors migrate to revision metadata over repeated reconciliations", async () => {
  await withDatabase(async ({ database, DB }) => {
    const { env, vectors, migrated } = legacyVectorSpace(database, DB);

    for (let pass = 0; pass < 22; pass += 1) await reconcile(env);

    const revisions = new Map(database.prepare("SELECT id, topic_revision FROM memories").all().map((row) => [row.id, row.topic_revision]));
    assert.deepEqual(
      {
        migrated: migrated.size,
        notIndexed: database.prepare("SELECT COUNT(*) AS count FROM memories WHERE vector_status <> 'indexed'").get().count,
        mismatchedRevisions: [...vectors].filter(([id, vector]) => vector.metadata.topic_revision !== revisions.get(id)).length,
      },
      { migrated: 201, notIndexed: 0, mismatchedRevisions: 0 },
    );
  });
});

// 古い revision の upsert が止まっている間に、内容の patch が新しい revision を作る。
async function lateOldUpsert() {
  return withDatabase(async ({ database, DB }) => {
    const oldUpsertStarted = deferred();
    const releaseOldUpsert = deferred();
    let upsertCalls = 0;
    let storedVector;
    const env = baseEnvironment(DB, {
      AI_ENRICHMENT_MODE: "on",
      AI: {
        run: async (model, input) => {
          if (!model.includes("bge-m3")) return enrichment([], ["Race"]);
          return { data: [input.text[0].includes("Old") ? embedding(1, 0) : embedding(0, 1)] };
        },
      },
      MEMORY_VECTORS: {
        upsert: async (vectors) => {
          upsertCalls += 1;
          if (upsertCalls === 1) {
            oldUpsertStarted.resolve();
            await releaseOldUpsert.promise;
          }
          [storedVector] = vectors;
          return { mutationId: `mutation-${upsertCalls}` };
        },
        getByIds: async () => storedVector ? [storedVector] : [],
      },
    });
    const oldWork = collector();
    const { id } = await save(env, oldWork.ctx, { containerTag: "late-vector", customId: "race", content: "Old vector content." });
    await oldUpsertStarted.promise;
    const oldRevision = storedVector?.metadata?.topic_revision ?? revisionOf(database, id);
    const currentWork = collector();
    const patched = await send(env, currentWork.ctx, `/v3/documents/${id}`, { content: "Current vector content." }, "PATCH");
    await currentWork.settle();
    const currentRevision = revisionOf(database, id);
    const afterPatch = { patchStatus: patched.status, revisionChanged: oldRevision !== currentRevision, vectorRevisionMatches: storedVector.metadata.topic_revision === currentRevision };

    await reconcile(env);
    const afterReconcile = vectorStatusOf(database, id);
    releaseOldUpsert.resolve();
    await oldWork.settle();
    const afterLateUpsert = { vectorRevisionMatches: storedVector.metadata.topic_revision === currentRevision, vectorStatus: vectorStatusOf(database, id) };
    await reconcile(env);
    return {
      afterPatch, afterReconcile, afterLateUpsert,
      final: { vectorRevisionMatches: storedVector.metadata.topic_revision === currentRevision, vectorStatus: vectorStatusOf(database, id) },
    };
  });
}

test("late old vector upsert: the patch stores the current revision first", async () => {
  const { afterPatch } = await lateOldUpsert();

  assert.deepEqual(afterPatch, { patchStatus: 200, revisionChanged: true, vectorRevisionMatches: true });
});

test("late old vector upsert: reconciling before it completes indexes the current revision", async () => {
  const { afterReconcile } = await lateOldUpsert();

  assert.equal(afterReconcile, "indexed");
});

test("late old vector upsert: after it completes the current revision is requeued", async () => {
  const { afterLateUpsert } = await lateOldUpsert();

  assert.deepEqual(afterLateUpsert, { vectorRevisionMatches: true, vectorStatus: "queued" });
});

test("late old vector upsert: the next reconciliation repairs it and indexes the current revision", async () => {
  const { final } = await lateOldUpsert();

  assert.deepEqual(final, { vectorRevisionMatches: true, vectorStatus: "indexed" });
});
