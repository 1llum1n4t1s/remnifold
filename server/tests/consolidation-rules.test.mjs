import test, { assert } from "./support/test.mjs";
import {
  MAX_STORED_CONSOLIDATION_SOURCE_CONTAINERS, MAX_STORED_CONSOLIDATION_SOURCE_IDS, consolidationRecord,
} from "../src/consolidation-rules.ts";

const NOW = "2026-03-01T00:00:00.000Z";
const payload = (overrides = {}) => ({
  title: "Checkpoint", overview: "Overview", verified: [], unverified: [], unresolved: [], nextActions: [], ...overrides,
});
const source = (id, overrides = {}) => ({ id, containerTag: "memories", scope: undefined, ...overrides });
const record = (overrides = {}) => consolidationRecord({
  payload: payload(), previousMetadata: {}, priorSourceIds: [], sources: [source("a")], projectId: null, revision: 1, now: NOW,
  ...overrides,
});

test("consolidationRecord: a first checkpoint from one source", () => {
  assert.deepEqual(record(), {
    metadata: {
      title: "Checkpoint",
      sm_consolidation: true,
      sourceMemoryIds: ["a"],
      sourceCount: 1,
      sourceMemoryIdsTruncated: false,
      consolidationNewSourceMemoryIds: ["a"],
      consolidationCreatedAt: NOW,
      consolidationRevision: 1,
      sourceContainerTags: ["memories"],
      sourceContainerTagsTruncated: false,
      memoryIndex: { version: 1, title: "Checkpoint", description: "Overview", sections: [], recallable: true },
    },
    sourceMemoryIds: ["a"],
    storedSourceMemoryIds: ["a"],
  });
});

test("consolidationRecord: a project id is recorded only when there is one", () => {
  assert.equal(record({ projectId: "project-1" }).metadata.sm_project_id, "project-1");
  assert.equal("sm_project_id" in record({ projectId: null }).metadata, false);
});

test("consolidationRecord: earlier source ids come first and repeats are dropped", () => {
  const result = record({ priorSourceIds: ["a", "b"], sources: [source("b"), source("c")] });
  assert.deepEqual(result.sourceMemoryIds, ["a", "b", "c"]);
  assert.equal(result.metadata.sourceCount, 3);
  assert.deepEqual(result.metadata.consolidationNewSourceMemoryIds, ["b", "c"]);
});

test("consolidationRecord: exactly the stored limit of source ids is not truncated", () => {
  const prior = Array.from({ length: MAX_STORED_CONSOLIDATION_SOURCE_IDS - 1 }, (_, index) => `p${index}`);
  const result = record({ priorSourceIds: prior });
  assert.equal(result.storedSourceMemoryIds.length, MAX_STORED_CONSOLIDATION_SOURCE_IDS);
  assert.equal(result.metadata.sourceMemoryIdsTruncated, false);
});

test("consolidationRecord: one source id past the limit keeps the newest and marks the list truncated", () => {
  const prior = Array.from({ length: MAX_STORED_CONSOLIDATION_SOURCE_IDS }, (_, index) => `p${index}`);
  const result = record({ priorSourceIds: prior });
  assert.equal(result.sourceMemoryIds.length, MAX_STORED_CONSOLIDATION_SOURCE_IDS + 1);
  assert.deepEqual(result.storedSourceMemoryIds, [...prior.slice(1), "a"]);
  assert.equal(result.metadata.sourceCount, MAX_STORED_CONSOLIDATION_SOURCE_IDS + 1);
  assert.equal(result.metadata.sourceMemoryIdsTruncated, true);
});

test("consolidationRecord: sections are labelled in order and cut to four", () => {
  const result = record({ payload: payload({ verified: ["v1", "v2"], unverified: ["u1"], unresolved: ["r1"], nextActions: ["n1"] }) });
  assert.deepEqual(result.metadata.memoryIndex.sections, ["検証済み: v1", "検証済み: v2", "未検証: u1", "未解決: r1"]);
});

test("consolidationRecord: a long section is cut to sixty characters and the overview to one thousand", () => {
  const result = record({ payload: payload({ verified: ["x".repeat(100)], overview: "o".repeat(1_001) }) });
  assert.equal(result.metadata.memoryIndex.sections[0], `検証済み: ${"x".repeat(54)}`);
  assert.equal(result.metadata.memoryIndex.description, "o".repeat(1_000));
});

test("consolidationRecord: containers from the last checkpoint and the new sources are listed once, ignoring junk", () => {
  const result = record({
    previousMetadata: { sourceContainerTags: ["old", "", 7, "shared"] },
    sources: [source("a", { containerTag: "shared" }), source("b", { containerTag: "new" })],
  });
  assert.deepEqual(result.metadata.sourceContainerTags, ["old", "shared", "new"]);
  assert.equal(result.metadata.sourceContainerTagsTruncated, false);
});

test("consolidationRecord: more containers than the limit keep the newest and mark the list truncated", () => {
  const previous = Array.from({ length: MAX_STORED_CONSOLIDATION_SOURCE_CONTAINERS }, (_, index) => `c${index}`);
  const result = record({ previousMetadata: { sourceContainerTags: previous } });
  assert.deepEqual(result.metadata.sourceContainerTags, [...previous.slice(1), "memories"]);
  assert.equal(result.metadata.sourceContainerTagsTruncated, true);
});

test("consolidationRecord: an earlier truncation flag is kept even when the list now fits", () => {
  assert.equal(record({ previousMetadata: { sourceContainerTagsTruncated: true } }).metadata.sourceContainerTagsTruncated, true);
  assert.equal(record({ previousMetadata: { sourceContainerTagsTruncated: "yes" } }).metadata.sourceContainerTagsTruncated, false);
});

test("consolidationRecord: one shared scope is recorded", () => {
  const result = record({ sources: [source("a", { scope: "work" }), source("b", { scope: "work" })] });
  assert.equal(result.metadata.sm_scope, "work");
});

test("consolidationRecord: sources with different scopes record none", () => {
  const result = record({ sources: [source("a", { scope: "work" }), source("b", { scope: "home" })] });
  assert.equal("sm_scope" in result.metadata, false);
});

test("consolidationRecord: empty and non-string source scopes are ignored", () => {
  const result = record({ sources: [source("a", { scope: "" }), source("b", { scope: 3 }), source("c", { scope: "work" })] });
  assert.equal(result.metadata.sm_scope, "work");
});

test("consolidationRecord: the last checkpoint's scope joins the new sources' scopes", () => {
  assert.equal(record({ previousMetadata: { sm_scope: "work" }, sources: [source("a", { scope: "work" })] }).metadata.sm_scope, "work");
  assert.equal("sm_scope" in record({ previousMetadata: { sm_scope: "home" }, sources: [source("a", { scope: "work" })] }).metadata, false);
  assert.equal(record({ previousMetadata: { sm_scope: "home" } }).metadata.sm_scope, "home");
});

test("consolidationRecord: the revision and creation time are recorded", () => {
  const result = record({ revision: 7, now: "2026-04-05T06:07:08.000Z" });
  assert.equal(result.metadata.consolidationRevision, 7);
  assert.equal(result.metadata.consolidationCreatedAt, "2026-04-05T06:07:08.000Z");
});
