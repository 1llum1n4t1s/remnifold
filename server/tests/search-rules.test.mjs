import test, { assert } from "./support/test.mjs";
import { HttpError } from "../src/http-rules.ts";
import { organizationVisible } from "../src/organization.ts";
import { excerpt, indexQueryPatterns, memoryResult, querySearchExcerpt } from "../src/index.ts";
import {
  buildFtsQuery, mergeSemanticMatches, parseSessionFilter, projectionSearchConditions, scopeFilter, searchConditions, searchQueryTerms,
} from "../src/search-rules.ts";

const httpError = (status, message) => (error) => error instanceof HttpError && error.status === status && error.message === message;
const row = (overrides = {}) => ({
  id: "abcdefgh-1234", container_tag: "tag", content: "body", metadata_json: "{}",
  created_at: "2026-01-01T00:00:00.000Z", updated_at: "2026-01-02T00:00:00.000Z", ...overrides,
});

// ---- scopeFilter ----

const scope = (value, extra = {}) => ({ key: "sm_scope", filterType: "metadata", value, ...extra });

test("scopeFilter: a body without filters", () => {
  assert.equal(scopeFilter({}), undefined);
});

test("scopeFilter: AND that is not a list", () => {
  assert.equal(scopeFilter({ filters: { AND: scope("x") } }), undefined);
});

test("scopeFilter: the scope entry", () => {
  assert.equal(scopeFilter({ filters: { AND: [scope("private")] } }), "private");
});

test("scopeFilter: the first matching entry wins", () => {
  assert.equal(scopeFilter({ filters: { AND: [scope("one"), scope("two")] } }), "one");
});

for (const [name, entry] of [
  ["another key", scope("x", { key: "other" })], ["another filter type", scope("x", { filterType: "numeric" })],
  ["a value that is not a string", scope(1)], ["a non-object entry", "sm_scope"],
]) {
  test(`scopeFilter: ${name} is skipped`, () => {
    assert.equal(scopeFilter({ filters: { AND: [entry, scope("kept")] } }), "kept");
  });
}

// ---- buildFtsQuery ----

test("buildFtsQuery: an empty string", () => {
  assert.equal(buildFtsQuery(""), null);
});

test("buildFtsQuery: only words shorter than three characters", () => {
  assert.equal(buildFtsQuery("ab は ?!"), null);
});

test("buildFtsQuery: words are lowered and joined with OR", () => {
  assert.equal(buildFtsQuery("Hello WORLD"), '"hello" OR "world"');
});

test("buildFtsQuery: a three-character word", () => {
  assert.equal(buildFtsQuery("abc"), '"abc"');
});

test("buildFtsQuery: hyphens and underscores stay inside a word", () => {
  assert.equal(buildFtsQuery("foo-bar_baz qux"), '"foo-bar_baz" OR "qux"');
});

test("buildFtsQuery: width is folded", () => {
  assert.equal(buildFtsQuery("ＡＢＣ"), '"abc"');
});

test("buildFtsQuery: repeated words appear once", () => {
  assert.equal(buildFtsQuery("same Same SAME"), '"same"');
});

test("buildFtsQuery: a Latin word longer than twenty-four characters is kept whole", () => {
  const word = "a".repeat(30);
  assert.equal(buildFtsQuery(word), `"${word}"`);
});

const kana = (length) => Array.from({ length }, (_, index) => String.fromCodePoint(0x3042 + index)).join("");

test("buildFtsQuery: a non-Latin sequence of twenty-four characters is kept whole", () => {
  const word = kana(24);
  assert.equal(buildFtsQuery(word), `"${word}"`);
});

test("buildFtsQuery: a longer non-Latin sequence is sampled as trigrams", () => {
  const word = kana(30);
  const starts = Array.from({ length: 14 }, (_, index) => index * 2);
  const expected = starts.map((start) => `"${[...word].slice(start, start + 3).join("")}"`).join(" OR ");
  assert.equal(buildFtsQuery(word), expected);
});

