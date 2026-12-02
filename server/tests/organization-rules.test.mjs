import test, { assert } from "./support/test.mjs";
import {
  boundary, canonical, captureContinuation, captureGroupPrefix, capturePartDisagrees, capturePrefixOf, decodeRangeCursor, encodeRangeCursor,
  evidenceDates, fingerprint, groupProgress, prepareRequest, projectedMetadata, provenance, readOrganizationBody, recallClass,
  sourceDeferReason, summaryIndex, summaryMatches, summaryTopic, trimToByteBound, verifiedCaptureVariant,
} from "../src/organization-rules.ts";

const failure = (status, message) => ({ status, message });
const bad = (message) => failure(400, message);
const base64url = (text) => btoa(text).replaceAll("+", "-").replaceAll("/", "_").replace(/=+$/, "");
const token = (value) => base64url(JSON.stringify(value));

// ---- boundary ----

test("boundary: a window that ends before the content", () => {
  assert.equal(boundary("abcdef", 1, 3), 4);
});

test("boundary: a window that runs past the content", () => {
  assert.equal(boundary("abc", 1, 100), 3);
});

test("boundary: an empty content", () => {
  assert.equal(boundary("", 0, 8000), 0);
});

test("boundary: a window that would split a surrogate pair", () => {
  assert.equal(boundary("a\u{1F600}b", 0, 2), 1);
});

test("boundary: a window that ends right after a surrogate pair", () => {
  assert.equal(boundary("a\u{1F600}b", 0, 3), 3);
});

test("boundary: a window that ends on a lone high surrogate", () => {
  assert.equal(boundary("a\uD83Dx", 0, 2), 2);
});

test("boundary: a window that ends exactly at the content end", () => {
  assert.equal(boundary("a\u{1F600}", 0, 3), 3);
});

// ---- canonical ----

test("canonical: object keys are sorted at every depth", () => {
  assert.equal(canonical({ b: 1, a: [{ d: null, c: "x" }] }), '{"a":[{"c":"x","d":null}],"b":1}');
});

test("canonical: array order is kept", () => {
  assert.equal(canonical([3, 1, 2]), "[3,1,2]");
});

test("canonical: scalars", () => {
  assert.deepEqual([canonical("a\"b"), canonical(5), canonical(true), canonical(null)], ['"a\\"b"', "5", "true", "null"]);
});

test("canonical: empty containers", () => {
  assert.deepEqual([canonical({}), canonical([])], ["{}", "[]"]);
});

test("canonical: keys with non-ASCII characters", () => {
  assert.equal(canonical({ "記憶": 1, a: 2 }), '{"a":2,"記憶":1}');
});

// ---- provenance ----

test("provenance: every provenance field as a string", () => {
  assert.deepEqual(provenance({ sm_scope: "s", sm_project_id: "p", project: "q", title: "T" }), { sm_scope: "s", sm_project_id: "p", project: "q" });
});

test("provenance: fields that are not strings", () => {
  assert.deepEqual(provenance({ sm_scope: 1, sm_project_id: null, project: "q" }), { project: "q" });
});

test("provenance: an empty object", () => {
  assert.deepEqual(provenance({}), {});
});

// ---- recallClass ----

test("recallClass: a memory index marked not recallable", () => {
  assert.equal(recallClass({ memoryIndex: { recallable: false } }, "text"), "excluded");
});

test("recallClass: a memory index with recallable 0", () => {
  assert.equal(recallClass({ memoryIndex: { recallable: 0 } }, "text"), "excluded");
});

test("recallClass: a titled memory", () => {
  assert.equal(recallClass({ title: "T" }, "a plain note"), "automatic");
});

test("recallClass: an untitled plain note", () => {
  assert.equal(recallClass({}, "a plain note"), "manual");
});

test("recallClass: a memory index that is not an object", () => {
  assert.equal(recallClass({ memoryIndex: "x", title: "T" }, "a plain note"), "automatic");
});

// ---- fingerprint ----

const SPACE_MANUAL = "8d70577782e546d55e0830e8a417ae7c6be67c8bae7c4c5a2e68272ba0fa9dbf";
const SPACE_AUTOMATIC = "955da78cc3bad7ce67d0dee8a205d52f4863cd12587d449723e4fc50376e98ab";

test("fingerprint: a manual memory without provenance", async () => {
  assert.equal(await fingerprint("space", {}, "plain"), SPACE_MANUAL);
});

test("fingerprint: an automatic memory without provenance", async () => {
  assert.equal(await fingerprint("space", { title: "T" }, "plain"), SPACE_AUTOMATIC);
});

test("fingerprint: an automatic memory with every provenance field", async () => {
  const metadata = { sm_scope: "s", sm_project_id: "p", project: "q", title: "T" };
  assert.equal(await fingerprint("space", metadata, "plain"), "524548f05f3befb1fafee7ed14128c82469e9d4c3844ed4161cf71c159947279");
});

