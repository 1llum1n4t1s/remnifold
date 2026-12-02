import test, { assert } from "./support/test.mjs";
import { memberStale, nextSourceCursor, pageSize, parseSourceCursor, sourceEntry } from "../src/organization-source-rules.ts";

const token = (items) => encodeURIComponent(JSON.stringify(items));
const parse = (cursor, kind = "summary") => parseSourceCursor(cursor, "doc", kind, "root", "r1");
const direct = (after = "m-1") => [2, "doc", "summary", "root", "r1", "direct", "", after];
const group = (g, after) => [2, "doc", "summary", "root", "r1", "group", g, after];
const rejection = (reason) => ({ rejection: reason });
const row = (overrides = {}) => ({ id: "m-1", containerTag: "space", createdAt: "c", updatedAt: "u", revision: "r1", forgotten: 0, generated: 0, checkpoint: 0, filepath: null, filepathTruncated: 0, ...overrides });
const member = (overrides = {}) => ({ id: "m-1", source_revision: "r1", ...overrides });
const at = (phase, g = "", after = "") => ({ phase, group: g, after });

// ---- parseSourceCursor ----

test("parseSourceCursor: a direct position", () => {
  assert.deepEqual(parse(token(direct())), { position: { phase: "direct", group: "", after: "m-1" } });
});

test("parseSourceCursor: a group position", () => {
  assert.deepEqual(parse(token(group("g1", "3"))), { position: { phase: "group", group: "g1", after: "3" } });
});

test("parseSourceCursor: a checkpoint position", () => {
  const cursor = token([2, "doc", "checkpoint", "root", "r1", "checkpoint", "", "m-9"]);
  assert.deepEqual(parse(cursor, "checkpoint"), { position: { phase: "checkpoint", group: "", after: "m-9" } });
});

test("parseSourceCursor: a cursor of 2049 characters", () => {
  assert.deepEqual(parse("a".repeat(2049)), rejection("invalid"));
});

test("parseSourceCursor: a cursor that is not valid percent-encoding", () => {
  assert.deepEqual(parse("%"), rejection("invalid"));
});

test("parseSourceCursor: a cursor that is not JSON", () => {
  assert.deepEqual(parse("not-json"), rejection("invalid"));
});

test("parseSourceCursor: JSON that is not an array", () => {
  assert.deepEqual(parse(token({ a: 1 })), rejection("invalid"));
});

test("parseSourceCursor: an array of 7 items", () => {
  assert.deepEqual(parse(token(direct().slice(0, 7))), rejection("invalid"));
});

test("parseSourceCursor: an old cursor version", () => {
  assert.deepEqual(parse(token([1, ...direct().slice(1)])), rejection("invalid"));
});

test("parseSourceCursor: an item that is not a string", () => {
  assert.deepEqual(parse(token([2, "doc", "summary", "root", 5, "direct", "", "m-1"])), rejection("invalid"));
});

test("parseSourceCursor: a cursor for another document", () => {
  assert.deepEqual(parse(token([2, "other", ...direct().slice(2)])), rejection("restart"));
});

test("parseSourceCursor: a cursor for another kind", () => {
  assert.deepEqual(parse(token([2, "doc", "checkpoint", ...direct().slice(3)])), rejection("restart"));
});

test("parseSourceCursor: a cursor for another root", () => {
  assert.deepEqual(parse(token([2, "doc", "summary", "other", ...direct().slice(4)])), rejection("restart"));
});

test("parseSourceCursor: a cursor for another revision", () => {
  assert.deepEqual(parse(token([2, "doc", "summary", "root", "r0", ...direct().slice(5)])), rejection("restart"));
});

test("parseSourceCursor: another document with an unknown phase (restart wins)", () => {
  assert.deepEqual(parse(token([2, "other", "summary", "root", "r1", "x", "", "m-1"])), rejection("restart"));
});

test("parseSourceCursor: an unknown phase", () => {
  assert.deepEqual(parse(token([2, "doc", "summary", "root", "r1", "x", "", "m-1"])), rejection("invalid"));
});

test("parseSourceCursor: a group id of 65 characters", () => {
  assert.deepEqual(parse(token(group("g".repeat(65), "1"))), rejection("invalid"));
});

test("parseSourceCursor: a group id of 64 characters", () => {
  const id = "g".repeat(64);
  assert.deepEqual(parse(token(group(id, "1"))), { position: { phase: "group", group: id, after: "1" } });
});

test("parseSourceCursor: an after value of 65 characters", () => {
  assert.deepEqual(parse(token(direct("m".repeat(65)))), rejection("invalid"));
});

test("parseSourceCursor: a checkpoint cursor with a direct phase", () => {
  const cursor = token([2, "doc", "checkpoint", "root", "r1", "direct", "", "m-1"]);
  assert.deepEqual(parse(cursor, "checkpoint"), rejection("invalid"));
});

test("parseSourceCursor: a checkpoint cursor with a group id", () => {
  const cursor = token([2, "doc", "checkpoint", "root", "r1", "checkpoint", "g1", "m-1"]);
  assert.deepEqual(parse(cursor, "checkpoint"), rejection("invalid"));
});

test("parseSourceCursor: a summary cursor with a checkpoint phase", () => {
  assert.deepEqual(parse(token([2, "doc", "summary", "root", "r1", "checkpoint", "", "m-1"])), rejection("invalid"));
});

test("parseSourceCursor: a group phase without a group id", () => {
  assert.deepEqual(parse(token(group("", "1"))), rejection("invalid"));
});