test("buildFtsQuery: at most twenty-four terms", () => {
  const words = Array.from({ length: 30 }, (_, index) => `word${String(index).padStart(2, "0")}`);
  const expected = words.slice(0, 24).map((word) => `"${word}"`).join(" OR ");
  assert.equal(buildFtsQuery(words.join(" ")), expected);
});

// ---- searchQueryTerms ----

test("searchQueryTerms: an empty query", () => {
  assert.deepEqual(searchQueryTerms(""), []);
});

test("searchQueryTerms: a lowered word", () => {
  assert.deepEqual(searchQueryTerms("TypeScript"), ["typescript"]);
});

test("searchQueryTerms: stop words and one-character words are dropped", () => {
  assert.deepEqual(searchQueryTerms("memory this a x 作業 cloudflare"), ["cloudflare"]);
});

test("searchQueryTerms: repeated words appear once", () => {
  assert.deepEqual(searchQueryTerms("d1 D1 d1"), ["d1"]);
});

test("searchQueryTerms: at most thirty terms", () => {
  const words = Array.from({ length: 35 }, (_, index) => `word${String(index).padStart(2, "0")}`);
  assert.deepEqual(searchQueryTerms(words.join(" ")), words.slice(0, 30));
});

test("searchQueryTerms: adjacent Japanese words also yield their compound", () => {
  const terms = searchQueryTerms("検索結果");
  assert.equal(terms.includes("検索結果"), true);
});

test("searchQueryTerms: Japanese words separated by a space are not compounded", () => {
  assert.deepEqual(searchQueryTerms("検索 結果"), ["検索", "結果"]);
});

test("searchQueryTerms: a Japanese word next to a Latin word is not compounded", () => {
  assert.deepEqual(searchQueryTerms("検索D1"), ["検索", "d1"]);
});

// ---- excerpt ----

test("excerpt: content within the limit is returned as is", () => {
  assert.equal(excerpt("short text", "short", 10), "short text");
});

test("excerpt: a long content with no usable query term starts at the beginning", () => {
  assert.equal(excerpt("0123456789abcdefghij", "ab", 10), "0123456789…");
});

test("excerpt: a match near the start needs no leading ellipsis", () => {
  assert.equal(excerpt("0123needle6789abcdefghij", "needle", 30 - 10), "0123needle6789abcdef…");
});

test("excerpt: a match deep inside begins a third of the limit before it", () => {
  const content = `${"x".repeat(30)}needle${"y".repeat(30)}`;
  assert.equal(excerpt(content, "needle", 21), `…${"x".repeat(7)}needle${"y".repeat(8)}…`);
});

test("excerpt: a match that ends at the end of the content has no trailing ellipsis", () => {
  const content = `${"x".repeat(30)}needle`;
  assert.equal(excerpt(content, "needle", 21), `…${"x".repeat(7)}needle`);
});

test("excerpt: the query term is matched case-insensitively", () => {
  const content = `${"x".repeat(30)}NEEDLE${"y".repeat(30)}`;
  assert.equal(excerpt(content, "needle", 21), `…${"x".repeat(7)}NEEDLE${"y".repeat(8)}…`);
});

test("excerpt: a query term absent from the content starts at the beginning", () => {
  assert.equal(excerpt("0123456789abcdefghij", "zzz", 10), "0123456789…");
});

test("excerpt: a start inside a surrogate pair moves past it", () => {
  const content = `😀${"b".repeat(9)}needle${"y".repeat(30)}`;
  assert.equal(excerpt(content, "needle", 30), `…${"b".repeat(9)}needle${"y".repeat(15)}…`);
});

test("excerpt: a lowercase form that changes the length still finds the original position", () => {
  const content = `${"İ".repeat(10)}${"x".repeat(5)}needle${"y".repeat(50)}`;
  assert.equal(excerpt(content, "needle", 30), `…${"İ".repeat(5)}${"x".repeat(5)}needle${"y".repeat(14)}…`);
});

// ---- memoryResult ----

