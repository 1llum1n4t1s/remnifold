import { organizationVisible } from "./organization.ts";
import { HttpError, type JsonObject, type MemoryRow, isObject } from "./http-rules.ts";
import { cosineSimilarity, parseEmbedding } from "./enrichment-rules.ts";
import { vectorMatchesCurrent } from "./vector-rules.ts";

export type RankedMemoryRow = Pick<
  MemoryRow,
  "id" | "container_tag" | "content" | "metadata_json" | "created_at" | "updated_at"
> & Partial<Pick<MemoryRow, "embedding_json" | "topic_revision">> & {
  rank?: number;
  lexicalMatch?: boolean;
  semanticScore?: number;
  searchExcerpt?: string;
  organization_attempt?: string | null;
};

export function scopeFilter(body: JsonObject): string | undefined {
  const filters = body.filters;
  if (!isObject(filters) || !Array.isArray(filters.AND)) return undefined;
  for (const candidate of filters.AND) {
    if (
      isObject(candidate) &&
      candidate.key === "sm_scope" &&
      candidate.filterType === "metadata" &&
      typeof candidate.value === "string"
    ) {
      return candidate.value;
    }
  }
  return undefined;
}

export function buildFtsQuery(input: string): string | null {
  const normalized = input.normalize("NFKC").toLocaleLowerCase();
  const sequences = normalized.match(/[\p{L}\p{N}_-]+/gu) ?? [];
  const terms: string[] = [];
  for (const sequence of sequences) {
    const characters = [...sequence];
    if (characters.length < 3) continue;
    if (characters.length <= 24 || /^[\p{Script=Latin}\p{N}_-]+$/u.test(sequence)) {
      terms.push(sequence);
      continue;
    }
    const step = Math.max(1, Math.floor((characters.length - 2) / 12));
    for (let index = 0; index <= characters.length - 3; index += step) {
      terms.push(characters.slice(index, index + 3).join(""));
      if (terms.length >= 24) break;
    }
    if (terms.length >= 24) break;
  }
  const unique = [...new Set(terms)].slice(0, 24);
  if (unique.length === 0) return null;
  return unique.map((term) => `"${term.replaceAll('"', '""')}"`).join(" OR ");
}

const SEARCH_STOP_WORDS = new Set([
  "memory", "memories", "codex", "情報", "こと", "もの", "これ", "それ", "この", "その", "あの", "どの", "ここ", "そこ", "this", "that", "ため", "よう", "です", "ます",
  "ください", "する", "した", "して", "れる", "ある", "いる", "確認", "対応", "作業", "実装", "調査",
]);

export function searchQueryTerms(query: string): string[] {
  const segmenter = new Intl.Segmenter("ja", { granularity: "word" });
  const words = [...segmenter.segment(query)].filter((segment) => segment.isWordLike)
    .map((segment) => ({
      value: segment.segment.toLowerCase(),
      index: segment.index,
      end: segment.index + segment.segment.length,
    }));
  const useful = words.filter(({ value }) => value.length >= 2 && !SEARCH_STOP_WORDS.has(value));
  const japanese = /^[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}ー]+$/u;
  const compounds: string[] = [];
  const compounded = new Set<string>();
  for (let index = 0; index < useful.length - 1; index += 1) {
    const current = useful[index];
    const next = useful[index + 1];
    if (!current || !next || current.end !== next.index || !japanese.test(current.value) || !japanese.test(next.value)) {
      continue;
    }
    compounds.push(`${current.value}${next.value}`);
    compounded.add(current.value);
    compounded.add(next.value);
  }
  return [...new Set([
    ...useful.filter(({ value }) => !compounded.has(value)).map(({ value }) => value),
    ...compounds,
  ])].slice(0, 30);
}

export function memoryIndexV1(metadata: JsonObject): JsonObject | null {
  return isObject(metadata.memoryIndex) && metadata.memoryIndex.version === 1 ? metadata.memoryIndex : null;
}

export function indexRowMatchesTerms(index: JsonObject, topics: string[], terms: string[]): boolean {
  const text = [
    typeof index.title === "string" ? index.title : "",
    typeof index.description === "string" ? index.description : "",
    ...(Array.isArray(index.sections) ? index.sections.filter((value): value is string => typeof value === "string") : []),
    ...topics,
  ].join(" ").toLowerCase();
  return terms.some((term) => text.includes(term));
}

export function provenance(row: Pick<MemoryRow, "container_tag">, metadata: JsonObject): JsonObject {
  return {
    containerTag: row.container_tag,
    projectId: typeof metadata.sm_project_id === "string" ? metadata.sm_project_id : undefined,
    filepath: typeof metadata.filepath === "string" ? metadata.filepath : undefined,
  };
}

