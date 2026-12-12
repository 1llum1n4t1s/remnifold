import test, { assert } from "./support/test.mjs";
import {
  baseEnvironment, collector, deferred, embedding, enrichment, idle, plain, save, search, send,
  startReconcile, withDatabase,
} from "./support/races.mjs";

const PAYLOAD = {
  title: "Project checkpoint",
  overview: "A safe restart checkpoint.",
  verified: ["Twenty source records were stored."],
  unverified: ["A future choice is not verified."],
  unresolved: ["Choose the next milestone."],
  nextActions: ["Review the open milestone."],
};

const EMPTY_CHECKPOINT = { title: "Scheduled checkpoint", overview: "Scheduled consolidation.", verified: [], unverified: [], unresolved: [], nextActions: [] };

function consolidationAi(payload, onConsolidation = () => {}) {
  return {
    run: async (_model, input) => {
      if (input.text) return { data: [embedding()] };
      if (input.response_format?.json_schema?.name === "memory_consolidation") {
        await onConsolidation();
        return { choices: [{ message: { content: JSON.stringify(payload) } }] };
      }
      return enrichment([{ subject: "duplicate", predicate: "must", object: "not publish", confidence: 1, exclusive: true }], ["Checkpoint"]);
    },
  };
}

function enabledEnvironment(DB, ai) {
  return baseEnvironment(DB, { AI_ENRICHMENT_MODE: "on", AI: ai, MEMORY_VECTORS: { upsert: async () => ({ mutationId: "checkpoint-vector" }) } });
}

async function saveSource(env, index, project = "consolidation-project") {
  return save(env, idle, { containerTag: "memories", customId: `consolidation-source-${index}`, content: `Verified source ${index}`, metadata: { sm_project_id: project } });
}

const consolidate = (env, ctx) => send(env, ctx, "/v4/consolidate", { projectId: "consolidation-project", force: true });

// 履歴を段階まで進める。各段階の結果を記録し、検証は呼び出し側が行う。
async function consolidationHistory(upTo) {
  return withDatabase(async ({ database, DB }) => {
    const disabledEnv = baseEnvironment(DB);
    const sourceIds = [];
    for (let index = 0; index < 20; index += 1) sourceIds.push((await saveSource(disabledEnv, index)).id);
    const work = collector();
    const ai = consolidationAi(PAYLOAD);
    const env = enabledEnvironment(DB, ai);
    const history = {};
    const stages = [
      async () => {
        const response = await consolidate(env, work.ctx);
        history.first = { status: response.status, body: await response.json() };
        await work.settle();
        const { body } = history.first;
        history.firstSummary = plain(database.prepare("SELECT is_forgotten, fact_status, metadata_json FROM memories WHERE id = ?").get(body.memoryId));
        history.firstFacts = database.prepare("SELECT COUNT(*) AS count FROM facts WHERE source_memory_id = ?").get(body.memoryId).count;
        history.sourceIds = sourceIds;
      },
      async () => {
        sourceIds.push((await saveSource(disabledEnv, 20)).id);
        const response = await consolidate({ ...env, AI: { run: async () => { throw new Error("AI unavailable"); } } }, work.ctx);
        const { body } = history.first;
        history.failed = {
          status: response.status,
          consolidationStatus: database.prepare("SELECT status FROM memory_consolidations WHERE id = ?").get(body.consolidationId).status,
          summaryForgotten: database.prepare("SELECT is_forgotten FROM memories WHERE id = ?").get(body.memoryId).is_forgotten,
        };
      },
      async () => {
        const entered = deferred();
        const release = deferred();
        const racingEnv = enabledEnvironment(DB, consolidationAi(PAYLOAD, async () => { entered.resolve(); await release.promise; }));
        const second = consolidate(racingEnv, work.ctx);
        await entered.promise;
        history.competing = await (await consolidate(racingEnv, work.ctx)).json();
        release.resolve();
        history.second = await (await second).json();
        await work.settle();
        history.firstSummaryAfterSecond = database.prepare("SELECT is_forgotten FROM memories WHERE id = ?").get(history.first.body.memoryId).is_forgotten;
      },
      async () => {
        const patched = await send(disabledEnv, idle, `/v3/documents/${sourceIds[0]}`, { content: "Mutated source invalidates its checkpoint." }, "PATCH");
        history.patched = {
          status: patched.status,
          activeConsolidations: database.prepare("SELECT COUNT(*) AS count FROM memory_consolidations WHERE status = 'active'").get().count,
          summaryForgotten: database.prepare("SELECT is_forgotten FROM memories WHERE id = ?").get(history.second.memoryId).is_forgotten,
        };
      },
      async () => {
        const third = await (await consolidate(env, work.ctx)).json();
        await work.settle();
        const forgotten = await send(disabledEnv, idle, "/v4/memories", { containerTag: "memories", documentId: third.memoryId }, "DELETE");
        history.selfForget = {
          status: forgotten.status,
          consolidationStatus: database.prepare("SELECT status FROM memory_consolidations WHERE id = ?").get(third.consolidationId).status,
          activePointer: database.prepare("SELECT active_consolidation_id FROM memory_consolidation_projects WHERE project_key = ?").get("project:consolidation-project").active_consolidation_id,
        };
      },
      async () => {
        history.afterSelfForget = (await (await consolidate(env, work.ctx)).json()).status;
        await work.settle();
      },
    ];
    for (const stage of stages.slice(0, upTo)) await stage();
    return history;
  });
}

