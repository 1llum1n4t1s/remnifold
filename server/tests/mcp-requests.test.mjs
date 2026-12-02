import test, { assert } from "./support/test.mjs";
import { handleMcpRequest } from "../src/mcp.ts";

const API_KEY = "k-secret-value";
const INSTRUCTIONS_LABEL = "<instructions>";

// 内部 API の fake。受け取った要求を記録し、決めた応答を返す。
function setup({ apiKey = API_KEY, reply = () => Response.json({ ok: true }) } = {}) {
  const calls = [];
  const api = async (request) => {
    calls.push({ method: request.method, path: new URL(request.url).pathname + new URL(request.url).search, authorization: request.headers.get("authorization"), contentType: request.headers.get("content-type"), body: request.method === "GET" ? null : await request.json() });
    return reply();
  };
  const options = { api, version: "test-1", ...(apiKey ? { apiKey } : {}) };
  return { calls, options };
}
const post = (body, headers = {}) => new Request("https://example.test/mcp", {
  method: "POST",
  headers: { "Content-Type": "application/json", Accept: "application/json, text/event-stream", ...headers },
  body: typeof body === "string" || body instanceof Uint8Array ? body : JSON.stringify(body),
});
const send = async (body, headers, config) => {
  const fixture = setup(config);
  const response = await handleMcpRequest(post(body, headers), fixture.options);
  return { ...fixture, response, json: response.status === 202 || response.status === 405 ? null : await response.json() };
};
const call = (name, args) => ({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name, arguments: args } });
const toolText = (json) => json.result.content[0].text;

test("POST /mcp 405: a GET request", async () => {
  const response = await handleMcpRequest(new Request("https://example.test/mcp"), setup().options);
  assert.equal(response.status, 405);
  assert.equal(response.headers.get("allow"), "POST");
});

test("POST /mcp 415: a content type that is not JSON", async () => {
  const { response, json } = await send("{}", { "Content-Type": "text/plain" });
  assert.equal(response.status, 415);
  assert.deepEqual(json, { jsonrpc: "2.0", id: null, error: { code: -32600, message: "Content-Type must be application/json" } });
});

test("POST /mcp 406: an Accept header without the event stream", async () => {
  const { response, json } = await send("{}", { Accept: "application/json" });
  assert.equal(response.status, 406);
  assert.deepEqual(json, { jsonrpc: "2.0", id: null, error: { code: -32600, message: "Accept must include application/json and text/event-stream" } });
});

test("POST /mcp 400: an unsupported protocol version", async () => {
  const { response, json } = await send({ jsonrpc: "2.0", id: 1, method: "ping" }, { "MCP-Protocol-Version": "bad" });
  assert.equal(response.status, 400);
  assert.deepEqual(json, { jsonrpc: "2.0", id: null, error: { code: -32600, message: "Unsupported protocol version" } });
});

test("POST /mcp 413: a body over the size limit", async () => {
  const { response, json } = await send(new Uint8Array(2 * 1024 * 1024 + 1).fill(32));
  assert.equal(response.status, 413);
  assert.deepEqual(json, { jsonrpc: "2.0", id: null, error: { code: -32600, message: "Request too large" } });
});

test("POST /mcp 400: a body that is not UTF-8", async () => {
  const { response, json } = await send(new Uint8Array([0xff, 0xfe]));
  assert.equal(response.status, 400);
  assert.deepEqual(json, { jsonrpc: "2.0", id: null, error: { code: -32700, message: "Invalid request body" } });
});

test("POST /mcp 400: a body that is not JSON", async () => {
  const { response, json } = await send("{");
  assert.equal(response.status, 400);
  assert.deepEqual(json, { jsonrpc: "2.0", id: null, error: { code: -32700, message: "Parse error" } });
});

test("POST /mcp 400: a message that is not JSON-RPC 2.0", async () => {
  const { response, json } = await send({ jsonrpc: "1.0", id: 1, method: "ping" });
  assert.equal(response.status, 400);
  assert.deepEqual(json, { jsonrpc: "2.0", id: null, error: { code: -32600, message: "Invalid Request" } });
});

