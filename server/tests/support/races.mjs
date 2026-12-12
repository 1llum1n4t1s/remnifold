import { assert } from "./test.mjs";
import { applyMigrations } from "./migrations.mjs";
import { DatabaseSync } from "./sqlite.mjs";
import worker from "../../src/index.ts";

// D1 の呼び出しを途中で差し込める adapter。割り込みの関数は値を記録するだけにし、検証は呼び出しの後で行う。
export function d1Adapter(database) {
  let beforeFirst;
  let beforeAll;
  let beforeRun;
  let beforeBatch;

  function prepare(sql) {
    const operation = (values = []) => ({
      sql,
      values,
      bind: (...nextValues) => operation(nextValues),
      first: async () => {
        const row = database.prepare(sql).get(...values);
        if (beforeFirst) return beforeFirst(sql, row);
        return row;
      },
      all: async () => {
        const results = database.prepare(sql).all(...values);
        return { results: beforeAll ? await beforeAll(sql, results, values) : results };
      },
      run: async () => {
        if (beforeRun) await beforeRun(sql, values);
        const result = database.prepare(sql).run(...values);
        return { meta: { changes: Number(result.changes) } };
      },
      batch: () => {
        if (/^\s*(?:SELECT|WITH|PRAGMA)\b/iu.test(sql)) {
          return { results: database.prepare(sql).all(...values), meta: { changes: 0 } };
        }
        const result = database.prepare(sql).run(...values);
        return { results: [], meta: { changes: Number(result.changes) } };
      },
    });
    return operation();
  }

  return {
    prepare,
    batch: async (operations) => {
      if (beforeBatch) await beforeBatch(operations);
      return database.transaction(() => operations.map((operation) => operation.batch()));
    },
    interceptFirst(callback) {
      beforeFirst = callback;
    },
    interceptAll(callback) {
      beforeAll = callback;
    },
    interceptRun(callback) {
      beforeRun = callback;
    },
    interceptBatch(callback) {
      beforeBatch = callback;
    },
  };
}

// 移行を当てた DB を開き、run の終わりに閉じる。
export async function withDatabase(run) {
  const database = new DatabaseSync(":memory:");
  try {
    database.exec("PRAGMA foreign_keys = ON");
    applyMigrations(database);
    return await run({ database, DB: d1Adapter(database) });
  } finally {
    database.close();
  }
}

// 時計を固定し、元へ戻す関数を返す。
export function freezeDate(fixedTime) {
  const OriginalDate = globalThis.Date;
  globalThis.Date = class extends OriginalDate {
    constructor(...args) {
      super(...(args.length === 0 ? [fixedTime] : args));
    }
    static now() {
      return OriginalDate.parse(fixedTime);
    }
  };
  return () => {
    globalThis.Date = OriginalDate;
  };
}

export function deferred() {
  let resolvePromise;
  const promise = new Promise((resolve) => {
    resolvePromise = resolve;
  });
  return { promise, resolve: resolvePromise };
}

export function embedding(first = 1, second = 0) {
  const values = Array(1_024).fill(0);
  values[0] = first;
  values[1] = second;
  return values;
}

export function enrichment(facts, topics) {
  return {
    choices: [{ message: { content: JSON.stringify({ facts, topics }) } }],
  };
}

export function baseEnvironment(DB, overrides = {}) {
  return {
    DB,
    MEMORY_API_KEY: "test-key",
    AI_ENRICHMENT_MODE: "off",
    AI: { run: async () => { throw new Error("AI should not run"); } },
    MEMORY_VECTORS: {},
    ...overrides,
  };
}

export function request(path, body, method = "POST") {
  return new Request(`https://memory.example${path}`, {
    method,
    headers: { Authorization: "Bearer test-key", "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
}

// waitUntil に渡された仕事を集め、settle で全部の完了を待つ。
export function collector() {
  const waits = [];
  let scheduled = 0;
  return {
    ctx: { waitUntil: (promise) => { scheduled += 1; waits.push(promise); } },
    settle: async () => { while (waits.length > 0) await Promise.all(waits.splice(0)); },
    scheduledCount: () => scheduled,
  };
}

export const idle = { waitUntil() {} };

export function send(env, ctx, path, body, method = "POST") {
  return worker.fetch(request(path, body, method), env, ctx);
}

// 保存は 201 で成功する前提の準備。ステータスの検証はここで行い、テスト本文は結果だけを確かめる。
export async function save(env, ctx, body) {
  const response = await send(env, ctx, "/v3/documents", body);
  assert.equal(response.status, 201, "document save");
  return response.json();
}

export async function forget(env, ctx, containerTag, target) {
  const response = await send(env, ctx, "/v4/memories", { containerTag, ...target }, "DELETE");
  assert.equal(response.status, 200, "document forget");
  return response.json();
}

export function getDocument(env, ctx, id) {
  return worker.fetch(new Request(`https://memory.example/v3/documents/${id}`, {
    headers: { Authorization: "Bearer test-key" },
  }), env, ctx);
}

export async function search(env, ctx, body) {
  const response = await send(env, ctx, "/v4/search", body);
  return response.json();
}

export async function list(env, ctx, body) {
  const response = await send(env, ctx, "/v3/documents/list", body);
  return response.json();
}

// cron を始めるだけで、完了は待たない。
export function startReconcile(env, ctx, event = {}) {
  worker.scheduled(event, env, ctx);
}

// cron を 1 回走らせ、予約された仕事の完了を待つ。
export async function reconcile(env, event = {}) {
  const waits = [];
  worker.scheduled(event, env, { waitUntil: (promise) => waits.push(promise) });
  await Promise.all(waits);
}

export function plain(row) {
  return row === undefined ? undefined : { ...row };
}

export function plainRows(rows) {
  return rows.map((row) => ({ ...row }));
}

export function revisionOf(database, id) {
  return database.prepare("SELECT topic_revision FROM memories WHERE id = ?").get(id).topic_revision;
}

export function vectorStatusOf(database, id) {
  return database.prepare("SELECT vector_status FROM memories WHERE id = ?").get(id).vector_status;
}

export function isForgotten(database, id) {
  return database.prepare("SELECT is_forgotten FROM memories WHERE id = ?").get(id).is_forgotten;
}

export function seedEmbedding(database, id, values, vectorStatus = "pending") {
  database.prepare(
    "UPDATE memories SET embedding_json = ?, embedding_status = 'done', vector_status = ? WHERE id = ?",
  ).run(JSON.stringify(values), vectorStatus, id);
}