test("consolidation publishes revision 1 over every source record", async () => {
  const { first, sourceIds } = await consolidationHistory(1);

  assert.deepEqual(
    { status: first.status, state: first.body.status, revision: first.body.revision, sourceCount: first.body.sourceCount, sourceMemoryIds: [...first.body.sourceMemoryIds].sort() },
    { status: 200, state: "consolidated", revision: 1, sourceCount: 20, sourceMemoryIds: [...sourceIds].sort() },
  );
});

test("the published checkpoint summary is live, marked as a consolidation and has no facts", async () => {
  const { firstSummary, firstFacts } = await consolidationHistory(1);

  assert.deepEqual(
    { isForgotten: firstSummary.is_forgotten, factStatus: firstSummary.fact_status, marked: JSON.parse(firstSummary.metadata_json).sm_consolidation, facts: firstFacts },
    { isForgotten: 0, factStatus: "disabled", marked: true, facts: 0 },
  );
});

test("a failed consolidation answers 500 and keeps the previous checkpoint active", async () => {
  const { failed } = await consolidationHistory(2);

  assert.deepEqual(failed, { status: 500, consolidationStatus: "active", summaryForgotten: 0 });
});

test("a consolidation started while another holds the lease answers busy", async () => {
  const { competing } = await consolidationHistory(3);

  assert.equal(competing.status, "busy");
});

test("the leased consolidation publishes revision 2 over 21 sources and retires the prior checkpoint", async () => {
  const { second, firstSummaryAfterSecond } = await consolidationHistory(3);

  assert.deepEqual(
    { revision: second.revision, sourceCount: second.sourceCount, priorSummaryForgotten: firstSummaryAfterSecond },
    { revision: 2, sourceCount: 21, priorSummaryForgotten: 1 },
  );
});

test("patching a source invalidates the active checkpoint and retires its summary", async () => {
  const { patched } = await consolidationHistory(4);

  assert.deepEqual(patched, { status: 200, activeConsolidations: 0, summaryForgotten: 1 });
});

test("forgetting the checkpoint summary invalidates its consolidation and clears the active pointer", async () => {
  const { selfForget } = await consolidationHistory(5);

  assert.deepEqual(selfForget, { status: 200, consolidationStatus: "invalid", activePointer: null });
});

test("consolidating again after forgetting the summary publishes a new checkpoint", async () => {
  const { afterSelfForget } = await consolidationHistory(6);

  assert.equal(afterSelfForget, "consolidated");
});

