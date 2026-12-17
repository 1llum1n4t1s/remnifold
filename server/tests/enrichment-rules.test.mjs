import test, { assert } from "./support/test.mjs";
import {
  HttpError,
} from "../src/http-rules.ts";
import {
  cleanConsolidationText, cleanFactPart, normalizeTopic, normalizedFactPart, parseEnrichmentPayload, validatedTopics,
} from "../src/enrichment-rules.ts";

const httpError = (status, message) => (error) => error instanceof HttpError && error.status === status && error.message === message;
const payload = (facts, topics = ["Cloudflare D1"]) => JSON.stringify({ facts, topics });
const fact = (overrides = {}) => ({ subject: "Remnifold", predicate: "uses", object: "D1", confidence: 0.9, exclusive: false, ...overrides });

// ---- normalizedFactPart ----

test("normalizedFactPart: width, case and whitespace are folded", () => {
  assert.equal(normalizedFactPart("  Ｃloud \n FLARE\t d "), "cloud flare d");
});

// ---- cleanFactPart ----

test("cleanFactPart: a string with inner and outer whitespace", () => {
  assert.equal(cleanFactPart("  Ｃloud \n  flare ", 100), "Cloud flare");
});

test("cleanFactPart: a value that is not a string", () => {
  assert.equal(cleanFactPart(12, 100), null);
});

test("cleanFactPart: a whitespace-only string", () => {
  assert.equal(cleanFactPart(" \n\t", 100), null);
});

test("cleanFactPart: a string longer than the maximum", () => {
  assert.equal(cleanFactPart("abcdef", 3), "abc");
});

test("cleanFactPart: a cut that would split a surrogate pair", () => {
  assert.equal(cleanFactPart("a😀b", 2), "a");
});

// ---- normalizeTopic ----

test("normalizeTopic: a plain content topic", () => {
  assert.equal(normalizeTopic("Cloudflare D1"), "Cloudflare D1");
});

test("normalizeTopic: width and inner whitespace are folded", () => {
  assert.equal(normalizeTopic("  Ｔｙｐｅ \n Script "), "Type Script");
});

test("normalizeTopic: a Japanese topic", () => {
  assert.equal(normalizeTopic("検索の設計"), "検索の設計");
});

test("normalizeTopic: a value that is not a string", () => {
  assert.equal(normalizeTopic(5), null);
});

test("normalizeTopic: an empty string", () => {
  assert.equal(normalizeTopic("   "), null);
});

test("normalizeTopic: exactly the longest allowed topic", () => {
  assert.equal(normalizeTopic("t".repeat(80)), "t".repeat(80));
});

test("normalizeTopic: one character over the longest allowed topic", () => {
  assert.equal(normalizeTopic("t".repeat(81)), null);
});

test("normalizeTopic: the unclassified marker in any case", () => {
  assert.equal(normalizeTopic("__UnClassified__"), null);
});

test("normalizeTopic: a control character", () => {
  assert.equal(normalizeTopic("bad\u0007topic"), null);
});

test("normalizeTopic: a long hexadecimal identifier", () => {
  assert.equal(normalizeTopic("0123456789ab"), null);
});

test("normalizeTopic: a hexadecimal word shorter than an identifier", () => {
  assert.equal(normalizeTopic("0123456789a"), "0123456789a");
});

test("normalizeTopic: a UUID", () => {
  assert.equal(normalizeTopic("123e4567-e89b-12d3-a456-426614174000"), null);
});

test("normalizeTopic: a name ending in a double underscore and a hash", () => {
  assert.equal(normalizeTopic("repo__0123abcd"), null);
});

test("normalizeTopic: a session label with an identifier", () => {
  assert.equal(normalizeTopic("Session: 0123abcd-ef"), null);
});

test("normalizeTopic: a project label with a long slug", () => {
  assert.equal(normalizeTopic("project_my-long-project-name"), null);
});

test("normalizeTopic: a project label with a short word", () => {
  assert.equal(normalizeTopic("project plan"), "project plan");
});

// ---- validatedTopics ----

test("validatedTopics: labels are normalized in order", () => {
  assert.deepEqual(validatedTopics([" Cloudflare ", "ＴypeScript"]), ["Cloudflare", "TypeScript"]);
});

test("validatedTopics: labels equal after folding keep the first spelling", () => {
  assert.deepEqual(validatedTopics(["Cloudflare", "ＣLOUDFLARE", "cloudflare"]), ["Cloudflare"]);
});

test("validatedTopics: five labels", () => {
  assert.deepEqual(validatedTopics(["a1", "b2", "c3", "d4", "e5"]), ["a1", "b2", "c3", "d4", "e5"]);
});

test("validatedTopics: six labels", () => {
  assert.throws(() => validatedTopics(["a1", "b2", "c3", "d4", "e5", "f6"]), httpError(400, "metadata.topics must contain 1 to 5 topic labels"));
});

test("validatedTopics: an empty list", () => {
  assert.throws(() => validatedTopics([]), httpError(400, "metadata.topics must contain 1 to 5 topic labels"));
});

test("validatedTopics: a value that is not a list names the given field", () => {
  assert.throws(() => validatedTopics("topic", "topics"), httpError(400, "topics must contain 1 to 5 topic labels"));
});

test("validatedTopics: a label that is not a content topic", () => {
  assert.throws(() => validatedTopics(["Cloudflare", "__unclassified__"]), httpError(400, "metadata.topics labels must be content topics up to 80 characters"));
});

