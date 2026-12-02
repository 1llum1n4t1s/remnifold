// HTTP 層の入力検証と行の型判定のうち、入力だけから決まるもの。I/O（D1・AI・時計）を持たない。
// readJson は Request の本文だけを読む。index.ts がここの結果に従って動く。
export type JsonObject = Record<string, unknown>;

// JSON escapingを含む最大長のcontent、entityContext、metadataをまとめて収容する。
export const MAX_BODY_BYTES = 2 * 1024 * 1024;

export type MemoryRow = {
  id: string;
  custom_id: string;
  container_tag: string;
  content: string;
  metadata_json: string;
  entity_context: string | null;
  status: string;
  is_forgotten: number;
  embedding_status: string;
  fact_status: string;
  embedding_model: string | null;
  fact_model: string | null;
  embedded_at: string | null;
  facts_extracted_at: string | null;
  enrichment_error: string | null;
  topic_status: string;
  topic_model: string | null;
  topics_extracted_at: string | null;
  topic_revision: string | null;
  embedding_json: string | null;
  vector_status: string;
  vector_mutation_id: string | null;
  vector_attempted_at: string | null;
  created_at: string;
  updated_at: string;
};

export type DocumentIndexRow = Pick<
  MemoryRow,
  "id" | "container_tag" | "metadata_json" | "status" | "created_at" | "updated_at"
> & { content_preview: string };

export class HttpError extends Error {
  readonly status: number;

  constructor(
    status: number,
    message: string,
  ) {
    super(message);
    this.status = status;
  }
}