test("hard delete atomically invalidates a consolidation published after its pre-read", async () => {
  await withDatabase(async ({ database, DB }) => {
    const env = baseEnvironment(DB);
    const source = await save(env, idle, { containerTag: "memories", customId: "hard-delete-source", content: "Source deleted during publication.", metadata: { sm_project_id: "hard-delete-project" } });
    const sourceRevision = database.prepare("SELECT topic_revision FROM memories WHERE id = ?").get(source.id).topic_revision;
    let injected = false;
    DB.interceptBatch(async (operations) => {
      if (injected || !operations.some((operation) => operation.sql.trim() === "DELETE FROM memories WHERE id = ?")) return;
      injected = true;
      const now = "2026-09-12T00:00:00.000Z";
      database.prepare(
        `INSERT INTO memories(id, custom_id, container_tag, content, metadata_json, status, is_forgotten,
           embedding_status, fact_status, vector_status, topic_status, topic_revision, created_at, updated_at)
         VALUES (?, ?, 'memories', 'Racing summary', ?, 'done', 0, 'disabled', 'disabled', 'disabled',
           'disabled', ?, ?, ?)`,
      ).run("racing-summary", "racing-summary", JSON.stringify({ sm_consolidation: true }), "racing-revision", now, now);
      database.prepare(
        `INSERT INTO memory_consolidation_projects(project_key, project_id, source_container_tag, revision,
           active_consolidation_id, last_success_at, created_at, updated_at)
         VALUES ('project:hard-delete-project', 'hard-delete-project', 'memories', 1, 'racing-consolidation', ?, ?, ?)`,
      ).run(now, now, now);
      database.prepare(
        `INSERT INTO memory_consolidations(id, project_key, memory_id, revision, status, created_at, updated_at)
         VALUES ('racing-consolidation', 'project:hard-delete-project', 'racing-summary', 1, 'active', ?, ?)`,
      ).run(now, now);
      database.prepare(
        `INSERT INTO memory_consolidation_sources(consolidation_id, memory_id, source_revision)
         VALUES ('racing-consolidation', ?, ?)`,
      ).run(source.id, sourceRevision);
    });

    const deleted = await send(env, idle, `/v3/documents/${source.id}`, undefined, "DELETE");

    assert.deepEqual(
      {
        status: deleted.status,
        injected,
        consolidationStatus: database.prepare("SELECT status FROM memory_consolidations WHERE id = 'racing-consolidation'").get().status,
        summaryForgotten: database.prepare("SELECT is_forgotten FROM memories WHERE id = 'racing-summary'").get().is_forgotten,
        activePointer: database.prepare("SELECT active_consolidation_id FROM memory_consolidation_projects WHERE project_key = 'project:hard-delete-project'").get().active_consolidation_id,
      },
      { status: 204, injected: true, consolidationStatus: "invalid", summaryForgotten: 1, activePointer: null },
    );
  });
});

// 旧チェックポイントが 1,720 件のソースを持つ状態へ、新しいソースを足して統合する。
async function largeHistory(database, DB) {
  const now = "2026-09-12T00:00:00.000Z";
  database.prepare("INSERT INTO container_tags(tag, name, created_at, updated_at) VALUES ('memories', 'Memories', ?, ?)").run(now, now);
  database.prepare(
    `INSERT INTO memories(id, custom_id, container_tag, content, metadata_json, status, is_forgotten,
       embedding_status, fact_status, vector_status, topic_status, topic_revision, created_at, updated_at)
     VALUES ('large-summary-1', 'large-summary-1', 'memories', 'Previous needle checkpoint', ?, 'done', 0,
       'disabled', 'disabled', 'disabled', 'disabled', 'large-summary-revision', ?, ?)`,
  ).run(JSON.stringify({ sm_consolidation: true, sm_project_id: "large-project" }), now, now);
  database.prepare(
    `INSERT INTO memory_consolidation_projects(project_key, project_id, source_container_tag, revision,
       active_consolidation_id, last_success_at, created_at, updated_at)
     VALUES ('project:large-project', 'large-project', 'memories', 1, 'large-consolidation-1', ?, ?, ?)`,
  ).run(now, now, now);
  database.prepare(
    `INSERT INTO memory_consolidations(id, project_key, memory_id, revision, status, created_at, updated_at)
     VALUES ('large-consolidation-1', 'project:large-project', 'large-summary-1', 1, 'active', ?, ?)`,
  ).run(now, now);
  const insertMemory = database.prepare(
    `INSERT INTO memories(id, custom_id, container_tag, content, metadata_json, status, is_forgotten,
       embedding_status, fact_status, vector_status, topic_status, topic_revision, created_at, updated_at)
     VALUES (?, ?, 'memories', ?, ?, 'done', 0, 'disabled', 'disabled', 'disabled', 'disabled', ?, ?, ?)`,
  );
  const insertSource = database.prepare("INSERT INTO memory_consolidation_sources(consolidation_id, memory_id, source_revision) VALUES ('large-consolidation-1', ?, ?)");
  database.transaction(() => {
    for (let index = 0; index < 1_720; index += 1) {
      const id = `00000000-0000-4000-8000-${String(index).padStart(12, "0")}`;
      insertMemory.run(id, `large-${index}`, `Archived source ${index}`, JSON.stringify({ sm_project_id: "large-project" }), `revision-${index}`, now, now);
      insertSource.run(id, `revision-${index}`);
    }
  });
  const envOff = baseEnvironment(DB);
  await save(envOff, idle, { containerTag: "memories", customId: "large-new-source", content: "New source for the bounded checkpoint.", metadata: { sm_project_id: "large-project" } });
  const work = collector();
  const env = enabledEnvironment(DB, consolidationAi({ title: "Needle checkpoint", overview: "Bounded metadata checkpoint.", verified: [], unverified: [], unresolved: [], nextActions: [] }));
  const consolidated = await (await send(env, work.ctx, "/v4/consolidate", { projectId: "large-project", force: true })).json();
  await work.settle();
  return { envOff, consolidated, now };
}