// ---- parseEnrichmentPayload ----

test("parseEnrichmentPayload: a fact with every field", () => {
  assert.deepEqual(parseEnrichmentPayload(payload([fact({ exclusive: true })])), {
    facts: [{ subject: "Remnifold", predicate: "uses", object: "D1", confidence: 0.9, exclusive: true }],
    topics: ["Cloudflare D1"],
  });
});

test("parseEnrichmentPayload: empty facts and topics", () => {
  assert.deepEqual(parseEnrichmentPayload(payload([], [])), { facts: [], topics: [] });
});

test("parseEnrichmentPayload: facts may be omitted", () => {
  assert.deepEqual(parseEnrichmentPayload('{"topics":["Cloudflare D1"]}'), { facts: [], topics: ["Cloudflare D1"] });
});

for (const [name, text] of [["not JSON", "{"], ["an array", "[]"], ["facts that are not a list", '{"facts":{},"topics":[]}'], ["topics that are not a list", '{"facts":[],"topics":"x"}']]) {
  test(`parseEnrichmentPayload: ${name}`, () => {
    assert.throws(() => parseEnrichmentPayload(text), (error) => error instanceof Error);
  });
}

test("parseEnrichmentPayload: a payload that is not an object names the failure", () => {
  assert.throws(() => parseEnrichmentPayload("[]"), { message: "Workers AI returned an invalid enrichment payload" });
});

test("parseEnrichmentPayload: facts that are not objects are skipped", () => {
  assert.deepEqual(parseEnrichmentPayload(payload([null, "x", 3, fact()])).facts, [
    { subject: "Remnifold", predicate: "uses", object: "D1", confidence: 0.9, exclusive: false },
  ]);
});

for (const missing of ["subject", "predicate", "object"]) {
  test(`parseEnrichmentPayload: a fact without ${missing} is skipped`, () => {
    assert.deepEqual(parseEnrichmentPayload(payload([fact({ [missing]: "  " })])).facts, []);
  });
}

test("parseEnrichmentPayload: a confidence above one is capped", () => {
  assert.equal(parseEnrichmentPayload(payload([fact({ confidence: 7 })])).facts[0].confidence, 1);
});

test("parseEnrichmentPayload: a negative confidence is raised to zero", () => {
  assert.equal(parseEnrichmentPayload(payload([fact({ confidence: -2 })])).facts[0].confidence, 0);
});

test("parseEnrichmentPayload: a missing confidence defaults to one half", () => {
  assert.equal(parseEnrichmentPayload(payload([fact({ confidence: "high" })])).facts[0].confidence, 0.5);
});

test("parseEnrichmentPayload: exclusive is true only for the boolean true", () => {
  assert.equal(parseEnrichmentPayload(payload([fact({ exclusive: "true" })])).facts[0].exclusive, false);
});

test("parseEnrichmentPayload: facts equal after folding keep the first position and the last values", () => {
  const result = parseEnrichmentPayload(payload([
    fact({ subject: "A", confidence: 0.1 }), fact({ subject: "B" }), fact({ subject: " ａ ", confidence: 0.8 }),
  ]));
  assert.deepEqual(result.facts, [
    { subject: "a", predicate: "uses", object: "D1", confidence: 0.8, exclusive: false },
    { subject: "B", predicate: "uses", object: "D1", confidence: 0.9, exclusive: false },
  ]);
});

test("parseEnrichmentPayload: only the first twelve facts are read", () => {
  const facts = Array.from({ length: 14 }, (_, index) => fact({ object: `o${index}` }));
  assert.deepEqual(parseEnrichmentPayload(payload(facts)).facts.map((value) => value.object), Array.from({ length: 12 }, (_, index) => `o${index}`));
});

test("parseEnrichmentPayload: only the first five topics are read", () => {
  const topics = ["t1", "t2", "t3", "__unclassified__", "t5", "t6"];
  assert.deepEqual(parseEnrichmentPayload(payload([], topics)).topics, ["t1", "t2", "t3", "t5"]);
});

test("parseEnrichmentPayload: invalid and repeated topics are dropped", () => {
  assert.deepEqual(parseEnrichmentPayload(payload([], ["Cloudflare", 4, "cloudflare", "0123456789abcdef"])).topics, ["Cloudflare"]);
});

test("parseEnrichmentPayload: fact parts are cut at their limits", () => {
  const long = parseEnrichmentPayload(payload([fact({ subject: "s".repeat(300), predicate: "p".repeat(300), object: "o".repeat(1500) })])).facts[0];
  assert.deepEqual([long.subject.length, long.predicate.length, long.object.length], [200, 160, 1000]);
});

// ---- cleanConsolidationText ----

test("cleanConsolidationText: control characters are removed but line breaks and tabs stay", () => {
  assert.equal(cleanConsolidationText("a\u0000b\nc\td\u007f\u000b", 100), "ab\nc\td");
});

test("cleanConsolidationText: a value that is not a string", () => {
  assert.equal(cleanConsolidationText(null, 100), null);
});

test("cleanConsolidationText: only control characters", () => {
  assert.equal(cleanConsolidationText("\u0000\u0001", 100), null);
});

test("cleanConsolidationText: a string longer than the maximum", () => {
  assert.equal(cleanConsolidationText("abcdef", 4), "abcd");
});

test("cleanConsolidationText: width is folded", () => {
  assert.equal(cleanConsolidationText("　ＡＢ　", 100), "AB");
});