test("fingerprint: an excluded memory", async () => {
  assert.equal(await fingerprint("space", { memoryIndex: { recallable: false } }, "plain"), "bd12c765a450d842fc6112b2724e8e19c9dab19ab23fe1267e1b8b8d62131d4a");
});

test("fingerprint: a generated summary marked manual-only", async () => {
  assert.equal(await fingerprint("space", { title: "T", sm_organization_manual_only: true }, "plain", true), SPACE_MANUAL);
});

test("fingerprint: the manual-only mark on a source that is not generated", async () => {
  assert.equal(await fingerprint("space", { title: "T", sm_organization_manual_only: true }, "plain", false), SPACE_AUTOMATIC);
});

test("fingerprint: another container tag", async () => {
  assert.notEqual(await fingerprint("other", {}, "plain"), SPACE_MANUAL);
});

// ---- projectedMetadata ----

test("projectedMetadata: an empty object", () => {
  assert.deepEqual(projectedMetadata({}), {});
});

test("projectedMetadata: every allowed field at its limit", () => {
  const metadata = { title: "t".repeat(200), type: "y".repeat(40), filepath: "f".repeat(2048), sessionId: "s".repeat(160), rootSessionId: "r".repeat(160),
    sm_scope: "a".repeat(160), sm_project_id: "b".repeat(160), project: "c".repeat(160), sourceTimestamp: "d".repeat(64), completedAt: "e".repeat(64) };
  assert.deepEqual(projectedMetadata(metadata), metadata);
});

test("projectedMetadata: strings one character over their limit", () => {
  const metadata = { title: "t".repeat(201), type: "y".repeat(41), filepath: "f".repeat(2049), sessionId: "s".repeat(161), rootSessionId: "r".repeat(161),
    sm_scope: "a".repeat(161), sm_project_id: "b".repeat(161), project: "c".repeat(161), sourceTimestamp: "d".repeat(65), completedAt: "e".repeat(65) };
  assert.deepEqual(projectedMetadata(metadata), {});
});

test("projectedMetadata: fields outside the allow list", () => {
  assert.deepEqual(projectedMetadata({ title: "T", secret: "x", memoryIndex: {} }), { title: "T" });
});

test("projectedMetadata: numeric fields that are safe integers", () => {
  assert.deepEqual(projectedMetadata({ turn: 1, part: 2, parts: 3, captureVersion: 2 }), { turn: 1, part: 2, parts: 3, captureVersion: 2 });
});

test("projectedMetadata: numeric fields that are not safe integers", () => {
  assert.deepEqual(projectedMetadata({ turn: 1.5, part: "2", parts: 2 ** 53, captureVersion: null }), {});
});

test("projectedMetadata: topics are filtered and capped at 8", () => {
  const topics = ["a", 1, "b".repeat(81), "c".repeat(80), ...Array.from({ length: 9 }, (_, index) => `t${index}`)];
  assert.deepEqual(projectedMetadata({ topics }).topics, ["a", "c".repeat(80), "t0", "t1", "t2", "t3", "t4", "t5"]);
});

test("projectedMetadata: topics that are not an array", () => {
  assert.deepEqual(projectedMetadata({ topics: "a" }), {});
});

// ---- evidenceDates ----

const NO_DATES = { createdAt: null, updatedAt: null, sourceTimestamp: null, sourceUpdatedAt: null, completedAt: null, memoryIndexSourceUpdatedAt: null };

test("evidenceDates: no dates at all", () => {
  assert.deepEqual(evidenceDates({}, {}), NO_DATES);
});

test("evidenceDates: every date field in ISO form", () => {
  const row = { created_at: "2026-01-02T03:04:05+09:00", updated_at: "2026-01-03T00:00:00Z" };
  const metadata = { sourceTimestamp: "2026-02-03T00:00:00Z", sourceUpdatedAt: "2026-02-04T00:00:00Z", completedAt: "2026-02-05T00:00:00Z", memoryIndex: { sourceUpdatedAt: "2026-03-04T00:00:00.123Z" } };
  assert.deepEqual(evidenceDates(row, metadata), {
    createdAt: "2026-01-01T18:04:05.000Z", updatedAt: "2026-01-03T00:00:00.000Z", sourceTimestamp: "2026-02-03T00:00:00.000Z",
    sourceUpdatedAt: "2026-02-04T00:00:00.000Z", completedAt: "2026-02-05T00:00:00.000Z", memoryIndexSourceUpdatedAt: "2026-03-04T00:00:00.123Z",
  });
});

test("evidenceDates: a date without a time part", () => {
  assert.deepEqual(evidenceDates({ updated_at: "2026-01-02" }, {}), NO_DATES);
});

test("evidenceDates: a value that has the date shape but does not parse", () => {
  assert.deepEqual(evidenceDates({ created_at: "2026-13-45T99:99:99Z" }, {}), NO_DATES);
});

