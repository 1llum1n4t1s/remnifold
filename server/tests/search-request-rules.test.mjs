import test, { assert } from "./support/test.mjs";
import { withConsolidationSources } from "../src/search-request-rules.ts";

const row = { id: "s1", metadata_json: "{}" };
const parsed = (result) => JSON.parse(result.metadata_json);

test("withConsolidationSources: a row without members and without a consolidation marker is returned as is", () => {
  assert.equal(withConsolidationSources(row, {}, undefined, false), row);
  assert.equal(withConsolidationSources(row, {}, undefined, true), row);
  assert.equal(withConsolidationSources(row, { sm_consolidation: true }, undefined, false), row);
});

test("withConsolidationSources: a single-container search lists the members and counts them", () => {
  const result = withConsolidationSources(row, { kept: 1 }, ["a", "b"], false);
  assert.deepEqual(parsed(result), { kept: 1, sourceMemoryIds: ["a", "b"], sourceCount: 2, sourceMemoryIdsTruncated: false });
  assert.equal(result.id, "s1");
});

test("withConsolidationSources: an all-container search lists the members, hides the count, and marks the list as cut", () => {
  const result = withConsolidationSources(row, {}, ["a"], true);
  assert.deepEqual(parsed(result), { sourceMemoryIds: ["a"], sourceMemoryIdsTruncated: true });
});

test("withConsolidationSources: an all-container search shows a marked consolidation with no members as an empty cut list", () => {
  const result = withConsolidationSources(row, { sm_consolidation: true }, undefined, true);
  assert.deepEqual(parsed(result), { sm_consolidation: true, sourceMemoryIds: [], sourceMemoryIdsTruncated: true });
});

test("withConsolidationSources: a consolidation marker that is not exactly true is ignored", () => {
  assert.equal(withConsolidationSources(row, { sm_consolidation: "true" }, undefined, true), row);
});