export type SessionFilter = { ids: string[]; source?: string; until?: Record<string, string> };
export const MAX_SESSION_IDS = 8;
export function sessionClause(session: SessionFilter, prefix: string): { clause: string; parameters: string[] } {
  const free = session.ids.filter((id) => session.until?.[id] === undefined);
  const parts: string[] = [];
  const parameters: string[] = [];
  if (free.length) {
    parts.push(`${prefix}task_session IN (${free.map(() => "?").join(", ")})`);
    parameters.push(...free);
  }
  for (const id of session.ids) {
    const until = session.until?.[id];
    if (until === undefined) continue;
    parts.push(`(${prefix}task_session = ? AND ${prefix}source_date <= julianday(?))`);
    parameters.push(id, until);
  }
  return { clause: `(${parts.join(" OR ")})`, parameters };
}

export function searchConditions(containerTag: string | undefined, scope: string | undefined, indexOnly: boolean, alias = "", manualContext = false, semanticEnabled = true, session?: SessionFilter) {
  const prefix = alias ? `${alias}.` : "";
  const conditions = [`${prefix}is_forgotten = 0`, organizationVisible(alias || "memories", semanticEnabled)];
  const parameters: (string | number)[] = [];
  if (containerTag !== undefined) {
    conditions.push(`${prefix}container_tag = ?`);
    parameters.push(containerTag);
  }
  if (scope) {
    conditions.push(`json_extract(${prefix}metadata_json, '$.sm_scope') = ?`);
    parameters.push(scope);
  }
  if (session !== undefined) {
    const match = sessionClause(session, "");
    conditions.push(`${prefix}id IN (SELECT memory_id FROM memory_search_projection WHERE ${match.clause})`);
    parameters.push(...match.parameters);
    if (session.source !== undefined) {
      conditions.push(`json_extract(${prefix}metadata_json, '$.sm_source') = ?`);
      parameters.push(session.source);
    }
  }
  if (indexOnly) conditions.push(`json_extract(${prefix}metadata_json, '$.memoryIndex.recallable') IS NOT 0`);
  if (indexOnly && !manualContext) conditions.push(`NOT (json_extract(${prefix}metadata_json, '$.sm_organization_manual_only') IS 1 AND EXISTS(SELECT 1 FROM memory_organization_versions WHERE memory_id=${prefix}id))`);
  return { clause: conditions.join(" AND "), parameters };
}

export function projectionSearchConditions(containerTag: string | undefined, scope: string | undefined, indexOnly: boolean, manualContext = false, containerColumn = "p.container_tag", session?: SessionFilter) {
  const conditions: string[] = [];
  const parameters: (string | number)[] = [];
  if (containerTag !== undefined) {
    conditions.push(`${session !== undefined && containerColumn === "p.container_tag" ? "+" : ""}${containerColumn} = ?`);
    parameters.push(containerTag);
  }
  if (scope) {
    conditions.push("p.sm_scope = ?");
    parameters.push(scope);
  }
  if (session !== undefined) {
    const match = sessionClause(session, "p.");
    conditions.push(match.clause);
    parameters.push(...match.parameters);
    if (session.source !== undefined) {
      conditions.push("EXISTS (SELECT 1 FROM memories AS session_source WHERE session_source.rowid = p.memory_rowid AND json_extract(session_source.metadata_json, '$.sm_source') = ?)");
      parameters.push(session.source);
    }
  }
  if (indexOnly) conditions.push("p.recallable = 1");
  if (indexOnly && !manualContext) conditions.push("NOT (p.manual_only_marker = 1 AND EXISTS(SELECT 1 FROM memory_organization_versions WHERE memory_id=p.memory_id))");
  return { clause: conditions.length ? conditions.join(" AND ") : "1 = 1", parameters };
}

export type IndexPattern = { weight: number; pattern: string };

export function indexPatternList(json: string): IndexPattern[] {
  const patterns = JSON.parse(json) as IndexPattern[];
  for (const { weight, pattern } of patterns) {
    if (!Number.isSafeInteger(weight) || weight < 0 || typeof pattern !== "string") throw new Error("invalid index pattern");
  }
  return patterns;
}

export function indexWeightSql(haystack: string, patterns: IndexPattern[]): string {
  if (patterns.length === 0) return "0";
  return patterns.map(({ weight }) => `CASE WHEN ${haystack} GLOB ? THEN ${weight} ELSE 0 END`).join(" + ");
}

export function indexLexicalPrioritySql(indexV1: string, indexText: string, patterns: IndexPattern[]): string {
  const matches = patterns.map(() => ` OR ${indexText} GLOB ?`).join("");
  return `CASE WHEN NOT ${indexV1}${matches} THEN 0 ELSE 1 END`;
}

export function mergeRankedMemories(
  lexical: RankedMemoryRow[],
  semantic: RankedMemoryRow[],
  limit: number,
): RankedMemoryRow[] {
  const candidates = new Map<string, { row: RankedMemoryRow; reciprocalRank: number }>();
  const add = (row: RankedMemoryRow, index: number) => {
    const current = candidates.get(row.id);
    if (current) {
      current.reciprocalRank += 1 / (60 + index + 1);
      if (typeof row.semanticScore === "number") current.row.semanticScore = row.semanticScore;
      return;
    }
    candidates.set(row.id, { row: { ...row }, reciprocalRank: 1 / (60 + index + 1) });
  };
  lexical.forEach((row, index) => add({ ...row, lexicalMatch: true }, index));
  semantic.forEach(add);
  return [...candidates.values()]
    .sort(
      (left, right) =>
        right.reciprocalRank - left.reciprocalRank ||
        right.row.updated_at.localeCompare(left.row.updated_at),
    )
    .slice(0, limit)
    .map((candidate) => candidate.row);
}

