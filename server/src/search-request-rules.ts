// 検索要求の本文の検証と、検索結果の組み立てのうち、入力だけから決まるもの。I/O（D1・AI）を持たない。
import { HttpError, type JsonObject, assertOptionalBoolean, positiveInteger, stringValue } from "./http-rules.ts";
import { type SessionFilter, parseSessionFilter, scopeFilter } from "./search-rules.ts";
import { truncateUtf16 } from "./shared/unicode-text.ts";

export const MAX_CONTAINER_TAG_LENGTH = 160;
export const DEFAULT_LIMIT = 5;
export const MAX_LIMIT = 50;

// 全文・意味検索が各経路で読む候補数。要求件数の3倍（最低10件）を、上限までに収める。
export function candidateLimit(limit: number): number {
  return Math.min(MAX_LIMIT, Math.max(limit * 3, 10));
}

export type SearchRequest = {
  indexOnly: boolean;
  manualContext: boolean;
  query: string;
  allContainers: boolean;
  containerTag: string | undefined;
  limit: number;
  scope: string | undefined;
  session: SessionFilter | undefined;
};

export function parseSearchRequest(body: JsonObject): SearchRequest {
  assertOptionalBoolean(body, "indexOnly");
  const indexOnly = body.indexOnly === true;
  assertOptionalBoolean(body, "manualContext");
  const manualContext = indexOnly && body.manualContext === true;
  const query = typeof body.q === "string" ? truncateUtf16(body.q.trim(), 1_000) : "";
  assertOptionalBoolean(body, "allContainers");
  const allContainers = body.allContainers === true;
  if (allContainers && body.containerTag !== undefined) throw new HttpError(400, "allContainers cannot be combined with containerTag");
  const containerTag = allContainers ? undefined : stringValue(body.containerTag, "containerTag", MAX_CONTAINER_TAG_LENGTH);
  const limit = positiveInteger(body.limit, DEFAULT_LIMIT, MAX_LIMIT);
  const scope = scopeFilter(body);
  const session = parseSessionFilter(body);
  return { indexOnly, manualContext, query, allContainers, containerTag, limit, scope, session };
}

export function groupSourceIds(memberships: Array<{ summaryId: string; sourceId: string }>): Map<string, string[]> {
  const sourceIdsBySummary = new Map<string, string[]>();
  for (const membership of memberships) {
    const ids = sourceIdsBySummary.get(membership.summaryId) ?? [];
    ids.push(membership.sourceId);
    sourceIdsBySummary.set(membership.summaryId, ids);
  }
  return sourceIdsBySummary;
}

// 統合の要約行へ元記憶のIDを足す。全コンテナ検索では件数を伏せ、ID一覧が切られていることを示す。
export function withConsolidationSources<T extends { metadata_json: string }>(
  row: T, metadata: JsonObject, sourceIds: string[] | undefined, allContainers: boolean,
): T {
  if (!sourceIds && !(allContainers && metadata.sm_consolidation === true)) return row;
  metadata.sourceMemoryIds = sourceIds ?? [];
  if (!allContainers) metadata.sourceCount = sourceIds?.length ?? 0;
  metadata.sourceMemoryIdsTruncated = allContainers;
  return { ...row, metadata_json: JSON.stringify(metadata) };
}