const basicResult = (overrides = {}) => ({
  id: "abcdefgh-1234", memory: "body", content: "body", similarity: 0, score: 0, lexicalSimilarity: null,
  semanticSimilarity: null, metadata: {}, topics: [],
  provenance: { containerTag: "tag", projectId: undefined, filepath: undefined },
  title: undefined, filepath: undefined, containerTag: "tag",
  createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-02T00:00:00.000Z", ...overrides,
});

test("memoryResult: a row with no scores", () => {
  assert.deepEqual(memoryResult(row(), "body"), basicResult());
});

test("memoryResult: a lexical rank of zero maps to one half", () => {
  assert.deepEqual(memoryResult(row({ rank: 0 }), "body"), basicResult({ similarity: 0.5, score: 0.5, lexicalSimilarity: 0.5 }));
});

test("memoryResult: a strong negative rank approaches the cap", () => {
  const result = memoryResult(row({ rank: -1e9 }), "body");
  assert.equal(result.similarity, 0.99);
});

test("memoryResult: a lexical match without a rank scores zero", () => {
  assert.deepEqual(memoryResult(row({ lexicalMatch: true }), "body"), basicResult({ lexicalSimilarity: 0 }));
});

test("memoryResult: a semantic score above one is clamped, then capped", () => {
  assert.deepEqual(memoryResult(row({ semanticScore: 1.5 }), "body"), basicResult({ similarity: 0.99, score: 0.99, semanticSimilarity: 1 }));
});

test("memoryResult: a negative semantic score is clamped and gives zero similarity", () => {
  assert.deepEqual(memoryResult(row({ semanticScore: -3 }), "body"), basicResult({ semanticSimilarity: -1 }));
});

test("memoryResult: the larger of the two scores wins", () => {
  assert.equal(memoryResult(row({ rank: 0, semanticScore: 0.8 }), "body").similarity, 0.8);
});

test("memoryResult: an empty query gives zero similarity", () => {
  assert.deepEqual(memoryResult(row({ rank: 0 }), ""), basicResult({ lexicalSimilarity: 0.5 }));
});

test("memoryResult: topics, the stored title, filepath and project are carried over", () => {
  const metadata = { title: "Stored", filepath: "a/b.md", sm_project_id: "p1", extra: 1 };
  const result = memoryResult(row({ metadata_json: JSON.stringify(metadata) }), "body", ["t1"]);
  assert.deepEqual(result, basicResult({
    metadata, topics: ["t1"], provenance: { containerTag: "tag", projectId: "p1", filepath: "a/b.md" }, title: "Stored", filepath: "a/b.md",
  }));
});

test("memoryResult: a search excerpt is passed through", () => {
  assert.equal(memoryResult(row({ searchExcerpt: "…hit…" }), "body").searchExcerpt, "…hit…");
});

test("memoryResult: a long content is excerpted around the query", () => {
  const content = `${"x".repeat(5000)}needle${"y".repeat(5000)}`;
  const result = memoryResult(row({ content }), "needle");
  assert.equal(result.content, excerpt(content, "needle", 4000));
});

test("memoryResult: index-only without an index gives a summary and a fallback title", () => {
  assert.deepEqual(memoryResult(row(), "body", [], true), {
    id: "abcdefgh-1234", summary: "body", similarity: 0, score: 0, lexicalSimilarity: null, semanticSimilarity: null, metadata: {},
    topics: [], provenance: { containerTag: "tag", projectId: undefined, filepath: undefined }, title: "Memory abcdefgh", filepath: null,
    containerTag: "tag", createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-02T00:00:00.000Z",
  });
});

test("memoryResult: index-only with an index takes the title from it and has no summary", () => {
  const metadata = { memoryIndex: { version: 1, title: "Indexed" } };
  const result = memoryResult(row({ metadata_json: JSON.stringify(metadata) }), "body", [], true);
  assert.deepEqual([result.title, result.summary, result.memory, result.content], ["Indexed", undefined, undefined, undefined]);
});