export function semanticVectorStatusClause(scope: string | undefined, session: SessionFilter | undefined, hiddenVectorsPending: boolean): string {
  return scope || session !== undefined || hiddenVectorsPending ? "" : " AND vector_status IN ('pending','queued','failed','disabled')";
}

export type SemanticMatch = { id: string; score: number; metadata?: VectorizeVector["metadata"] };

export function scoreEmbeddedRows(vector: number[], rows: RankedMemoryRow[]): Map<string, RankedMemoryRow> {
  const byId = new Map<string, RankedMemoryRow>();
  for (const row of rows) {
    const embedding = parseEmbedding(row.embedding_json ?? null);
    if (!embedding) continue;
    byId.set(row.id, { ...row, semanticScore: cosineSimilarity(vector, embedding) });
  }
  return byId;
}

export function mergeSemanticMatches(
  vector: number[],
  scored: Map<string, RankedMemoryRow>,
  matches: SemanticMatch[],
  hydrated: Map<string, RankedMemoryRow>,
  limit: number,
): RankedMemoryRow[] {
  const byId = new Map(scored);
  const fallbackIds = new Set(scored.keys());
  for (const match of matches) {
    const row = byId.get(match.id) ?? hydrated.get(match.id);
    if (!row) continue;
    let matchScore = match.score;
    if (!vectorMatchesCurrent(match, row.topic_revision ?? null, row.organization_attempt)) {
      const currentEmbedding = parseEmbedding(row.embedding_json ?? null);
      if (!currentEmbedding) continue;
      matchScore = cosineSimilarity(vector, currentEmbedding);
    }
    row.semanticScore = Math.max(row.semanticScore ?? -1, matchScore);
    if (!fallbackIds.has(row.id)) byId.set(row.id, row);
  }
  return [...byId.values()]
    .sort((left, right) => (right.semanticScore ?? -1) - (left.semanticScore ?? -1))
    .slice(0, limit);
}

export function manualOnlyMetadata(metadata: JsonObject, registered: boolean): JsonObject {
  if (!registered || metadata.sm_organization_manual_only !== true || !isObject(metadata.memoryIndex)) return metadata;
  return {...metadata,memoryIndex:{...metadata.memoryIndex,recallable:false}};
}

export function parseSessionFilter(body: JsonObject): SessionFilter | undefined {
  const validSessionId = (value: unknown): value is string => typeof value === "string" && value.trim().length > 0 && value.length <= 160;
  if (body.sessionId !== undefined && !validSessionId(body.sessionId)) {
    throw new HttpError(400, "sessionId must be a nonempty string of at most 160 characters");
  }
  if (body.sessionIds !== undefined) {
    if (body.sessionId !== undefined) throw new HttpError(400, "sessionIds cannot be combined with sessionId");
    if (!Array.isArray(body.sessionIds) || body.sessionIds.length < 1 || body.sessionIds.length > MAX_SESSION_IDS ||
        !body.sessionIds.every(validSessionId)) {
      throw new HttpError(400, `sessionIds must be an array of 1 to ${MAX_SESSION_IDS} nonempty strings of at most 160 characters`);
    }
  }
  if (body.sessionSource !== undefined && (body.sessionId === undefined && body.sessionIds === undefined || typeof body.sessionSource !== "string" ||
      !body.sessionSource.trim() || body.sessionSource.length > 64)) {
    throw new HttpError(400, "sessionSource requires sessionId or sessionIds and a nonempty string of at most 64 characters");
  }
  let sessionUntil: Record<string, string> | undefined;
  if (body.sessionUntil !== undefined) {
    const entries = isObject(body.sessionUntil) ? Object.entries(body.sessionUntil) : [];
    if (!Array.isArray(body.sessionIds) || !isObject(body.sessionUntil) || entries.length > MAX_SESSION_IDS ||
        !entries.every(([id, until]) => (body.sessionIds as unknown[]).includes(id) && typeof until === "string" && until.trim().length > 0 && until.length <= 64)) {
      throw new HttpError(400, "sessionUntil requires sessionIds and an object of ID keys from it with nonempty time strings of at most 64 characters");
    }
    sessionUntil = Object.fromEntries(entries as [string, string][]);
  }
  const sessionIds = Array.isArray(body.sessionIds) ? [...new Set(body.sessionIds as string[])]
    : typeof body.sessionId === "string" ? [body.sessionId] : undefined;
  const session: SessionFilter | undefined = sessionIds
    ? { ids: sessionIds, ...(typeof body.sessionSource === "string" ? { source: body.sessionSource } : {}), ...(sessionUntil ? { until: sessionUntil } : {}) } : undefined;
  return session;
}