test("evidenceDates: a value that is not a string", () => {
  assert.deepEqual(evidenceDates({}, { completedAt: 5 }), NO_DATES);
});

test("evidenceDates: a memory index that is not an object", () => {
  assert.deepEqual(evidenceDates({}, { memoryIndex: "2026-03-04T00:00:00Z" }), NO_DATES);
});

test("evidenceDates: a null memory index", () => {
  assert.deepEqual(evidenceDates({}, { memoryIndex: null }), NO_DATES);
});

// ---- summaryIndex ----

test("summaryIndex: headings, bullets, quotes and links are reduced to text", () => {
  const content = "# Heading\n- first point\n> quoted [link](http://x) `code`\n\n1. numbered\n---\nfirst point\nfifth";
  assert.deepEqual(summaryIndex("T", content), {
    version: 1, title: "T", description: "Heading first point quoted link code numbered first point fifth",
    sections: ["Heading", "first point", "quoted link code", "numbered"], recallable: true, sourceKind: "organization",
  });
});

test("summaryIndex: CRLF line breaks", () => {
  assert.deepEqual(summaryIndex("T", "one\r\ntwo").sections, ["one", "two"]);
});

test("summaryIndex: an image is reduced to its alt text", () => {
  assert.equal(summaryIndex("T", "![diagram](http://x/a.png)").description, "diagram");
});

test("summaryIndex: a line made only of an emoji is kept", () => {
  assert.deepEqual(summaryIndex("T", "\u{1F600}").sections, ["\u{1F600}"]);
});

test("summaryIndex: the title is cut at 100 UTF-16 units", () => {
  assert.equal(summaryIndex("t".repeat(101), "body").title, "t".repeat(100));
});

test("summaryIndex: the description is cut at 180 and each section at 60", () => {
  const index = summaryIndex("T", "d".repeat(200));
  assert.deepEqual([index.description.length, index.sections[0].length], [180, 60]);
});

test("summaryIndex: a content without any displayable line", () => {
  assert.throws(() => summaryIndex("T", "---\n***\n  "), bad("A summary must contain a displayable conclusion or reason"));
});

test("summaryIndex: an empty content", () => {
  assert.throws(() => summaryIndex("T", ""), bad("A summary must contain a displayable conclusion or reason"));
});

// ---- verifiedCaptureVariant ----

const BODY = "Body text";
const BODY_HASH = "751f5ed0ea11344a2dc5444c7832fc8cd1d7d7eca20330ae8ee5ee7bb4afe98e";
const captureKey = (tail = `${BODY_HASH}:1:${BODY_HASH.slice(0, 16)}`) => `sess:1:${tail}`;
const capture = (overrides = {}) => ({ captureVersion: 2, part: 1, parts: 1, sessionId: "sess", turn: 1, captureKey: captureKey(), title: "Title", ...overrides });
const VERIFIED = { kind: "verified-single-part-v2", chronology: "turn-order-untrusted" };
const CURRENT = `# Title\n\n${BODY}`;
const HISTORICAL = `# Title\n\nSession: sess\nTurn: 1\n\nPart: 1/1\n\n${BODY}`;

test("verifiedCaptureVariant: a body under the current wrapper", async () => {
  assert.deepEqual(await verifiedCaptureVariant(CURRENT, capture()), VERIFIED);
});

test("verifiedCaptureVariant: a body under the historical wrapper", async () => {
  assert.deepEqual(await verifiedCaptureVariant(HISTORICAL, capture()), VERIFIED);
});

test("verifiedCaptureVariant: a body that does not match the hash", async () => {
  assert.equal(await verifiedCaptureVariant("# Title\n\nOther text", capture()), undefined);
});

test("verifiedCaptureVariant: a body without any wrapper", async () => {
  assert.equal(await verifiedCaptureVariant(BODY, capture()), undefined);
});

for (const [name, overrides] of [
  ["another capture version", { captureVersion: 1 }],
  ["a part other than 1", { part: 2 }],
  ["more than one part", { parts: 2 }],
  ["a session id that is not a string", { sessionId: 5 }],
  ["an empty session id", { sessionId: "" }],
  ["turn 0", { turn: 0 }],
  ["a turn that is not an integer", { turn: 1.5 }],
  ["a capture key that is not a string", { captureKey: 5 }],
  ["a title that is not a string", { title: 5 }],
  ["a capture key for another session", { captureKey: `other:1:${BODY_HASH}:1:${BODY_HASH.slice(0, 16)}` }],
  ["a tail that is not hash:1:hash", { captureKey: captureKey("abc") }],
  ["a short hash suffix that disagrees with the hash", { captureKey: captureKey(`${BODY_HASH}:1:${"0".repeat(16)}`) }],
]) test(`verifiedCaptureVariant: ${name}`, async () => {
  assert.equal(await verifiedCaptureVariant(CURRENT, capture(overrides)), undefined);
});

// ---- encodeRangeCursor / decodeRangeCursor ----