test("memoryResult: index-only prefers the stored title over the index title", () => {
  const metadata = { title: "Stored", memoryIndex: { version: 1, title: "Indexed" } };
  assert.equal(memoryResult(row({ metadata_json: JSON.stringify(metadata) }), "body", [], true).title, "Stored");
});

test("memoryResult: compact index-only metadata keeps only the listed keys", () => {
  const metadata = { title: "T", sessionId: "s1", turn: 2, secret: "x", sm_consolidation: true };
  const result = memoryResult(row({ metadata_json: JSON.stringify(metadata) }), "body", [], true, true);
  assert.deepEqual(result.metadata, { title: "T", sessionId: "s1", turn: 2, sm_consolidation: true });
});

test("memoryResult: compact metadata is ignored when not index-only", () => {
  const metadata = { secret: "x" };
  assert.deepEqual(memoryResult(row({ metadata_json: JSON.stringify(metadata) }), "body", [], false, true).metadata, metadata);
});

// ---- searchConditions ----

const visible = (alias, enabled = true) => organizationVisible(alias, enabled);

test("searchConditions: no filters", () => {
  assert.deepEqual(searchConditions(undefined, undefined, false), { clause: `is_forgotten = 0 AND ${visible("memories")}`, parameters: [] });
});

test("searchConditions: container and scope bind in that order", () => {
  assert.deepEqual(searchConditions("tag", "scope", false), {
    clause: `is_forgotten = 0 AND ${visible("memories")} AND container_tag = ? AND json_extract(metadata_json, '$.sm_scope') = ?`,
    parameters: ["tag", "scope"],
  });
});

test("searchConditions: an alias prefixes every column", () => {
  assert.deepEqual(searchConditions("tag", undefined, false, "m", false, false), {
    clause: `m.is_forgotten = 0 AND ${visible("m", false)} AND m.container_tag = ?`,
    parameters: ["tag"],
  });
});

test("searchConditions: a session filter looks the ids up in the projection", () => {
  assert.deepEqual(searchConditions(undefined, undefined, false, "", false, true, { ids: ["s1", "s2"] }), {
    clause: `is_forgotten = 0 AND ${visible("memories")} AND id IN (SELECT memory_id FROM memory_search_projection WHERE (task_session IN (?, ?)))`,
    parameters: ["s1", "s2"],
  });
});

test("searchConditions: a session source adds an exact client match", () => {
  const result = searchConditions(undefined, undefined, false, "", false, true, { ids: ["s1"], source: "codex" });
  assert.deepEqual(result.parameters, ["s1", "codex"]);
});

test("searchConditions: index-only hides unrecallable and manual-only rows", () => {
  assert.deepEqual(searchConditions(undefined, undefined, true), {
    clause: `is_forgotten = 0 AND ${visible("memories")} AND json_extract(metadata_json, '$.memoryIndex.recallable') IS NOT 0 AND NOT (json_extract(metadata_json, '$.sm_organization_manual_only') IS 1 AND EXISTS(SELECT 1 FROM memory_organization_versions WHERE memory_id=id))`,
    parameters: [],
  });
});

test("searchConditions: index-only in a manual context keeps manual-only rows", () => {
  assert.deepEqual(searchConditions(undefined, undefined, true, "", true), {
    clause: `is_forgotten = 0 AND ${visible("memories")} AND json_extract(metadata_json, '$.memoryIndex.recallable') IS NOT 0`,
    parameters: [],
  });
});

// ---- projectionSearchConditions ----

test("projectionSearchConditions: no filters", () => {
  assert.deepEqual(projectionSearchConditions(undefined, undefined, false), { clause: "1 = 1", parameters: [] });
});

test("projectionSearchConditions: container and scope", () => {
  assert.deepEqual(projectionSearchConditions("tag", "scope", false), { clause: "p.container_tag = ? AND p.sm_scope = ?", parameters: ["tag", "scope"] });
});

test("projectionSearchConditions: a custom container column", () => {
  assert.deepEqual(projectionSearchConditions("tag", undefined, false, false, "m.container_tag"), { clause: "m.container_tag = ?", parameters: ["tag"] });
});

