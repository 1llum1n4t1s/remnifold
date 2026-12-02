import test, { assert } from "./support/test.mjs";
import { HttpError, isD1Overload, isMemoryRow, queryInteger, readJson } from "../src/http-rules.ts";

const MAX_BODY = 2 * 1024 * 1024;
const validRow = () => ({
  id: "m1", custom_id: "c1", container_tag: "tag", content: "text", metadata_json: "{}", entity_context: null,
  status: "done", is_forgotten: 0, embedding_status: "done", fact_status: "done", embedding_model: null, fact_model: null,
  embedded_at: null, facts_extracted_at: null, enrichment_error: null, topic_status: "done", topic_model: null,
  topics_extracted_at: null, topic_revision: null, embedding_json: null, vector_status: "done", vector_mutation_id: null,
  vector_attempted_at: null, created_at: "2026-01-01T00:00:00.000Z", updated_at: "2026-01-01T00:00:00.000Z",
});
const post = (body, headers = {}) => new Request("https://example.test/v4/search", { method: "POST", body, headers });
const httpError = (status, message) => (error) => error instanceof HttpError && error.status === status && error.message === message;

// ---- isMemoryRow ----

test("isMemoryRow: a complete row with every nullable column null", () => {
  assert.equal(isMemoryRow(validRow()), true);
});

test("isMemoryRow: a complete row with every nullable column filled", () => {
  const row = {
    ...validRow(), entity_context: "ctx", embedding_model: "m", fact_model: "f", embedded_at: "t", facts_extracted_at: "t",
    enrichment_error: "e", topic_model: "tm", topics_extracted_at: "t", topic_revision: "r", embedding_json: "[]",
    vector_mutation_id: "v", vector_attempted_at: "t",
  };
  assert.equal(isMemoryRow(row), true);
});

for (const [name, value] of [["null", null], ["an array", []], ["a string", "row"]]) {
  test(`isMemoryRow: ${name} is not a row`, () => {
    assert.equal(isMemoryRow(value), false);
  });
}

test("isMemoryRow: a missing required column", () => {
  const { content: _content, ...row } = validRow();
  assert.equal(isMemoryRow(row), false);
});

test("isMemoryRow: a numeric column holding a string", () => {
  assert.equal(isMemoryRow({ ...validRow(), is_forgotten: "0" }), false);
});

test("isMemoryRow: a nullable column holding a number", () => {
  assert.equal(isMemoryRow({ ...validRow(), topic_revision: 1 }), false);
});

test("isMemoryRow: a nullable column left undefined", () => {
  assert.equal(isMemoryRow({ ...validRow(), embedding_json: undefined }), false);
});

// ---- readJson ----

test("readJson: an empty body is an empty object", async () => {
  assert.deepEqual(await readJson(post("")), {});
});

test("readJson: a request without a body is an empty object", async () => {
  assert.deepEqual(await readJson(new Request("https://example.test/", { method: "GET" })), {});
});

test("readJson: a JSON object", async () => {
  assert.deepEqual(await readJson(post('{"q":"memo","limit":3}')), { q: "memo", limit: 3 });
});

test("readJson: a leading byte order mark is dropped", async () => {
  assert.deepEqual(await readJson(post("﻿{\"a\":1}")), { a: 1 });
});

test("readJson: a multibyte character split across chunks", async () => {
  const bytes = new TextEncoder().encode('{"q":"あ"}');
  const split = bytes.indexOf(0xe3) + 1;
  const stream = new ReadableStream({
    start(controller) {
      controller.enqueue(bytes.slice(0, split));
      controller.enqueue(bytes.slice(split));
      controller.close();
    },
  });
  const request = new Request("https://example.test/", { method: "POST", body: stream, duplex: "half" });
  assert.deepEqual(await readJson(request), { q: "あ" });
});

for (const [name, body] of [["an array", "[1]"], ["null", "null"], ["a number", "3"], ["a string", '"x"']]) {
  test(`readJson: ${name} is not an object`, async () => {
    await assert.rejects(readJson(post(body)), httpError(400, "JSON body must be an object"));
  });
}

test("readJson: malformed JSON", async () => {
  await assert.rejects(readJson(post("{")), httpError(400, "Invalid JSON body"));
});

test("readJson: a declared length over the limit is refused before reading", async () => {
  await assert.rejects(readJson(post("{}", { "content-length": String(MAX_BODY + 1) })), httpError(413, "Request body is too large"));
});

test("readJson: a declared length exactly at the limit is read", async () => {
  assert.deepEqual(await readJson(post("{}", { "content-length": String(MAX_BODY) })), {});
});

test("readJson: a body over the limit without a declared length", async () => {
  await assert.rejects(readJson(post(`{"q":"${"a".repeat(MAX_BODY)}"}`)), httpError(413, "Request body is too large"));
});

test("readJson: a body of exactly the limit is accepted", async () => {
  const filler = "a".repeat(MAX_BODY - '{"q":""}'.length);
  assert.equal((await readJson(post(`{"q":"${filler}"}`))).q.length, filler.length);
});

// ---- isD1Overload ----

test("isD1Overload: the overload message", () => {
  assert.equal(isD1Overload(new Error("D1_ERROR: D1 DB is overloaded. Requests queued for too long.")), true);
});

test("isD1Overload: a bare string", () => {
  assert.equal(isD1Overload("D1 DB is overloaded"), true);
});

test("isD1Overload: the message wrapped in a cause", () => {
  assert.equal(isD1Overload(new Error("failed", { cause: new Error("D1 DB is overloaded") })), true);
});

test("isD1Overload: the message at the deepest followed cause", () => {
  const error = new Error("0", { cause: new Error("1", { cause: new Error("2", { cause: new Error("D1 DB is overloaded") }) }) });
  assert.equal(isD1Overload(error), true);
});

test("isD1Overload: the message one cause past the limit", () => {
  const error = new Error("0", { cause: new Error("1", { cause: new Error("2", { cause: new Error("3", { cause: new Error("D1 DB is overloaded") }) }) }) });
  assert.equal(isD1Overload(error), false);
});

for (const [name, value] of [["another error", new Error("boom")], ["null", null], ["a number", 503], ["an object with the text", { message: "D1 DB is overloaded" }]]) {
  test(`isD1Overload: ${name}`, () => {
    assert.equal(isD1Overload(value), false);
  });
}

// ---- queryInteger ----

const url = (query) => new URL(`https://example.test/v4/topics${query}`);

test("queryInteger: an absent parameter uses the fallback", () => {
  assert.equal(queryInteger(url(""), "limit", 20, 100), 20);
});

test("queryInteger: a digit string", () => {
  assert.equal(queryInteger(url("?limit=7"), "limit", 20, 100), 7);
});

test("queryInteger: a value above the maximum is capped", () => {
  assert.equal(queryInteger(url("?limit=500"), "limit", 20, 100), 100);
});

test("queryInteger: zero", () => {
  assert.throws(() => queryInteger(url("?limit=0"), "limit", 20, 100), httpError(400, "limit and page must be positive integers"));
});

for (const value of ["abc", "-1", "1.5", "", "1e3", "٣"]) {
  test(`queryInteger: ${JSON.stringify(value)} is not a digit string`, () => {
    assert.throws(() => queryInteger(url(`?page=${value}`), "page", 1, 100), httpError(400, "page must be a positive integer"));
  });
}
