// Stateless MCP adapter の判定のうち、入力だけから決まるもの。I/O を持たず、mcp.ts が結果に従って動く。
export type Json = Record<string, unknown>;
export type ApiCall = { path: string; method?: string; body?: Json };
export type RpcFailure = { code: number; message: string; status: number };
export type ToolDefinition = { inputSchema: { properties: Json; required: string[] } };

export const versions = ["2025-11-25", "2025-06-18", "2025-03-26"];
// RESTと同じく、最大長のUnicode本文とJSONエスケープを収容する。
export const maxBody = 2 * 1024 * 1024;

export function object(value: unknown): value is Json { return typeof value === "object" && value !== null && !Array.isArray(value); }
export function validString(value: unknown, max: number): value is string { return typeof value === "string" && value.trim().length > 0 && value.length <= max; }

export function validateToolArguments(definition: ToolDefinition, args: Json): void {
  const properties = definition.inputSchema.properties;
  for (const [key, value] of Object.entries(args)) {
    const schema = Object.hasOwn(properties, key) ? properties[key] as Json : undefined;
    if (!schema) throw new Error(`Unexpected argument: ${key}`);
    if (schema.type === "string" && !validString(value, typeof schema.maxLength === "number" ? schema.maxLength : 100)) throw new Error(`Invalid ${key}`);
    if (schema.type === "integer" && (!Number.isInteger(value) || (value as number) < 1 || (value as number) > (schema.maximum as number))) throw new Error(`Invalid ${key}`);
    if (schema.enum && !(schema.enum as unknown[]).includes(value)) throw new Error(`Invalid ${key}`);
  }
  for (const key of definition.inputSchema.required) if (!(key in args)) throw new Error(`Missing ${key}`);
}

// Provenance and space names are stored verbatim; reject secret-bearing identifiers
// rather than silently changing the target space or project.
export function assertPlainIdentifiers(args: Json, sanitize: (input: string) => string): void {
  for (const key of ["containerTag", "projectId"]) {
    const value = args[key];
    if (typeof value === "string" && sanitize(value) !== value.trim()) throw new Error(`Invalid ${key}`);
  }
}

// 読み取り系ツールが呼ぶ内部 API。書き込み系（add_memory）は null。
export function readToolRequest(name: string, args: Json): ApiCall | null {
  if (name === "search_memory") return { path: "/v4/search", method: "POST", body: { q: args.query, indexOnly: true, manualContext: true, limit: args.limit ?? 8, ...(args.containerTag ? { containerTag: args.containerTag } : { allContainers: true }) } };
  if (name === "getDocument") return { path: `/v3/documents/${encodeURIComponent(args.documentId as string)}${args.sourceCursor ? `?sourceCursor=${encodeURIComponent(args.sourceCursor as string)}` : ""}` };
  if (name === "listSpaces") return { path: "/v3/container-tags" };
  if (name === "whoAmI") return { path: "/v3/session" };
  if (name === "listTopics") return { path: `/v4/topics?page=${args.page ?? 1}&limit=${args.limit ?? 50}` };
  if (name === "listMemories" || name === "listDocuments") return { path: "/v3/documents/list", method: "POST", body: { page: args.page ?? 1, limit: args.limit ?? 10, projection: "index", ...(args.containerTag ? { containerTag: args.containerTag } : {}), ...(args.topic ? { topic: args.topic } : {}) } };
  if (name === "consolidate_memory") return { path: "/v4/consolidate", method: "POST", body: { projectId: args.projectId, force: true } };
  return null;
}

export function forgetRequest(args: Json): ApiCall {
  if ((!args.content && !args.documentId) || args.projectId || args.idempotencyKey) throw new Error("Forget requires content or documentId and does not accept projectId or idempotencyKey");
  return { path: "/v4/memories", method: "DELETE", body: { containerTag: args.containerTag ?? "memories", ...(args.documentId ? { documentId: args.documentId } : {}), ...(args.content ? { content: args.content } : {}) } };
}

export function saveContent(args: Json, sanitize: (input: string) => string): string {
  if (!args.content || args.documentId) throw new Error("Save requires content and does not accept documentId");
  const content = sanitize(args.content as string);
  if (!content) throw new Error("No content remains after redaction");
  return content;
}

export function saveRequest(args: Json, containerTag: unknown, content: string, customId?: string): ApiCall {
  return { path: "/v3/documents", method: "POST", body: { containerTag, content, ...(customId ? { customId } : {}), metadata: { sm_source: "remote-mcp", sm_scope: args.projectId ? "project" : "shared", ...(args.projectId ? { sm_project_id: args.projectId } : {}) } } };
}

export function transportFailure(headers: Headers): RpcFailure | null {
  if (!/^application\/json(?:\s*;|\s*$)/i.test(headers.get("Content-Type") ?? "")) return { code: -32600, message: "Content-Type must be application/json", status: 415 };
  const accept = headers.get("Accept") ?? "";
  if (!/\bapplication\/json\b/i.test(accept) || !/\btext\/event-stream\b/i.test(accept)) return { code: -32600, message: "Accept must include application/json and text/event-stream", status: 406 };
  const protocol = headers.get("MCP-Protocol-Version");
  if (protocol && !versions.includes(protocol)) return { code: -32600, message: "Unsupported protocol version", status: 400 };
  if (Number(headers.get("Content-Length")) > maxBody) return { code: -32600, message: "Request too large", status: 413 };
  return null;
}

export function isRpcMessage(message: unknown): message is Json & { method: string } {
  return object(message) && message.jsonrpc === "2.0" && typeof message.method === "string" &&
    !("id" in message && message.id !== null && typeof message.id !== "string" && !(typeof message.id === "number" && Number.isInteger(message.id)));
}

export function validInitializeParams(params: Json): params is Json & { protocolVersion: string } {
  return validString(params.protocolVersion, 40) && object(params.capabilities) && object(params.clientInfo) &&
    validString(params.clientInfo.name, 256) && validString(params.clientInfo.version, 256);
}

export function validToolCallParams(params: Json): params is Json & { name: string } {
  return validString(params.name, 100) && (params.arguments === undefined || object(params.arguments));
}

export function publicToolError(err: unknown): string {
  return err instanceof Error && /^(?:Unexpected argument|Invalid |Missing |Unknown tool|Forget requires|Save requires|No content remains|Memory API request failed)/.test(err.message) ? err.message : "Memory operation failed";
}