test("POST /mcp 400: a fractional request id", async () => {
  const { response, json } = await send({ jsonrpc: "2.0", id: 1.5, method: "ping" });
  assert.equal(response.status, 400);
  assert.deepEqual(json, { jsonrpc: "2.0", id: null, error: { code: -32600, message: "Invalid Request" } });
});

test("POST /mcp 400: params that are not an object", async () => {
  const { response, json } = await send({ jsonrpc: "2.0", id: 7, method: "ping", params: [] });
  assert.equal(response.status, 400);
  assert.deepEqual(json, { jsonrpc: "2.0", id: 7, error: { code: -32602, message: "Invalid params" } });
});

test("POST /mcp 202: a notification gets no body", async () => {
  const { response } = await send({ jsonrpc: "2.0", method: "notifications/initialized" });
  assert.equal(response.status, 202);
  assert.equal(await response.text(), "");
});

test("POST /mcp 200: initialize negotiates a supported version", async () => {
  const { json } = await send({ jsonrpc: "2.0", id: 1, method: "initialize", params: { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "c", version: "1" } } });
  assert.deepEqual({ ...json, result: { ...json.result, instructions: INSTRUCTIONS_LABEL } }, {
    jsonrpc: "2.0", id: 1,
    result: { protocolVersion: "2025-06-18", capabilities: { tools: {} }, serverInfo: { name: "remnifold", version: "test-1" }, instructions: INSTRUCTIONS_LABEL },
  });
});

test("POST /mcp 200: initialize explains that secrets are never saved", async () => {
  const { json } = await send({ jsonrpc: "2.0", id: 1, method: "initialize", params: { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "c", version: "1" } } });
  assert.match(json.result.instructions, /Never save secrets or credentials/);
});

test("POST /mcp 200: initialize answers an unknown version with the newest one", async () => {
  const { json } = await send({ jsonrpc: "2.0", id: 1, method: "initialize", params: { protocolVersion: "1999-01-01", capabilities: {}, clientInfo: { name: "c", version: "1" } } });
  assert.equal(json.result.protocolVersion, "2025-11-25");
});

test("POST /mcp 200: initialize without client info is rejected inside the result envelope", async () => {
  const { response, json } = await send({ jsonrpc: "2.0", id: 4, method: "initialize", params: { protocolVersion: "2025-06-18", capabilities: {} } });
  assert.equal(response.status, 200);
  assert.deepEqual(json, { jsonrpc: "2.0", id: 4, error: { code: -32602, message: "Invalid initialize params" } });
});

test("POST /mcp 200: ping", async () => {
  const { json } = await send({ jsonrpc: "2.0", id: "p", method: "ping" });
  assert.deepEqual(json, { jsonrpc: "2.0", id: "p", result: {} });
});

test("POST /mcp 200: an unknown method", async () => {
  const { json } = await send({ jsonrpc: "2.0", id: 1, method: "resources/list" });
  assert.deepEqual(json, { jsonrpc: "2.0", id: 1, error: { code: -32601, message: "Method not found" } });
});

test("POST /mcp 200: tools/list names every tool", async () => {
  const { response, json } = await send({ jsonrpc: "2.0", id: 1, method: "tools/list" });
  assert.equal(response.status, 200);
  assert.deepEqual(json.result.tools.map((tool) => tool.name), ["search_memory", "add_memory", "consolidate_memory", "listMemories", "listDocuments", "getDocument", "listTopics", "listSpaces", "whoAmI"]);
});

test("POST /mcp 200: tools/list marks add_memory as a writing tool", async () => {
  const { json } = await send({ jsonrpc: "2.0", id: 1, method: "tools/list" });
  assert.deepEqual(json.result.tools.find((tool) => tool.name === "add_memory").annotations, { readOnlyHint: false, destructiveHint: true, idempotentHint: false, openWorldHint: false });
});

