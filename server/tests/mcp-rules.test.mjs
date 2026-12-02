import test, { assert } from "./support/test.mjs";
import { forgetRequest, publicToolError, readToolRequest, transportFailure, validateToolArguments } from "../src/mcp-rules.ts";

const definition = {
  inputSchema: {
    properties: {
      q: { type: "string", maxLength: 5 },
      free: { type: "string" },
      n: { type: "integer", maximum: 10 },
      mode: { type: "string", enum: ["a", "b"] },
    },
    required: ["q"],
  },
};
const MAX_BODY = 2 * 1024 * 1024;
const headers = (extra = {}) => new Headers({ "Content-Type": "application/json", Accept: "application/json, text/event-stream", ...extra });
const rejection = (status, message) => ({ code: -32600, message, status });

// ---- validateToolArguments ----

test("validateToolArguments: valid arguments", () => {
  assert.equal(validateToolArguments(definition, { q: "ab", n: 10, mode: "a" }), undefined);
});

test("validateToolArguments: a missing required argument", () => {
  assert.throws(() => validateToolArguments(definition, {}), { message: "Missing q" });
});

test("validateToolArguments: an argument the tool does not define", () => {
  assert.throws(() => validateToolArguments(definition, { q: "a", x: 1 }), { message: "Unexpected argument: x" });
});

test("validateToolArguments: an inherited property name is not an argument", () => {
  assert.throws(() => validateToolArguments(definition, { q: "a", constructor: "x" }), { message: "Unexpected argument: constructor" });
});

test("validateToolArguments: an unexpected argument is reported before a missing one", () => {
  assert.throws(() => validateToolArguments(definition, { x: 1 }), { message: "Unexpected argument: x" });
});

test("validateToolArguments: an empty string", () => {
  assert.throws(() => validateToolArguments(definition, { q: "" }), { message: "Invalid q" });
});

test("validateToolArguments: a whitespace-only string", () => {
  assert.throws(() => validateToolArguments(definition, { q: "  " }), { message: "Invalid q" });
});

test("validateToolArguments: a string at its maximum length", () => {
  assert.equal(validateToolArguments(definition, { q: "abcde" }), undefined);
});

test("validateToolArguments: a string one over its maximum length", () => {
  assert.throws(() => validateToolArguments(definition, { q: "abcdef" }), { message: "Invalid q" });
});

test("validateToolArguments: a number where a string is expected", () => {
  assert.throws(() => validateToolArguments(definition, { q: 5 }), { message: "Invalid q" });
});

test("validateToolArguments: a string without a declared maximum accepts 100 characters", () => {
  assert.equal(validateToolArguments(definition, { q: "a", free: "x".repeat(100) }), undefined);
});

test("validateToolArguments: a string without a declared maximum rejects 101 characters", () => {
  assert.throws(() => validateToolArguments(definition, { q: "a", free: "x".repeat(101) }), { message: "Invalid free" });
});

test("validateToolArguments: an integer at its minimum", () => {
  assert.equal(validateToolArguments(definition, { q: "a", n: 1 }), undefined);
});

test("validateToolArguments: an integer below its minimum", () => {
  assert.throws(() => validateToolArguments(definition, { q: "a", n: 0 }), { message: "Invalid n" });
});

test("validateToolArguments: an integer over its maximum", () => {
  assert.throws(() => validateToolArguments(definition, { q: "a", n: 11 }), { message: "Invalid n" });
});

test("validateToolArguments: a fractional number", () => {
  assert.throws(() => validateToolArguments(definition, { q: "a", n: 1.5 }), { message: "Invalid n" });
});

test("validateToolArguments: a numeric string", () => {
  assert.throws(() => validateToolArguments(definition, { q: "a", n: "3" }), { message: "Invalid n" });
});

test("validateToolArguments: a value outside the enumeration", () => {
  assert.throws(() => validateToolArguments(definition, { q: "a", mode: "c" }), { message: "Invalid mode" });
});

// ---- readToolRequest ----

test("readToolRequest: search_memory across all spaces with the default limit", () => {
  assert.deepEqual(readToolRequest("search_memory", { query: "q" }), { path: "/v4/search", method: "POST", body: { q: "q", indexOnly: true, manualContext: true, limit: 8, allContainers: true } });
});

