import test, { assert } from "./support/test.mjs";
import { HttpError } from "../src/http-rules.ts";
import { documentListFilters, parseListDocumentsRequest } from "../src/document-rules.ts";

const httpError = (status, message) => (error) => error instanceof HttpError && error.status === status && error.message === message;
const parse = (body = {}) => parseListDocumentsRequest(body);
const filters = (overrides = {}) => documentListFilters({
  containerTag: undefined, requestedTopic: undefined, projection: "full", enrichmentEligible: false,
  recentTasks: false, excludeSessionId: undefined, page: 1, limit: 10, offset: 0, ...overrides,
});
const TOPIC_EXISTS = "mt.topic_key = ?";
const RECALLABLE = "json_extract(m.metadata_json, '$.memoryIndex.recallable') IS NOT 0";

test("parseListDocumentsRequest: an empty body lists the first page of full documents", () => {
  assert.deepEqual(parse(), {
    containerTag: undefined, requestedTopic: undefined, projection: "full", enrichmentEligible: false,
    recentTasks: false, excludeSessionId: undefined, page: 1, limit: 10, offset: 0,
  });
});

test("parseListDocumentsRequest: every field filled in", () => {
  assert.deepEqual(
    parse({
      containerTag: "memories", topic: "Plans", projection: "index", enrichmentEligible: true, page: 3, limit: 20,
    }),
    {
      containerTag: "memories", requestedTopic: "Plans", projection: "index", enrichmentEligible: true,
      recentTasks: false, excludeSessionId: undefined, page: 3, limit: 20, offset: 40,
    },
  );
});

test("parseListDocumentsRequest: a page limit above the maximum is capped at fifty", () => {
  assert.equal(parse({ limit: 51 }).limit, 50);
});

test("parseListDocumentsRequest: a zero page is rejected", () => {
  assert.throws(() => parse({ page: 0 }), httpError(400, "limit and page must be positive integers"));
});

test("parseListDocumentsRequest: an unknown projection is rejected", () => {
  assert.throws(() => parse({ projection: "everything" }), httpError(400, "projection must be full, index, ids, or capture"));
  assert.throws(() => parse({ projection: 1 }), httpError(400, "projection must be full, index, ids, or capture"));
});

for (const projection of ["full", "index", "ids", "capture"]) {
  test(`parseListDocumentsRequest: the ${projection} projection is accepted`, () => {
    assert.equal(parse({ projection }).projection, projection);
  });
}

test("parseListDocumentsRequest: a non-boolean enrichmentEligible is rejected", () => {
  assert.throws(() => parse({ enrichmentEligible: "yes" }), httpError(400, "enrichmentEligible must be a boolean"));
});

test("parseListDocumentsRequest: recent tasks need the index projection", () => {
  const message = "recentTasks requires index projection without containerTag or topic";
  assert.equal(parse({ recentTasks: true, projection: "index" }).recentTasks, true);
  assert.throws(() => parse({ recentTasks: true }), httpError(400, message));
  assert.throws(() => parse({ recentTasks: true, projection: "ids" }), httpError(400, message));
});

test("parseListDocumentsRequest: recent tasks cannot be narrowed by container or topic", () => {
  const message = "recentTasks requires index projection without containerTag or topic";
  assert.throws(() => parse({ recentTasks: true, projection: "index", containerTag: "memories" }), httpError(400, message));
  assert.throws(() => parse({ recentTasks: true, projection: "index", topic: "Plans" }), httpError(400, message));
});

test("parseListDocumentsRequest: an excluded session is kept for recent tasks", () => {
  assert.equal(parse({ recentTasks: true, projection: "index", excludeSessionId: "session-1" }).excludeSessionId, "session-1");
});

for (const [name, excludeSessionId] of [["a blank string", "  "], ["a number", 7], ["a string over 160 characters", "s".repeat(161)]]) {
  test(`parseListDocumentsRequest: ${name} is not a valid excluded session`, () => {
    assert.throws(
      () => parse({ recentTasks: true, projection: "index", excludeSessionId }),
      httpError(400, "excludeSessionId requires recentTasks and a nonempty string of at most 160 characters"),
    );
  });
}

test("parseListDocumentsRequest: a 160 character excluded session is the longest allowed", () => {
  assert.equal(parse({ recentTasks: true, projection: "index", excludeSessionId: "s".repeat(160) }).excludeSessionId?.length, 160);
});

test("parseListDocumentsRequest: an excluded session without recent tasks is rejected", () => {
  assert.throws(
    () => parse({ excludeSessionId: "session-1" }),
    httpError(400, "excludeSessionId requires recentTasks and a nonempty string of at most 160 characters"),
  );
});

test("documentListFilters: no narrowing keeps only live documents", () => {
  assert.deepEqual(filters(), { conditions: ["m.is_forgotten = 0"], parameters: [], recentConditions: ["p.recent_eligible = 1"] });
});

test("documentListFilters: enrichmentEligible adds the recallable condition", () => {
  assert.deepEqual(filters({ enrichmentEligible: true }).conditions, ["m.is_forgotten = 0", RECALLABLE]);
});

test("documentListFilters: recent tasks leave the recallable condition to the projection", () => {
  const result = filters({ enrichmentEligible: true, recentTasks: true });
  assert.deepEqual(result.conditions, ["m.is_forgotten = 0"]);
});

test("documentListFilters: a container narrows by tag", () => {
  const result = filters({ containerTag: "memories" });
  assert.deepEqual(result.conditions, ["m.is_forgotten = 0", "m.container_tag = ?"]);
  assert.deepEqual(result.parameters, ["memories"]);
});

test("documentListFilters: a topic narrows by its normalized key", () => {
  const result = filters({ requestedTopic: "  Ｐlans  " });
  assert.equal(result.conditions.length, 2);
  assert.match(result.conditions[1], /^EXISTS/u);
  assert.match(result.conditions[1], new RegExp(TOPIC_EXISTS, "u"));
  assert.deepEqual(result.parameters, ["plans"]);
});

test("documentListFilters: the unclassified topic selects documents with no topics and binds nothing", () => {
  const result = filters({ requestedTopic: "__UNCLASSIFIED__" });
  assert.match(result.conditions[1], /^NOT EXISTS/u);
  assert.deepEqual(result.parameters, []);
});

test("documentListFilters: a topic that is not a content topic is rejected", () => {
  assert.throws(() => filters({ requestedTopic: "session-0123456789abcdef" }), httpError(400, "topic must be a valid content topic"));
});

test("documentListFilters: recent tasks exclude a session before any other parameter", () => {
  const result = filters({ recentTasks: true, excludeSessionId: "session-1" });
  assert.deepEqual(result.recentConditions, ["p.recent_eligible = 1", "p.task_session <> ?"]);
  assert.deepEqual(result.parameters, ["session-1"]);
});

test("documentListFilters: an excluded session is ignored when recent tasks are off", () => {
  const result = filters({ excludeSessionId: "session-1" });
  assert.deepEqual(result.recentConditions, ["p.recent_eligible = 1"]);
  assert.deepEqual(result.parameters, []);
});

test("documentListFilters: container then topic parameters follow the excluded session", () => {
  const result = filters({ containerTag: "memories", requestedTopic: "Plans", recentTasks: true, excludeSessionId: "session-1" });
  assert.deepEqual(result.parameters, ["session-1", "memories", "plans"]);
});