test("POST /mcp 200: tools/list marks search_memory as read-only", async () => {
  const { json } = await send({ jsonrpc: "2.0", id: 1, method: "tools/list" });
  assert.deepEqual(json.result.tools.find((tool) => tool.name === "search_memory").annotations, { readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false });
});

test("POST /mcp 200: tools/call without a tool name", async () => {
  const { json } = await send({ jsonrpc: "2.0", id: 2, method: "tools/call", params: {} });
  assert.deepEqual(json, { jsonrpc: "2.0", id: 2, error: { code: -32602, message: "Invalid tool call params" } });
});

test("POST /mcp 200: tools/call with arguments that are not an object", async () => {
  const { json } = await send({ jsonrpc: "2.0", id: 2, method: "tools/call", params: { name: "whoAmI", arguments: [] } });
  assert.deepEqual(json, { jsonrpc: "2.0", id: 2, error: { code: -32602, message: "Invalid tool call params" } });
});

test("POST /mcp 200: a read tool returns the internal API answer", async () => {
  const { json } = await send(call("whoAmI", {}), {}, { reply: () => Response.json({ user: "owner" }) });
  assert.deepEqual(json, { jsonrpc: "2.0", id: 1, result: { content: [{ type: "text", text: '{"user":"owner"}' }], structuredContent: { user: "owner" } } });
});

test("POST /mcp 200: a read tool calls the internal API with the key", async () => {
  const { calls } = await send(call("search_memory", { query: "orion", limit: 3 }));
  assert.deepEqual(calls, [{ method: "POST", path: "/v4/search", authorization: `Bearer ${API_KEY}`, contentType: "application/json", body: { q: "orion", indexOnly: true, manualContext: true, limit: 3, allContainers: true } }]);
});

test("POST /mcp 200: a GET tool sends no body and no content type", async () => {
  const { calls } = await send(call("listTopics", {}));
  assert.deepEqual(calls, [{ method: "GET", path: "/v4/topics?page=1&limit=50", authorization: `Bearer ${API_KEY}`, contentType: null, body: null }]);
});

test("POST /mcp 200: without an API key the internal call carries no authorization", async () => {
  const { calls } = await send(call("whoAmI", {}), {}, { apiKey: "" });
  assert.deepEqual(calls.map((entry) => entry.authorization), [null]);
});

test("POST /mcp 200: an unknown tool is a tool error", async () => {
  const { json, calls } = await send(call("nope", {}));
  assert.deepEqual(json.result, { isError: true, content: [{ type: "text", text: "Unknown tool" }] });
  assert.deepEqual(calls, []);
});

test("POST /mcp 200: an unexpected argument is a tool error", async () => {
  const { json, calls } = await send(call("whoAmI", { x: 1 }));
  assert.deepEqual(json.result, { isError: true, content: [{ type: "text", text: "Unexpected argument: x" }] });
  assert.deepEqual(calls, []);
});

test("POST /mcp 200: a missing required argument is a tool error", async () => {
  const { json } = await send(call("search_memory", {}));
  assert.deepEqual(json.result, { isError: true, content: [{ type: "text", text: "Missing query" }] });
});

test("POST /mcp 200: an internal API failure hides the response body", async () => {
  const { json } = await send(call("whoAmI", {}), {}, { reply: () => new Response("private error details", { status: 500 }) });
  assert.deepEqual(json.result, { isError: true, content: [{ type: "text", text: "Memory API request failed (500)" }] });
});

test("POST /mcp 200: an internal API answer that is not JSON hides the parse error", async () => {
  const { json } = await send(call("whoAmI", {}), {}, { reply: () => new Response("<html>private</html>", { status: 200 }) });
  assert.deepEqual(json.result, { isError: true, content: [{ type: "text", text: "Memory operation failed" }] });
});

test("POST /mcp 200: a space name that carries the API key is refused", async () => {
  const { json, calls } = await send(call("search_memory", { query: "q", containerTag: API_KEY }));
  assert.deepEqual(json.result, { isError: true, content: [{ type: "text", text: "Invalid containerTag" }] });
  assert.deepEqual(calls, []);
});