test("readToolRequest: search_memory in one space with a limit", () => {
  assert.deepEqual(readToolRequest("search_memory", { query: "q", containerTag: "c", limit: 3 }), { path: "/v4/search", method: "POST", body: { q: "q", indexOnly: true, manualContext: true, limit: 3, containerTag: "c" } });
});

test("readToolRequest: getDocument encodes the document id", () => {
  assert.deepEqual(readToolRequest("getDocument", { documentId: "a/b" }), { path: "/v3/documents/a%2Fb" });
});

test("readToolRequest: getDocument with a source cursor", () => {
  assert.deepEqual(readToolRequest("getDocument", { documentId: "d", sourceCursor: "x&y" }), { path: "/v3/documents/d?sourceCursor=x%26y" });
});

test("readToolRequest: listSpaces", () => {
  assert.deepEqual(readToolRequest("listSpaces", {}), { path: "/v3/container-tags" });
});

test("readToolRequest: whoAmI", () => {
  assert.deepEqual(readToolRequest("whoAmI", {}), { path: "/v3/session" });
});

test("readToolRequest: listTopics with the default page", () => {
  assert.deepEqual(readToolRequest("listTopics", {}), { path: "/v4/topics?page=1&limit=50" });
});

test("readToolRequest: listTopics with a page and limit", () => {
  assert.deepEqual(readToolRequest("listTopics", { page: 3, limit: 7 }), { path: "/v4/topics?page=3&limit=7" });
});

test("readToolRequest: listMemories with the defaults", () => {
  assert.deepEqual(readToolRequest("listMemories", {}), { path: "/v3/documents/list", method: "POST", body: { page: 1, limit: 10, projection: "index" } });
});

test("readToolRequest: listDocuments with a space, topic, page and limit", () => {
  assert.deepEqual(readToolRequest("listDocuments", { page: 2, limit: 5, containerTag: "c", topic: "t" }), { path: "/v3/documents/list", method: "POST", body: { page: 2, limit: 5, projection: "index", containerTag: "c", topic: "t" } });
});

test("readToolRequest: consolidate_memory forces the run", () => {
  assert.deepEqual(readToolRequest("consolidate_memory", { projectId: "p" }), { path: "/v4/consolidate", method: "POST", body: { projectId: "p", force: true } });
});

test("readToolRequest: add_memory is not a read tool", () => {
  assert.equal(readToolRequest("add_memory", { content: "c" }), null);
});

test("readToolRequest: an unknown tool", () => {
  assert.equal(readToolRequest("nope", {}), null);
});

// ---- forgetRequest ----

test("forgetRequest: by document id in the default space", () => {
  assert.deepEqual(forgetRequest({ documentId: "d" }), { path: "/v4/memories", method: "DELETE", body: { containerTag: "memories", documentId: "d" } });
});

test("forgetRequest: by exact content in a given space", () => {
  assert.deepEqual(forgetRequest({ content: "c", containerTag: "legacy" }), { path: "/v4/memories", method: "DELETE", body: { containerTag: "legacy", content: "c" } });
});

test("forgetRequest: by document id and content together", () => {
  assert.deepEqual(forgetRequest({ documentId: "d", content: "c" }), { path: "/v4/memories", method: "DELETE", body: { containerTag: "memories", documentId: "d", content: "c" } });
});

test("forgetRequest: neither content nor document id", () => {
  assert.throws(() => forgetRequest({}), { message: "Forget requires content or documentId and does not accept projectId or idempotencyKey" });
});

test("forgetRequest: a project id", () => {
  assert.throws(() => forgetRequest({ documentId: "d", projectId: "p" }), { message: "Forget requires content or documentId and does not accept projectId or idempotencyKey" });
});

test("forgetRequest: an idempotency key", () => {
  assert.throws(() => forgetRequest({ documentId: "d", idempotencyKey: "k" }), { message: "Forget requires content or documentId and does not accept projectId or idempotencyKey" });
});

// ---- transportFailure ----

test("transportFailure: acceptable headers", () => {
  assert.equal(transportFailure(headers()), null);
});