test("projectionSearchConditions: a session filter disables the container index on the projection column", () => {
  assert.deepEqual(projectionSearchConditions("tag", undefined, false, false, "p.container_tag", { ids: ["s1"] }), {
    clause: "+p.container_tag = ? AND (p.task_session IN (?))",
    parameters: ["tag", "s1"],
  });
});

test("projectionSearchConditions: a session filter keeps a custom container column unchanged", () => {
  const result = projectionSearchConditions("tag", undefined, false, false, "m.container_tag", { ids: ["s1"] });
  assert.equal(result.clause, "m.container_tag = ? AND (p.task_session IN (?))");
});

test("projectionSearchConditions: a session source checks the memory metadata by rowid", () => {
  assert.deepEqual(projectionSearchConditions(undefined, undefined, false, false, "p.container_tag", { ids: ["s1"], source: "codex" }), {
    clause: "(p.task_session IN (?)) AND EXISTS (SELECT 1 FROM memories AS session_source WHERE session_source.rowid = p.memory_rowid AND json_extract(session_source.metadata_json, '$.sm_source') = ?)",
    parameters: ["s1", "codex"],
  });
});

test("projectionSearchConditions: a per-id time limit binds the id then the limit", () => {
  assert.deepEqual(projectionSearchConditions(undefined, undefined, false, false, "p.container_tag", { ids: ["s1", "s2"], until: { s2: "2026-01-01" } }), {
    clause: "(p.task_session IN (?) OR (p.task_session = ? AND p.source_date <= julianday(?)))",
    parameters: ["s1", "s2", "2026-01-01"],
  });
});

test("projectionSearchConditions: index-only hides unrecallable and manual-only rows", () => {
  assert.deepEqual(projectionSearchConditions(undefined, undefined, true), {
    clause: "p.recallable = 1 AND NOT (p.manual_only_marker = 1 AND EXISTS(SELECT 1 FROM memory_organization_versions WHERE memory_id=p.memory_id))",
    parameters: [],
  });
});

test("projectionSearchConditions: index-only in a manual context keeps manual-only rows", () => {
  assert.deepEqual(projectionSearchConditions(undefined, undefined, true, true), { clause: "p.recallable = 1", parameters: [] });
});

// ---- indexQueryPatterns ----

const patterns = (terms) => JSON.parse(indexQueryPatterns(terms));

test("indexQueryPatterns: no terms", () => {
  assert.deepEqual(patterns([]), []);
});

test("indexQueryPatterns: an ASCII term weighs its length", () => {
  assert.deepEqual(patterns(["abc"]), [{ weight: 3, pattern: "*abc*" }]);
});

test("indexQueryPatterns: the weight is capped at twelve", () => {
  assert.equal(patterns(["a".repeat(20)])[0].weight, 12);
});

test("indexQueryPatterns: glob metacharacters become character classes", () => {
  assert.deepEqual(patterns(["a*?["]), [{ weight: 4, pattern: "*a[*][?][[]*" }]);
});

test("indexQueryPatterns: a non-ASCII letter with a case partner offers both cases", () => {
  assert.deepEqual(patterns(["é"]), [{ weight: 1, pattern: "*[éÉ]*" }]);
});

test("indexQueryPatterns: a non-ASCII letter without a case partner stays plain", () => {
  assert.deepEqual(patterns(["あ"]), [{ weight: 1, pattern: "*あ*" }]);
});

test("indexQueryPatterns: a letter whose uppercase is two characters uses only its table variant", () => {
  assert.deepEqual(patterns(["ß"]), [{ weight: 1, pattern: "*[ßẞ]*" }]);
});

test("indexQueryPatterns: a letter with a special lowercase mapping offers the table variant", () => {
  assert.deepEqual(patterns(["ω"]), [{ weight: 1, pattern: "*[ωΩΩ]*" }]);
});

test("indexQueryPatterns: an ASCII letter without a table variant is never expanded", () => {
  assert.deepEqual(patterns(["a"]), [{ weight: 1, pattern: "*a*" }]);
});