test("parseSourceCursor: a group part that is not digits", () => {
  assert.deepEqual(parse(token(group("g1", "abc"))), rejection("invalid"));
});

test("parseSourceCursor: a group part of 6 digits", () => {
  assert.deepEqual(parse(token(group("g1", "100000"))), rejection("invalid"));
});

test("parseSourceCursor: a group part of 10001", () => {
  assert.deepEqual(parse(token(group("g1", "10001"))), rejection("invalid"));
});

test("parseSourceCursor: a group part of 10000", () => {
  assert.deepEqual(parse(token(group("g1", "10000"))), { position: { phase: "group", group: "g1", after: "10000" } });
});

test("parseSourceCursor: a direct phase with a group id", () => {
  assert.deepEqual(parse(token([2, "doc", "summary", "root", "r1", "direct", "g1", "m-1"])), rejection("invalid"));
});

test("parseSourceCursor: a direct phase with an empty after value", () => {
  assert.deepEqual(parse(token(direct(""))), rejection("invalid"));
});

// ---- pageSize ----

test("pageSize: the default of 50", () => {
  assert.equal(pageSize(50), 50);
});

test("pageSize: a value above 50", () => {
  assert.equal(pageSize(1000), 50);
});

test("pageSize: a value of 1", () => {
  assert.equal(pageSize(1), 1);
});

test("pageSize: zero", () => {
  assert.equal(pageSize(0), 1);
});

test("pageSize: a negative value", () => {
  assert.equal(pageSize(-5), 1);
});

test("pageSize: a fraction", () => {
  assert.equal(pageSize(7.9), 7);
});

test("pageSize: NaN", () => {
  assert.equal(pageSize(Number.NaN), 50);
});

test("pageSize: Infinity", () => {
  assert.equal(pageSize(Number.POSITIVE_INFINITY), 50);
});

// ---- memberStale ----

test("memberStale: a current revision in the direct phase", () => {
  assert.equal(memberStale(row(), member(), "direct"), false);
});

test("memberStale: a changed revision", () => {
  assert.equal(memberStale(row({ revision: "r2" }), member(), "direct"), true);
});

test("memberStale: a group part that was never read", () => {
  assert.equal(memberStale(row(), member({ total: null, read_offset: 0 }), "group"), true);
});

test("memberStale: a group part without a total", () => {
  assert.equal(memberStale(row(), member({ read_offset: 0 }), "group"), true);
});

test("memberStale: a group part that is partly read", () => {
  assert.equal(memberStale(row(), member({ total: 10, read_offset: 9 }), "group"), true);
});

test("memberStale: a group part that is fully read", () => {
  assert.equal(memberStale(row(), member({ total: 10, read_offset: 10 }), "group"), false);
});

test("memberStale: unread totals are ignored outside the group phase", () => {
  assert.equal(memberStale(row(), member({ total: null }), "checkpoint"), false);
});

// ---- sourceEntry ----

test("sourceEntry: an ordinary document", () => {
  assert.deepEqual(sourceEntry(row(), member(), at("direct")), { id: "m-1", containerTag: "space", createdAt: "c", updatedAt: "u", sourceKind: "document" });
});

test("sourceEntry: a checkpoint document", () => {
  assert.equal(sourceEntry(row({ checkpoint: 1 }), member(), at("direct")).sourceKind, "checkpoint");
});

test("sourceEntry: a capture part in a group", () => {
  assert.deepEqual(sourceEntry(row({ checkpoint: 1 }), member({ part: 3 }), at("group", "g1", "2")), {
    id: "m-1", containerTag: "space", createdAt: "c", updatedAt: "u", sourceKind: "capturePart", groupId: "g1", part: 3,
  });
});

test("sourceEntry: a file path", () => {
  assert.deepEqual(sourceEntry(row({ filepath: "D:/記憶/a.jsonl" }), member(), at("direct")).filepath, "D:/記憶/a.jsonl");
});

test("sourceEntry: a blank file path", () => {
  assert.equal("filepath" in sourceEntry(row({ filepath: "  " }), member(), at("direct")), false);
});

test("sourceEntry: a file path the database marked as truncated", () => {
  const source = sourceEntry(row({ filepath: "kept", filepathTruncated: 1 }), member(), at("direct"));
  assert.deepEqual([source.filepathTruncated, "filepath" in source], [true, false]);
});

test("sourceEntry: a file path of 4097 characters", () => {
  const source = sourceEntry(row({ filepath: "p".repeat(4097) }), member(), at("direct"));
  assert.deepEqual([source.filepathTruncated, "filepath" in source], [true, false]);
});

test("sourceEntry: a file path of 4096 characters", () => {
  const path = "p".repeat(4096);
  const source = sourceEntry(row({ filepath: path }), member(), at("direct"));
  assert.deepEqual([source.filepath, "filepathTruncated" in source], [path, false]);
});

// ---- nextSourceCursor ----

test("nextSourceCursor: a group position", () => {
  const cursor = nextSourceCursor("doc", "summary", "root", "r1", at("group", "g1", "3"));
  assert.equal(cursor, "%5B2%2C%22doc%22%2C%22summary%22%2C%22root%22%2C%22r1%22%2C%22group%22%2C%22g1%22%2C%223%22%5D");
});

test("nextSourceCursor: a position that parseSourceCursor accepts back", () => {
  const cursor = nextSourceCursor("doc", "summary", "root", "r1", at("group", "g1", "3"));
  assert.deepEqual(parse(cursor), { position: at("group", "g1", "3") });
});