const ISO_CURSOR = "WyIyMDI2LTAxLTAyVDAzOjA0OjA1LjAwMFoiLCJpZC0xIl0";
const UNICODE_CURSOR = "WyLoqJjmhrYiLCJ-fn4_Pz8iXQ";

test("encodeRangeCursor: an ASCII position", () => {
  assert.equal(encodeRangeCursor(["2026-01-02T03:04:05.000Z", "id-1"]), ISO_CURSOR);
});

test("encodeRangeCursor: a position whose base64 uses the url-safe alphabet", () => {
  assert.equal(encodeRangeCursor(["記憶", "~~~???"]), UNICODE_CURSOR);
});

test("decodeRangeCursor: an ASCII token", () => {
  assert.deepEqual(decodeRangeCursor(ISO_CURSOR), ["2026-01-02T03:04:05.000Z", "id-1"]);
});

test("decodeRangeCursor: a token with url-safe characters and non-ASCII text", () => {
  assert.deepEqual(decodeRangeCursor(UNICODE_CURSOR), ["記憶", "~~~???"]);
});

test("decodeRangeCursor: parts of 128 characters", () => {
  const position = ["a".repeat(128), "b".repeat(128)];
  assert.deepEqual(decodeRangeCursor(token(position)), position);
});

for (const [name, value] of [
  ["a value that is not a string", 5],
  ["an empty string", ""],
  ["a string of 1025 characters", "A".repeat(1025)],
  ["a character outside the base64url alphabet", `${ISO_CURSOR}=`],
  ["base64 that is not valid", "A"],
  ["base64 that is not JSON", base64url("not json")],
  ["JSON that is not an array", token({ a: 1 })],
  ["an array of 3 parts", token(["a", "b", "c"])],
  ["a part that is not a string", token(["a", 1])],
  ["an empty part", token(["a", ""])],
  ["a part of 129 characters", token(["a", "b".repeat(129)])],
  ["bytes that are not UTF-8", "_w"],
]) test(`decodeRangeCursor: ${name}`, () => {
  assert.throws(() => decodeRangeCursor(value), bad("Invalid rangeCursor"));
});

// ---- capturePrefixOf ----

test("capturePrefixOf: a capture key", () => {
  assert.equal(capturePrefixOf("sess:1:abc:2:hash"), "sess:1:abc");
});

test("capturePrefixOf: a key with two segments", () => {
  assert.equal(capturePrefixOf("a:b"), "");
});

// ---- prepareRequest ----

const UNSET = { requested: undefined, days: undefined, rangeStart: undefined };

test("prepareRequest: an empty body", () => {
  assert.deepEqual(prepareRequest({}), UNSET);
});

test("prepareRequest: an unknown field", () => {
  assert.throws(() => prepareRequest({ extra: 1 }), bad("Unknown prepare field"));
});

test("prepareRequest: source ids", () => {
  assert.deepEqual(prepareRequest({ sourceIds: ["a", "b"] }), { ...UNSET, requested: ["a", "b"] });
});

test("prepareRequest: 20 source ids", () => {
  const sourceIds = Array.from({ length: 20 }, (_, index) => `id-${index}`);
  assert.deepEqual(prepareRequest({ sourceIds }).requested, sourceIds);
});

test("prepareRequest: 21 source ids", () => {
  const sourceIds = Array.from({ length: 21 }, (_, index) => `id-${index}`);
  assert.throws(() => prepareRequest({ sourceIds }), bad("Invalid array field"));
});

test("prepareRequest: an empty source id list", () => {
  assert.throws(() => prepareRequest({ sourceIds: [] }), bad("Invalid sourceIds"));
});

test("prepareRequest: duplicate source ids", () => {
  assert.throws(() => prepareRequest({ sourceIds: ["a", "a"] }), bad("Invalid sourceIds"));
});

test("prepareRequest: a source id that is not a string", () => {
  assert.throws(() => prepareRequest({ sourceIds: [1] }), bad("Invalid text field"));
});

test("prepareRequest: a source id of 65 characters", () => {
  assert.throws(() => prepareRequest({ sourceIds: ["a".repeat(65)] }), bad("Invalid text field"));
});

test("prepareRequest: days of 1 and 3650", () => {
  assert.deepEqual([prepareRequest({ days: 1 }).days, prepareRequest({ days: 3650 }).days], [1, 3650]);
});

for (const [name, days] of [["days as a string", "7"], ["days of 0", 0], ["days of 3651", 3651], ["days that is a fraction", 1.5], ["days that is NaN", Number.NaN]])
  test(`prepareRequest: ${name}`, () => {
    assert.throws(() => prepareRequest({ days }), bad("Invalid days"));
  });

test("prepareRequest: days together with source ids", () => {
  assert.throws(() => prepareRequest({ days: 7, sourceIds: ["a"] }), bad("days cannot be combined with sourceIds"));
});