test("indexQueryPatterns: the ASCII letter k also offers the Kelvin sign", () => {
  assert.deepEqual(patterns(["k"]), [{ weight: 1, pattern: "*[kK]*" }]);
});

test("indexQueryPatterns: a long ASCII term is cut to fit the 50-byte pattern limit", () => {
  assert.equal(patterns(["a".repeat(60)])[0].pattern, `*${"a".repeat(48)}*`);
});

test("indexQueryPatterns: a long multibyte term is cut on a character boundary", () => {
  const pattern = patterns(["あ".repeat(20)])[0].pattern;
  assert.deepEqual([pattern, new TextEncoder().encode(pattern).length], [`*${"あ".repeat(16)}*`, 50]);
});

test("indexQueryPatterns: several terms keep their order", () => {
  assert.deepEqual(patterns(["ab", "cd"]).map((entry) => entry.pattern), ["*ab*", "*cd*"]);
});

// ---- querySearchExcerpt ----

test("querySearchExcerpt: no terms", () => {
  assert.equal(querySearchExcerpt("some content", []), "");
});

test("querySearchExcerpt: no term occurs in the content", () => {
  assert.equal(querySearchExcerpt("some content", ["zzz"]), "");
});

test("querySearchExcerpt: a match near the start has no leading ellipsis", () => {
  assert.equal(querySearchExcerpt("an alpha here", ["alpha"]), "an alpha here");
});

test("querySearchExcerpt: a match deep inside starts sixty characters before it, with ellipses", () => {
  const content = `${"a".repeat(100)}alpha${"b".repeat(200)}`;
  assert.equal(querySearchExcerpt(content, ["alpha"]), `…${content.slice(40, 276)}…`);
});

test("querySearchExcerpt: the window that covers the heavier terms wins", () => {
  const content = `zz${"-".repeat(400)}longerterm${"-".repeat(100)}`;
  assert.equal(querySearchExcerpt(content, ["zz", "longerterm"]), `…${content.slice(342)}`);
});

test("querySearchExcerpt: the match is case-insensitive", () => {
  assert.equal(querySearchExcerpt("an ALPHA here", ["alpha"]), "an ALPHA here");
});

test("querySearchExcerpt: a lowercase form that changes the length maps back to the original position", () => {
  const content = `${"İ".repeat(40)}${"x".repeat(30)}needle${"z".repeat(10)}`;
  assert.equal(querySearchExcerpt(content, ["needle"]), `…${content.slice(10)}`);
});

test("querySearchExcerpt: a start inside a surrogate pair moves past it", () => {
  const content = `😀${"b".repeat(59)}needle`;
  assert.equal(querySearchExcerpt(content, ["needle"]), `…${content.slice(2)}`);
});

// ---- parseSessionFilter ----

test("parseSessionFilter: no session arguments", () => {
  assert.equal(parseSessionFilter({ q: "x" }), undefined);
});

test("parseSessionFilter: one session id", () => {
  assert.deepEqual(parseSessionFilter({ sessionId: "s1" }), { ids: ["s1"] });
});

test("parseSessionFilter: an id of exactly the longest length", () => {
  assert.deepEqual(parseSessionFilter({ sessionId: "s".repeat(160) }), { ids: ["s".repeat(160)] });
});

for (const [name, value] of [["blank", "  "], ["empty", ""], ["too long", "s".repeat(161)], ["a number", 7], ["null", null]]) {
  test(`parseSessionFilter: a sessionId that is ${name}`, () => {
    assert.throws(() => parseSessionFilter({ sessionId: value }), httpError(400, "sessionId must be a nonempty string of at most 160 characters"));
  });
}

test("parseSessionFilter: several ids lose duplicates", () => {
  assert.deepEqual(parseSessionFilter({ sessionIds: ["a", "b", "a"] }), { ids: ["a", "b"] });
});