export function isObject(value: unknown): value is JsonObject {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function isMemoryRow(value: unknown): value is MemoryRow {
  if (!isObject(value)) {
    return false;
  }

  return (
    typeof value.id === "string" &&
    typeof value.custom_id === "string" &&
    typeof value.container_tag === "string" &&
    typeof value.content === "string" &&
    typeof value.metadata_json === "string" &&
    (typeof value.entity_context === "string" || value.entity_context === null) &&
    typeof value.status === "string" &&
    typeof value.is_forgotten === "number" &&
    typeof value.embedding_status === "string" &&
    typeof value.fact_status === "string" &&
    (typeof value.embedding_model === "string" || value.embedding_model === null) &&
    (typeof value.fact_model === "string" || value.fact_model === null) &&
    (typeof value.embedded_at === "string" || value.embedded_at === null) &&
    (typeof value.facts_extracted_at === "string" || value.facts_extracted_at === null) &&
    (typeof value.enrichment_error === "string" || value.enrichment_error === null) &&
    typeof value.topic_status === "string" &&
    (typeof value.topic_model === "string" || value.topic_model === null) &&
    (typeof value.topics_extracted_at === "string" || value.topics_extracted_at === null) &&
    (typeof value.topic_revision === "string" || value.topic_revision === null) &&
    (typeof value.embedding_json === "string" || value.embedding_json === null) &&
    typeof value.vector_status === "string" &&
    (typeof value.vector_mutation_id === "string" || value.vector_mutation_id === null) &&
    (typeof value.vector_attempted_at === "string" || value.vector_attempted_at === null) &&
    typeof value.created_at === "string" &&
    typeof value.updated_at === "string"
  );
}

export function isDocumentIndexRow(value: unknown): value is DocumentIndexRow {
  return isObject(value) &&
    typeof value.id === "string" &&
    typeof value.container_tag === "string" &&
    typeof value.metadata_json === "string" &&
    typeof value.status === "string" &&
    typeof value.created_at === "string" &&
    typeof value.updated_at === "string" &&
    typeof value.content_preview === "string";
}

// 省略可能な真偽値オプションの検証。undefined（省略）だけを許し、null を含む他の値は 400 にする。
// 値の利用側は従来どおり `=== true` で判定する。
export function assertOptionalBoolean(body: JsonObject, name: string): void {
  if (body[name] !== undefined && typeof body[name] !== "boolean") throw new HttpError(400, `${name} must be a boolean`);
}

export function stringValue(value: unknown, name: string, maxLength: number): string {
  if (typeof value !== "string" || value.trim().length === 0) {
    throw new HttpError(400, `${name} is required`);
  }
  if (value.length > maxLength) {
    throw new HttpError(413, `${name} exceeds the maximum length`);
  }
  return value;
}

export function optionalString(value: unknown, name: string, maxLength: number): string | undefined {
  if (value === undefined || value === null || value === "") return undefined;
  if (typeof value !== "string") throw new HttpError(400, `${name} must be a string`);
  if (value.length > maxLength) throw new HttpError(413, `${name} exceeds the maximum length`);
  return value;
}

export function positiveInteger(value: unknown, fallback: number, max: number): number {
  if (value === undefined) return fallback;
  if (typeof value !== "number" || !Number.isInteger(value) || value < 1) {
    throw new HttpError(400, "limit and page must be positive integers");
  }
  return Math.min(value, max);
}

export function queryInteger(url: URL, name: string, fallback: number, max: number): number {
  const value = url.searchParams.get(name);
  if (value === null) return fallback;
  if (!/^\d+$/u.test(value)) throw new HttpError(400, `${name} must be a positive integer`);
  return positiveInteger(Number(value), fallback, max);
}

export async function readJson(request: Request): Promise<JsonObject> {
  const contentLength = Number(request.headers.get("content-length") ?? "0");
  if (Number.isFinite(contentLength) && contentLength > MAX_BODY_BYTES) {
    throw new HttpError(413, "Request body is too large");
  }
  const parts: string[] = [];
  if (request.body) {
    const reader = request.body.getReader();
    const decoder = new TextDecoder();
    const encoder = new TextEncoder();
    let decodedBytes = 0;
    let pending = "";
    const append = (part: string) => {
      decodedBytes += encoder.encode(part).byteLength;
      if (decodedBytes > MAX_BODY_BYTES) throw new HttpError(413, "Request body is too large");
      pending += part;
      if (pending.length >= 16_384) {
        parts.push(pending);
        pending = "";
      }
    };
    try {
      while (true) {
        const { value, done } = await reader.read();
        if (done) break;
        // Request.text()と同じBOM除去・置換後の長さを、巨大chunkでも小分けに数える。
        for (let offset = 0; offset < value.byteLength; offset += 16_384) {
          append(decoder.decode(value.subarray(offset, offset + 16_384), { stream: true }));
        }
      }
      append(decoder.decode());
      if (pending) parts.push(pending);
    } catch (error) {
      // 上流のcancel完了が遅くても、既に確定した413応答を待たせない。
      void reader.cancel().catch(() => undefined);
      throw error;
    } finally {
      reader.releaseLock();
    }
  }
  const body = parts.join("");
  try {
    const parsed: unknown = JSON.parse(body || "{}");
    if (!isObject(parsed)) throw new HttpError(400, "JSON body must be an object");
    return parsed;
  } catch (error) {
    if (error instanceof HttpError) throw error;
    throw new HttpError(400, "Invalid JSON body");
  }
}

export function hashesEqual(left: ArrayBuffer, right: ArrayBuffer): boolean {
  const leftBytes = new Uint8Array(left);
  const rightBytes = new Uint8Array(right);
  if (leftBytes.byteLength !== rightBytes.byteLength) return false;

  let difference = 0;
  for (let index = 0; index < leftBytes.byteLength; index += 1) {
    difference |= leftBytes[index]! ^ rightBytes[index]!;
  }
  return difference === 0;
}

export function metadataJson(value: unknown): string {
  if (value === undefined) return "{}";
  if (!isObject(value)) throw new HttpError(400, "metadata must be an object");
  const serialized = JSON.stringify(value);
  if (serialized.length > 64 * 1024) throw new HttpError(413, "metadata is too large");
  return serialized;
}

export function automaticEnrichmentAllowed(metadata: JsonObject): boolean {
  const memoryIndex = metadata.memoryIndex;
  return !isObject(memoryIndex) || memoryIndex.recallable !== false;
}

// D1 の過負荷（キュー滞留・10秒窓の資源超過など）を示す公式エラー文言だけを判定する。
// 出典: https://developers.cloudflare.com/d1/observability/debug-d1/
// 例外の cause に包まれて届く場合もあるため、たどれる範囲の message を確認する。
export function isD1Overload(error: unknown): boolean {
  for (let current: unknown = error, depth = 0; current && depth < 4; depth++) {
    const message = current instanceof Error ? current.message : typeof current === "string" ? current : "";
    if (message.includes("D1 DB is overloaded")) return true;
    current = current instanceof Error ? current.cause : undefined;
  }
  return false;
}