test("prepareRequest: a range cursor without days", () => {
  assert.throws(() => prepareRequest({ rangeCursor: ISO_CURSOR }), bad("rangeCursor requires days"));
});

test("prepareRequest: days with a range cursor", () => {
  assert.deepEqual(prepareRequest({ days: 7, rangeCursor: ISO_CURSOR }), { requested: undefined, days: 7, rangeStart: ["2026-01-02T03:04:05.000Z", "id-1"] });
});

test("prepareRequest: days with a broken range cursor", () => {
  assert.throws(() => prepareRequest({ days: 7, rangeCursor: "!" }), bad("Invalid rangeCursor"));
});

// ---- captureGroupPrefix ----

const groupMeta = (overrides = {}) => ({ sessionId: "s", turn: 3, part: 2, parts: 3, captureKey: "s:3:abc:2:hash", ...overrides });
const UNSUPPORTED = failure(409, "Capture identity is unsupported; keep this source visible");
const DISAGREES = failure(409, "Capture identity disagrees with its session, turn or part; keep this source visible");

test("captureGroupPrefix: a consistent capture key", () => {
  assert.equal(captureGroupPrefix(groupMeta()), "s:3:abc");
});

test("captureGroupPrefix: the smallest and largest part counts", () => {
  assert.deepEqual([captureGroupPrefix(groupMeta({ parts: 2 })), captureGroupPrefix(groupMeta({ parts: 10000 }))], ["s:3:abc", "s:3:abc"]);
});

test("captureGroupPrefix: a session id of 160 characters", () => {
  const sessionId = "s".repeat(160);
  assert.equal(captureGroupPrefix(groupMeta({ sessionId, captureKey: `${sessionId}:3:abc:2:hash` })), `${sessionId}:3:abc`);
});

for (const [name, overrides] of [
  ["a missing capture key", { captureKey: undefined }],
  ["a capture key with two segments", { captureKey: "a:b" }],
  ["a prefix of 1025 characters", { captureKey: `s:3:${"x".repeat(1021)}:2:hash` }],
  ["a session id that is not a string", { sessionId: 5 }],
  ["a session id of 161 characters", { sessionId: "s".repeat(161) }],
  ["a turn that is not a safe integer", { turn: 1.5 }],
  ["a part count that is not an integer", { parts: "3" }],
  ["a single part", { parts: 1 }],
  ["10001 parts", { parts: 10001 }],
]) test(`captureGroupPrefix: ${name}`, () => {
  assert.throws(() => captureGroupPrefix(groupMeta(overrides)), UNSUPPORTED);
});

for (const [name, overrides] of [
  ["a prefix for another session", { captureKey: "t:3:abc:2:hash" }],
  ["a prefix for another turn", { captureKey: "s:4:abc:2:hash" }],
  ["a prefix without a body hash", { captureKey: "s:3::2:hash" }],
  ["a body hash that contains a colon", { captureKey: "s:3:a:b:2:hash" }],
  ["a part that disagrees with the key", { part: 1 }],
  ["a key without a trailing hash", { captureKey: "s:3:abc:2:" }],
]) test(`captureGroupPrefix: ${name}`, () => {
  assert.throws(() => captureGroupPrefix(groupMeta(overrides)), DISAGREES);
});

// ---- capturePartDisagrees ----

const partMeta = (overrides = {}) => ({ part: 2, parts: 3, ...overrides });

test("capturePartDisagrees: a matching part", () => {
  assert.equal(capturePartDisagrees(partMeta(), "s:3:abc:2:hash", 3), false);
});

test("capturePartDisagrees: the first and the last part", () => {
  assert.deepEqual([capturePartDisagrees(partMeta({ part: 1 }), "s:3:abc:1:hash", 3), capturePartDisagrees(partMeta({ part: 3 }), "s:3:abc:3:hash", 3)], [false, false]);
});

for (const [name, metadata, key] of [
  ["another part count", partMeta({ parts: 4 }), "s:3:abc:2:hash"],
  ["a part that is not an integer", partMeta({ part: 1.5 }), "s:3:abc:1.5:hash"],
  ["part 0", partMeta({ part: 0 }), "s:3:abc:0:hash"],
  ["a part past the count", partMeta({ part: 4 }), "s:3:abc:4:hash"],
  ["a key that names another part", partMeta(), "s:3:abc:3:hash"],
  ["a key without a trailing hash", partMeta(), "s:3:abc:2:"],
]) test(`capturePartDisagrees: ${name}`, () => {
  assert.equal(capturePartDisagrees(metadata, key, 3), true);
});

// ---- captureContinuation ----

const nativeMeta = (overrides = {}) => ({ sessionId: "s", turn: 3, part: 1, parts: 2, captureKey: "s:3:abc:1:hash", ...overrides });

test("captureContinuation: a multi-part native capture", () => {
  assert.deepEqual(captureContinuation(nativeMeta()), { capture: { prefix: "s:3:abc", parts: 2 }, completeCapture: false });
});