test("a checkpoint over 1,721 sources stores a bounded metadata list and every source row", async () => {
  await withDatabase(async ({ database, DB }) => {
    const { consolidated } = await largeHistory(database, DB);

    const storedMetadata = database.prepare("SELECT metadata_json FROM memories WHERE id = ?").get(consolidated.memoryId).metadata_json;

    assert.deepEqual(
      {
        sourceCount: consolidated.sourceCount,
        returnedIds: consolidated.sourceMemoryIds.length,
        truncated: consolidated.sourceMemoryIdsTruncated,
        metadataUnder64KiB: new TextEncoder().encode(storedMetadata).length < 64 * 1024,
        storedIds: JSON.parse(storedMetadata).sourceMemoryIds.length,
        sourceRows: database.prepare("SELECT COUNT(*) AS count FROM memory_consolidation_sources WHERE consolidation_id = ?").get(consolidated.consolidationId).count,
      },
      { sourceCount: 1_721, returnedIds: 1_000, truncated: true, metadataUnder64KiB: true, storedIds: 1_000, sourceRows: 1_721 },
    );
  });
});

test("the active checkpoint wins index-only recall over 101 unrelated checkpoints and 60 crowding documents", async () => {
  await withDatabase(async ({ database, DB }) => {
    const { envOff, consolidated, now } = await largeHistory(database, DB);
    const insertCheckpoint = database.prepare(
      `INSERT INTO memories(id, custom_id, container_tag, content, metadata_json, status, is_forgotten,
         embedding_status, fact_status, vector_status, topic_status, topic_revision, created_at, updated_at)
       VALUES (?, ?, 'memories', 'Unrelated checkpoint', ?, 'done', 0, 'disabled', 'disabled',
         'disabled', 'disabled', ?, ?, ?)`,
    );
    const insertProject = database.prepare(
      `INSERT INTO memory_consolidation_projects(project_key, project_id, source_container_tag, revision,
         active_consolidation_id, last_success_at, created_at, updated_at)
       VALUES (?, ?, 'memories', 1, ?, ?, ?, ?)`,
    );
    const insertConsolidation = database.prepare(
      `INSERT INTO memory_consolidations(id, project_key, memory_id, revision, status, created_at, updated_at)
       VALUES (?, ?, ?, 1, 'active', ?, ?)`,
    );
    database.transaction(() => {
      for (let index = 0; index < 101; index += 1) {
        const projectId = `unrelated-project-${index}`;
        const metadata = JSON.stringify({
          sm_consolidation: true,
          sm_project_id: projectId,
          memoryIndex: { version: 1, title: "Unrelated checkpoint", description: "Other subject", sections: [], recallable: true },
        });
        insertCheckpoint.run(`unrelated-summary-${index}`, `unrelated-summary-${index}`, metadata, `unrelated-revision-${index}`, now, now);
        insertProject.run(`project:${projectId}`, projectId, `unrelated-consolidation-${index}`, now, now, now);
        insertConsolidation.run(`unrelated-consolidation-${index}`, `project:${projectId}`, `unrelated-summary-${index}`, now, now);
      }
    });
    for (let index = 0; index < 60; index += 1) {
      await save(envOff, idle, { containerTag: "memories", customId: `needle-crowd-${index}`, content: `needle crowd ${index}`, metadata: { sm_project_id: `crowd-${index}` } });
    }

    const { results: [first] } = await search(envOff, idle, { containerTag: "memories", q: "needle", indexOnly: true, limit: 20 });

    assert.deepEqual(
      { id: first.id, sourceMemoryIds: first.metadata.sourceMemoryIds.length },
      { id: consolidated.memoryId, sourceMemoryIds: 1_721 },
    );
  });
});