test("parseSessionFilter: sessionIds combined with sessionId", () => {
  assert.throws(() => parseSessionFilter({ sessionId: "a", sessionIds: ["b"] }), httpError(400, "sessionIds cannot be combined with sessionId"));
});

test("parseSessionFilter: eight ids", () => {
  const ids = Array.from({ length: 8 }, (_, index) => `s${index}`);
  assert.deepEqual(parseSessionFilter({ sessionIds: ids }), { ids });
});

for (const [name, value] of [
  ["empty", []], ["nine ids", Array.from({ length: 9 }, (_, index) => `s${index}`)], ["not a list", "a"], ["holding a blank id", ["a", " "]], ["holding a number", ["a", 1]],
]) {
  test(`parseSessionFilter: sessionIds that are ${name}`, () => {
    assert.throws(() => parseSessionFilter({ sessionIds: value }), httpError(400, "sessionIds must be an array of 1 to 8 nonempty strings of at most 160 characters"));
  });
}

test("parseSessionFilter: a source with one id", () => {
  assert.deepEqual(parseSessionFilter({ sessionId: "s1", sessionSource: "codex" }), { ids: ["s1"], source: "codex" });
});

test("parseSessionFilter: a source of exactly the longest length", () => {
  assert.deepEqual(parseSessionFilter({ sessionIds: ["s1"], sessionSource: "c".repeat(64) }), { ids: ["s1"], source: "c".repeat(64) });
});

for (const [name, body] of [
  ["without an id", { sessionSource: "codex" }], ["blank", { sessionId: "s1", sessionSource: " " }],
  ["too long", { sessionId: "s1", sessionSource: "c".repeat(65) }], ["a number", { sessionId: "s1", sessionSource: 1 }],
]) {
  test(`parseSessionFilter: a source ${name}`, () => {
    assert.throws(() => parseSessionFilter(body), httpError(400, "sessionSource requires sessionId or sessionIds and a nonempty string of at most 64 characters"));
  });
}

test("parseSessionFilter: a time limit for one of the ids", () => {
  assert.deepEqual(parseSessionFilter({ sessionIds: ["a", "b"], sessionUntil: { b: "2026-01-01T00:00:00Z" } }), { ids: ["a", "b"], until: { b: "2026-01-01T00:00:00Z" } });
});

test("parseSessionFilter: a time limit string of exactly the longest length", () => {
  assert.deepEqual(parseSessionFilter({ sessionIds: ["a"], sessionUntil: { a: "t".repeat(64) } }), { ids: ["a"], until: { a: "t".repeat(64) } });
});

test("parseSessionFilter: an empty time limit object is kept as an empty limit", () => {
  assert.deepEqual(parseSessionFilter({ sessionIds: ["a"], sessionUntil: {} }), { ids: ["a"], until: {} });
});

for (const [name, body] of [
  ["without sessionIds", { sessionId: "a", sessionUntil: { a: "t" } }], ["not an object", { sessionIds: ["a"], sessionUntil: "t" }],
  ["a list", { sessionIds: ["a"], sessionUntil: ["t"] }], ["for an unknown id", { sessionIds: ["a"], sessionUntil: { z: "t" } }],
  ["with a blank time", { sessionIds: ["a"], sessionUntil: { a: " " } }], ["with a long time", { sessionIds: ["a"], sessionUntil: { a: "t".repeat(65) } }],
  ["with a numeric time", { sessionIds: ["a"], sessionUntil: { a: 1 } }],
]) {
  test(`parseSessionFilter: a time limit ${name}`, () => {
    assert.throws(() => parseSessionFilter(body), httpError(400, "sessionUntil requires sessionIds and an object of ID keys from it with nonempty time strings of at most 64 characters"));
  });
}

const unit = (x, y) => [x, y, ...Array(1_022).fill(0)];
const embedded = (x, y) => JSON.stringify(unit(x, y));
const semanticRow = (id, overrides = {}) => row({ id, topic_revision: "r1", embedding_json: null, ...overrides });
const match = (id, score, metadata = { topic_revision: "r1" }) => ({ id, score, metadata });
const ids = (rows) => rows.map((candidate) => candidate.id);
const scored = (...rows) => new Map(rows.map((candidate) => [candidate.id, candidate]));