test("captureContinuation: a single-part native capture", () => {
  assert.deepEqual(captureContinuation(nativeMeta({ parts: 1 })), { completeCapture: true });
});

test("captureContinuation: metadata without a session id", () => {
  assert.deepEqual(captureContinuation(nativeMeta({ sessionId: "" })), { completeCapture: true });
});

test("captureContinuation: a consolidation checkpoint", () => {
  assert.deepEqual(captureContinuation(nativeMeta({ sm_consolidation: true })), { completeCapture: true });
});

test("captureContinuation: a multi-part capture without a capture key", () => {
  assert.deepEqual(captureContinuation(nativeMeta({ captureKey: undefined })), { completeCapture: false });
});

test("captureContinuation: a prefix of 1025 characters", () => {
  assert.deepEqual(captureContinuation(nativeMeta({ captureKey: `${"x".repeat(1025)}:1:hash` })), { completeCapture: false });
});

test("captureContinuation: a prefix of 1024 characters", () => {
  const prefix = "x".repeat(1024);
  assert.deepEqual(captureContinuation(nativeMeta({ captureKey: `${prefix}:1:hash` })), { capture: { prefix, parts: 2 }, completeCapture: false });
});

test("captureContinuation: a part count that is not an integer", () => {
  assert.deepEqual(captureContinuation(nativeMeta({ parts: 2.5 })), { completeCapture: false });
});

test("captureContinuation: 10001 parts", () => {
  assert.deepEqual(captureContinuation(nativeMeta({ parts: 10001 })), { completeCapture: false });
});

// ---- sourceDeferReason ----

const NONE = { unsafe: false, ambiguous: false, checkpointConflict: false, coarseConflict: false, verified: false, enrichmentOn: false, hasEmbedding: false, recall: "automatic" };
const EXCLUDED = { enrichmentOn: true, hasEmbedding: true, recall: "excluded" };

test("sourceDeferReason: nothing blocks the source", () => {
  assert.equal(sourceDeferReason(NONE), undefined);
});

test("sourceDeferReason: an unsafe numeric identity", () => {
  assert.equal(sourceDeferReason({ ...NONE, unsafe: true }), "Capture identity exceeds the safe numeric range");
});

test("sourceDeferReason: an ambiguous identity", () => {
  assert.equal(sourceDeferReason({ ...NONE, ambiguous: true }), "Duplicate or conflicting capture identity");
});

test("sourceDeferReason: a conflicting checkpoint", () => {
  assert.equal(sourceDeferReason({ ...NONE, checkpointConflict: true }), "Duplicate or conflicting capture identity");
});

test("sourceDeferReason: a coarse conflict without a verified variant", () => {
  assert.equal(sourceDeferReason({ ...NONE, coarseConflict: true }), "capture-hash-unverifiable");
});

test("sourceDeferReason: a coarse conflict with a verified variant", () => {
  assert.equal(sourceDeferReason({ ...NONE, coarseConflict: true, verified: true }), undefined);
});

test("sourceDeferReason: an excluded source with an embedding while enrichment is on", () => {
  assert.equal(sourceDeferReason({ ...NONE, ...EXCLUDED }), "Source embedding requires a summary excluded from enrichment");
});

test("sourceDeferReason: an excluded source while enrichment is off", () => {
  assert.equal(sourceDeferReason({ ...NONE, ...EXCLUDED, enrichmentOn: false }), undefined);
});

test("sourceDeferReason: an excluded source without an embedding", () => {
  assert.equal(sourceDeferReason({ ...NONE, ...EXCLUDED, hasEmbedding: false }), undefined);
});

test("sourceDeferReason: a recallable source with an embedding", () => {
  assert.equal(sourceDeferReason({ ...NONE, ...EXCLUDED, recall: "manual" }), undefined);
});

test("sourceDeferReason: an unsafe identity wins over every other reason", () => {
  assert.equal(sourceDeferReason({ ...NONE, ...EXCLUDED, unsafe: true, ambiguous: true, coarseConflict: true }), "Capture identity exceeds the safe numeric range");
});

test("sourceDeferReason: an ambiguous identity wins over a coarse conflict", () => {
  assert.equal(sourceDeferReason({ ...NONE, ...EXCLUDED, ambiguous: true, coarseConflict: true }), "Duplicate or conflicting capture identity");
});

test("sourceDeferReason: a coarse conflict wins over the embedding rule", () => {
  assert.equal(sourceDeferReason({ ...NONE, ...EXCLUDED, coarseConflict: true }), "capture-hash-unverifiable");
});

// ---- trimToByteBound ----

const LIMIT = 1024 * 1024;
const big = (size) => "x".repeat(size);

test("trimToByteBound: a response under the bound", () => {
  const candidates = ["a"];
  const sources = ["b"];
  trimToByteBound({ candidates, sources }, candidates, sources);
  assert.deepEqual([candidates, sources], [["a"], ["b"]]);
});