// 19・20・81 件の新しい記録と、3 日以上前の 1 件・81 件を持つ 4 つのプロジェクトを、毎日の cron で統合する。
async function dailyConsolidation(callback) {
  await withDatabase(async ({ database, DB }) => {
    const disabledEnv = baseEnvironment(DB);
    const seed = async (projectId, count) => {
      const ids = [];
      for (let index = 0; index < count; index += 1) {
        ids.push((await save(disabledEnv, idle, { containerTag: "memories", customId: `${projectId}-${index}`, content: `${projectId} memory ${index}`, metadata: { sm_project_id: projectId } })).id);
      }
      return ids;
    };
    await seed("fresh-nineteen", 19);
    await seed("fresh-twenty", 20);
    const bulkIds = await seed("initial-bulk", 81);
    database.prepare("UPDATE memories SET created_at = '2026-09-01T00:00:00.000Z' WHERE json_extract(metadata_json, '$.sm_project_id') = 'initial-bulk'").run();
    const [agedId] = await seed("aged-one", 1);
    database.prepare("UPDATE memories SET created_at = ? WHERE id = ?").run("2026-09-01T00:00:00.000Z", agedId);
    let consolidationCalls = 0;
    const env = enabledEnvironment(DB, consolidationAi(EMPTY_CHECKPOINT, () => { consolidationCalls += 1; }));
    const work = collector();
    startReconcile(env, work.ctx, { cron: "0 18 * * *" });
    await work.settle();
    await callback({ database, bulkIds, consolidationCalls });
  });
}

test("the daily consolidation runs at twenty memories or three days and skips nineteen fresh memories", async () => {
  await dailyConsolidation(({ database, consolidationCalls }) => {
    const active = new Set(database.prepare("SELECT project_key FROM memory_consolidations WHERE status = 'active'").all().map((row) => row.project_key));

    assert.deepEqual(
      {
        consolidationCalls,
        freshNineteen: active.has("project:fresh-nineteen"),
        freshTwenty: active.has("project:fresh-twenty"),
        agedOne: active.has("project:aged-one"),
        initialBulk: active.has("project:initial-bulk"),
      },
      { consolidationCalls: 5, freshNineteen: false, freshTwenty: true, agedOne: true, initialBulk: true },
    );
  });
});

test("the daily consolidation completes the initial backfill with every bulk source", async () => {
  await dailyConsolidation(({ database, bulkIds }) => {
    const bulkActive = database.prepare("SELECT id FROM memory_consolidations WHERE project_key = 'project:initial-bulk' AND status = 'active'").get();

    assert.deepEqual(
      {
        backfillCompleted: database.prepare("SELECT initial_backfill_completed FROM memory_consolidation_projects WHERE project_key = 'project:initial-bulk'").get().initial_backfill_completed,
        sources: database.prepare("SELECT COUNT(*) AS count FROM memory_consolidation_sources WHERE consolidation_id = ?").get(bulkActive.id).count,
      },
      { backfillCompleted: 1, sources: bulkIds.length },
    );
  });
});