test("transportFailure: no content type", () => {
  const request = new Headers({ Accept: "application/json, text/event-stream" });
  assert.deepEqual(transportFailure(request), rejection(415, "Content-Type must be application/json"));
});

test("transportFailure: a plain-text content type", () => {
  assert.deepEqual(transportFailure(headers({ "Content-Type": "text/plain" })), rejection(415, "Content-Type must be application/json"));
});

test("transportFailure: a content type that only starts with application/json", () => {
  assert.deepEqual(transportFailure(headers({ "Content-Type": "application/jsonx" })), rejection(415, "Content-Type must be application/json"));
});

test("transportFailure: a JSON content type with a charset", () => {
  assert.equal(transportFailure(headers({ "Content-Type": "APPLICATION/JSON; charset=utf-8" })), null);
});

test("transportFailure: no accept header", () => {
  const request = new Headers({ "Content-Type": "application/json" });
  assert.deepEqual(transportFailure(request), rejection(406, "Accept must include application/json and text/event-stream"));
});

test("transportFailure: accepting only JSON", () => {
  assert.deepEqual(transportFailure(headers({ Accept: "application/json" })), rejection(406, "Accept must include application/json and text/event-stream"));
});

test("transportFailure: accepting only an event stream", () => {
  assert.deepEqual(transportFailure(headers({ Accept: "text/event-stream" })), rejection(406, "Accept must include application/json and text/event-stream"));
});

test("transportFailure: an unsupported protocol version", () => {
  assert.deepEqual(transportFailure(headers({ "MCP-Protocol-Version": "bad" })), rejection(400, "Unsupported protocol version"));
});

test("transportFailure: the oldest supported protocol version", () => {
  assert.equal(transportFailure(headers({ "MCP-Protocol-Version": "2025-03-26" })), null);
});

test("transportFailure: a body of exactly the size limit", () => {
  assert.equal(transportFailure(headers({ "Content-Length": String(MAX_BODY) })), null);
});

test("transportFailure: a body one byte over the size limit", () => {
  assert.deepEqual(transportFailure(headers({ "Content-Length": String(MAX_BODY + 1) })), rejection(413, "Request too large"));
});

test("transportFailure: a content length that is not a number", () => {
  assert.equal(transportFailure(headers({ "Content-Length": "abc" })), null);
});

// ---- publicToolError ----

test("publicToolError: an unexpected-argument message is shown", () => {
  assert.equal(publicToolError(new Error("Unexpected argument: x")), "Unexpected argument: x");
});

test("publicToolError: an invalid-argument message is shown", () => {
  assert.equal(publicToolError(new Error("Invalid q")), "Invalid q");
});

test("publicToolError: a missing-argument message is shown", () => {
  assert.equal(publicToolError(new Error("Missing q")), "Missing q");
});

test("publicToolError: an unknown-tool message is shown", () => {
  assert.equal(publicToolError(new Error("Unknown tool")), "Unknown tool");
});

test("publicToolError: a forget message is shown", () => {
  assert.equal(publicToolError(new Error("Forget requires content")), "Forget requires content");
});

test("publicToolError: a save message is shown", () => {
  assert.equal(publicToolError(new Error("Save requires content")), "Save requires content");
});

test("publicToolError: a redaction message is shown", () => {
  assert.equal(publicToolError(new Error("No content remains after redaction")), "No content remains after redaction");
});

test("publicToolError: a Memory API failure is shown", () => {
  assert.equal(publicToolError(new Error("Memory API request failed (500)")), "Memory API request failed (500)");
});

test("publicToolError: an internal message is hidden", () => {
  assert.equal(publicToolError(new Error("private error details")), "Memory operation failed");
});

test("publicToolError: an allowed phrase that is not at the start is hidden", () => {
  assert.equal(publicToolError(new Error("x Invalid y")), "Memory operation failed");
});

test("publicToolError: Invalid without its trailing space is hidden", () => {
  assert.equal(publicToolError(new Error("Invalidated")), "Memory operation failed");
});

test("publicToolError: a thrown string is hidden", () => {
  assert.equal(publicToolError("Invalid q"), "Memory operation failed");
});