test("trimToByteBound: a response one byte under the bound", () => {
  const candidates = [big(LIMIT - 11)];
  trimToByteBound({ c: candidates }, candidates, []);
  assert.equal(candidates.length, 1);
});

test("trimToByteBound: a response exactly at the bound", () => {
  const candidates = [big(LIMIT - 10)];
  trimToByteBound({ c: candidates }, candidates, []);
  assert.equal(candidates.length, 0);
});

test("trimToByteBound: candidates are dropped from the end before sources", () => {
  const candidates = [big(1000), big(600 * 1024), big(600 * 1024)];
  const sources = ["s1", "s2"];
  trimToByteBound({ candidates, sources }, candidates, sources);
  assert.deepEqual([candidates.map(value => value.length), sources], [[1000, 600 * 1024], ["s1", "s2"]]);
});

test("trimToByteBound: sources are dropped from the end once candidates are gone", () => {
  const sources = [big(600 * 1024), big(600 * 1024), "tail"];
  trimToByteBound({ sources }, [], sources);
  assert.deepEqual(sources.map(value => value.length), [600 * 1024]);
});

test("trimToByteBound: a single source that is over the bound", () => {
  const sources = [big(LIMIT)];
  assert.throws(() => trimToByteBound({ sources }, [], sources), failure(413, "Prepared organization response exceeds its safe byte bound"));
});

// ---- summaryMatches ----

test("summaryMatches: an empty query", () => {
  assert.equal(summaryMatches("", {}, "anything"), true);
});

test("summaryMatches: a query found in the topics", () => {
  assert.equal(summaryMatches("alpha", { topics: ["Alpha", "Beta"] }, "unrelated"), true);
});

test("summaryMatches: a query found in the title", () => {
  assert.equal(summaryMatches("roadmap", { title: "Q3 Roadmap" }, "unrelated"), true);
});

test("summaryMatches: a query found in the content", () => {
  assert.equal(summaryMatches("decision", { title: "T" }, "The Decision was final"), true);
});

test("summaryMatches: a full-width query against half-width text", () => {
  assert.equal(summaryMatches("ＡＢＣ", { topics: ["abc"] }, "unrelated"), true);
});

test("summaryMatches: a query found nowhere", () => {
  assert.equal(summaryMatches("zzz", { title: "T", topics: ["a"] }, "content"), false);
});

test("summaryMatches: no topics and no match", () => {
  assert.equal(summaryMatches("zzz", {}, "content"), false);
});

test("summaryMatches: a null topics value and a content match", () => {
  assert.equal(summaryMatches("content", { topics: null }, "content"), true);
});

test("summaryMatches: a query that only matches the missing title placeholder", () => {
  assert.equal(summaryMatches("undefined", {}, "content"), false);
});

// ---- groupProgress ----

const progressBody = (overrides = {}) => ({ groupProgress: { status: "partial", memo: "m" }, summaries: [], coverage: [], ...overrides });

test("groupProgress: a partial continuation with a memo", () => {
  assert.deepEqual(groupProgress("reading", progressBody()), { status: "partial", memo: "m" });
});

test("groupProgress: a deferred continuation without a memo", () => {
  assert.deepEqual(groupProgress("reading", progressBody({ groupProgress: { status: "deferred" } })), { status: "deferred", memo: "" });
});

test("groupProgress: a partial continuation while discovering needs no memo", () => {
  assert.deepEqual(groupProgress("discovering", progressBody({ groupProgress: { status: "partial" } })), { status: "partial", memo: "" });
});

test("groupProgress: a ready group deferred by the caller", () => {
  assert.deepEqual(groupProgress("ready", progressBody({ groupProgress: { status: "deferred" } })), { status: "deferred", memo: "" });
});

test("groupProgress: a completed group", () => {
  assert.throws(() => groupProgress("active", progressBody()), bad("A completed capture group cannot accept continuation or deferred progress"));
});

test("groupProgress: a body without group progress", () => {
  assert.throws(() => groupProgress("reading", {}), bad("Expected an object"));
});

test("groupProgress: a status that is not text", () => {
  assert.throws(() => groupProgress("reading", progressBody({ groupProgress: { status: 1 } })), bad("Invalid text field"));
});

test("groupProgress: a status that is neither partial nor deferred", () => {
  assert.throws(() => groupProgress("reading", progressBody({ groupProgress: { status: "complete" } })), bad("Group continuation requires partial or deferred status"));
});

test("groupProgress: a partial status on a deferred group", () => {
  assert.throws(() => groupProgress("deferred", progressBody()), bad("A deferred capture group requires deferred status"));
});

test("groupProgress: a partial status on a ready group", () => {
  assert.throws(() => groupProgress("ready", progressBody()), bad("A ready capture group requires publication or deferred status"));
});