test("mergeSemanticMatches: a current match that beats the stored similarity raises the score", () => {
  const merged = mergeSemanticMatches(unit(1, 0), scored(semanticRow("a", { semanticScore: 0.3 })), [match("a", 0.8)], new Map(), 5);
  assert.equal(merged[0].semanticScore, 0.8);
});

test("mergeSemanticMatches: a current match below the stored similarity keeps the stored score", () => {
  const merged = mergeSemanticMatches(unit(1, 0), scored(semanticRow("a", { semanticScore: 0.9 })), [match("a", 0.4)], new Map(), 5);
  assert.equal(merged[0].semanticScore, 0.9);
});

test("mergeSemanticMatches: a match for a row read only after the search joins the result", () => {
  const merged = mergeSemanticMatches(unit(1, 0), new Map(), [match("h", 0.7)], scored(semanticRow("h")), 5);
  assert.deepEqual(merged.map((candidate) => [candidate.id, candidate.semanticScore]), [["h", 0.7]]);
});

test("mergeSemanticMatches: a match for a row nobody read is ignored", () => {
  assert.deepEqual(mergeSemanticMatches(unit(1, 0), new Map(), [match("ghost", 0.9)], new Map(), 5), []);
});

test("mergeSemanticMatches: a stale topic revision is rescored from the row's current embedding", () => {
  const stale = semanticRow("h", { embedding_json: embedded(1, 0), topic_revision: "r2" });
  const merged = mergeSemanticMatches(unit(1, 0), new Map(), [match("h", 0.2)], scored(stale), 5);
  assert.equal(merged[0].semanticScore, 1);
});

test("mergeSemanticMatches: a stale topic revision with no usable embedding is dropped", () => {
  const stale = semanticRow("h", { embedding_json: null, topic_revision: "r2" });
  assert.deepEqual(mergeSemanticMatches(unit(1, 0), new Map(), [match("h", 0.9)], scored(stale), 5), []);
});

test("mergeSemanticMatches: a different organization attempt makes the match stale", () => {
  const stale = semanticRow("h", { embedding_json: embedded(0, 1), organization_attempt: "t2" });
  const merged = mergeSemanticMatches(unit(1, 0), new Map(), [match("h", 0.9, { topic_revision: "r1", organization_attempt: "t1" })], scored(stale), 5);
  assert.equal(merged[0].semanticScore, 0);
});

test("mergeSemanticMatches: the same organization attempt keeps the match score", () => {
  const current = semanticRow("h", { organization_attempt: "t1" });
  const merged = mergeSemanticMatches(unit(1, 0), new Map(), [match("h", 0.9, { topic_revision: "r1", organization_attempt: "t1" })], scored(current), 5);
  assert.equal(merged[0].semanticScore, 0.9);
});

test("mergeSemanticMatches: rows come back by falling similarity and are cut to the limit", () => {
  const rows = scored(semanticRow("low", { semanticScore: 0.1 }), semanticRow("high", { semanticScore: 0.9 }), semanticRow("mid", { semanticScore: 0.5 }));
  assert.deepEqual(ids(mergeSemanticMatches(unit(1, 0), rows, [], new Map(), 2)), ["high", "mid"]);
});

test("mergeSemanticMatches: a row with no score sorts below a scored row", () => {
  const rows = scored(semanticRow("none"), semanticRow("some", { semanticScore: 0.05 }));
  assert.deepEqual(ids(mergeSemanticMatches(unit(1, 0), rows, [], new Map(), 5)), ["some", "none"]);
});

test("mergeSemanticMatches: the scored map handed in is left without the hydrated rows", () => {
  const rows = scored(semanticRow("a", { semanticScore: 0.3 }));
  mergeSemanticMatches(unit(1, 0), rows, [match("h", 0.7)], scored(semanticRow("h")), 5);
  assert.deepEqual([...rows.keys()], ["a"]);
});