test("POST /mcp 200: a project id that carries the caller's bearer token is refused", async () => {
  const { json } = await send(call("add_memory", { content: "c", projectId: "caller-token-123" }), { Authorization: "Bearer caller-token-123" });
  assert.deepEqual(json.result, { isError: true, content: [{ type: "text", text: "Invalid projectId" }] });
});

test("POST /mcp 200: saving redacts the API key and the caller's bearer token", async () => {
  const { calls } = await send(call("add_memory", { content: `a ${API_KEY} b caller-token-123 c` }), { Authorization: "Bearer caller-token-123" });
  assert.deepEqual(calls.map((entry) => entry.body.content), ["a [REDACTED] b [REDACTED] c"]);
});

test("POST /mcp 200: saving without a project is shared and unkeyed", async () => {
  const { calls } = await send(call("add_memory", { content: "decision" }));
  assert.deepEqual(calls, [{ method: "POST", path: "/v3/documents", authorization: `Bearer ${API_KEY}`, contentType: "application/json", body: { containerTag: "memories", content: "decision", metadata: { sm_source: "remote-mcp", sm_scope: "shared" } } }]);
});

test("POST /mcp 200: saving with a project and a space", async () => {
  const { calls } = await send(call("add_memory", { content: "decision", projectId: "p-1", containerTag: "space" }));
  assert.deepEqual(calls[0].body, { containerTag: "space", content: "decision", metadata: { sm_source: "remote-mcp", sm_scope: "project", sm_project_id: "p-1" } });
});

test("POST /mcp 200: an idempotency key becomes a SHA-256 custom id", async () => {
  const { calls } = await send(call("add_memory", { content: "decision", idempotencyKey: "once" }));
  assert.match(calls[0].body.customId, /^remote-mcp:[0-9a-f]{64}$/);
});

test("POST /mcp 200: the same idempotency key and content give the same custom id", async () => {
  const first = await send(call("add_memory", { content: "decision", idempotencyKey: "once" }));
  const second = await send(call("add_memory", { content: "decision", idempotencyKey: "once" }));
  assert.equal(first.calls[0].body.customId, second.calls[0].body.customId);
});

test("POST /mcp 200: a different project gives a different custom id", async () => {
  const first = await send(call("add_memory", { content: "decision", idempotencyKey: "once" }));
  const second = await send(call("add_memory", { content: "decision", idempotencyKey: "once", projectId: "p" }));
  assert.notEqual(first.calls[0].body.customId, second.calls[0].body.customId);
});

test("POST /mcp 200: content that disappears after redaction is refused", async () => {
  const { json, calls } = await send(call("add_memory", { content: "<system-reminder>hidden</system-reminder>" }));
  assert.deepEqual(json.result, { isError: true, content: [{ type: "text", text: "No content remains after redaction" }] });
  assert.deepEqual(calls, []);
});

test("POST /mcp 200: saving with a document id is refused", async () => {
  const { json } = await send(call("add_memory", { content: "c", documentId: "d" }));
  assert.deepEqual(json.result, { isError: true, content: [{ type: "text", text: "Save requires content and does not accept documentId" }] });
});

test("POST /mcp 200: forgetting by document id", async () => {
  const { calls } = await send(call("add_memory", { action: "forget", documentId: "d1" }));
  assert.deepEqual(calls, [{ method: "DELETE", path: "/v4/memories", authorization: `Bearer ${API_KEY}`, contentType: "application/json", body: { containerTag: "memories", documentId: "d1" } }]);
});

test("POST /mcp 200: forgetting with a project id is refused", async () => {
  const { json } = await send(call("add_memory", { action: "forget", documentId: "d1", projectId: "p" }));
  assert.deepEqual(json.result, { isError: true, content: [{ type: "text", text: "Forget requires content or documentId and does not accept projectId or idempotencyKey" }] });
});