test("groupProgress: a memo of 4001 characters", () => {
  assert.throws(() => groupProgress("reading", progressBody({ groupProgress: { status: "partial", memo: "m".repeat(4001) } })), bad("Invalid text field"));
});

test("groupProgress: a partial reading continuation without a memo", () => {
  assert.throws(() => groupProgress("reading", progressBody({ groupProgress: { status: "partial" } })), bad("Group continuation requires a private memo"));
});

test("groupProgress: a continuation that publishes summaries", () => {
  assert.throws(() => groupProgress("reading", progressBody({ summaries: [{}] })), bad("Group continuation cannot publish summaries or coverage"));
});

test("groupProgress: a continuation that reports coverage", () => {
  assert.throws(() => groupProgress("reading", progressBody({ coverage: [{}] })), bad("Group continuation cannot publish summaries or coverage"));
});

test("groupProgress: summaries that are not an array", () => {
  assert.throws(() => groupProgress("reading", progressBody({ summaries: undefined })), bad("Invalid array field"));
});

// ---- summaryTopic ----

test("summaryTopic: a plain topic", () => {
  assert.equal(summaryTopic("billing"), "billing");
});

test("summaryTopic: full-width characters and repeated spaces", () => {
  assert.equal(summaryTopic("  ＡＢ   c  "), "AB c");
});

test("summaryTopic: a topic of 80 characters", () => {
  assert.equal(summaryTopic("t".repeat(80)), "t".repeat(80));
});

test("summaryTopic: a topic that is not a string", () => {
  assert.throws(() => summaryTopic(5), bad("Invalid text field"));
});

test("summaryTopic: a blank topic", () => {
  assert.throws(() => summaryTopic("   "), bad("Invalid text field"));
});

test("summaryTopic: a topic of 81 characters", () => {
  assert.throws(() => summaryTopic("t".repeat(81)), bad("Invalid text field"));
});

test("summaryTopic: a topic that grows past 80 characters when normalized", () => {
  assert.throws(() => summaryTopic("㍿".repeat(80)), bad("Invalid summary topic"));
});

for (const [name, character] of [["NUL", "\u0000"], ["unit separator", "\u001f"], ["DEL", "\u007f"]])
  test(`summaryTopic: a ${name} character`, () => {
    assert.throws(() => summaryTopic(`a${character}b`), bad("Invalid summary topic"));
  });

test("summaryTopic: the reserved unclassified name in any case", () => {
  assert.throws(() => summaryTopic("__Unclassified__"), bad("Invalid summary topic"));
});

// ---- readOrganizationBody ----

const post = (body) => new Request("https://example.test/organization", { method: "POST", body });
const chunked = (parts) => {
  const log = { cancelled: false, released: false };
  let index = 0;
  const reader = {
    read: async () => index < parts.length ? { done: false, value: parts[index++] } : { done: true },
    cancel: async () => { log.cancelled = true; },
    releaseLock: () => { log.released = true; },
  };
  return { request: { body: { getReader: () => reader } }, log };
};
const encode = (text) => new TextEncoder().encode(text);

test("readOrganizationBody: a JSON object", async () => {
  assert.deepEqual(await readOrganizationBody(post('{"a":"記憶"}')), { a: "記憶" });
});

test("readOrganizationBody: a body split across chunks", async () => {
  const { request, log } = chunked([encode('{"a"'), encode(":1}")]);
  assert.deepEqual([await readOrganizationBody(request), log], [{ a: 1 }, { cancelled: false, released: true }]);
});

test("readOrganizationBody: a body of exactly 128000 bytes", async () => {
  const body = await readOrganizationBody(post(`{"a":"${"x".repeat(127992)}"}`));
  assert.equal(body.a.length, 127992);
});

test("readOrganizationBody: a body of 128001 bytes", async () => {
  await assert.rejects(readOrganizationBody(post(`{"a":"${"x".repeat(127993)}"}`)), failure(413, "Organization input is too large"));
});

test("readOrganizationBody: an oversized body cancels the reader and releases the lock", async () => {
  const { request, log } = chunked([new Uint8Array(100000), new Uint8Array(28001)]);
  await assert.rejects(readOrganizationBody(request), failure(413, "Organization input is too large"));
  assert.deepEqual(log, { cancelled: true, released: true });
});

test("readOrganizationBody: a request without a body", async () => {
  await assert.rejects(readOrganizationBody(new Request("https://example.test/organization")), bad("Invalid organization JSON"));
});

test("readOrganizationBody: text that is not JSON", async () => {
  await assert.rejects(readOrganizationBody(post("not json")), bad("Invalid organization JSON"));
});

test("readOrganizationBody: JSON that is not an object", async () => {
  await assert.rejects(readOrganizationBody(post("[1]")), bad("Invalid organization JSON"));
});

test("readOrganizationBody: bytes that are not UTF-8", async () => {
  await assert.rejects(readOrganizationBody(post(new Uint8Array([0xff]))), TypeError);
});
