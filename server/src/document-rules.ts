// 文書の保存・一覧・更新・忘却・再補強の要求の検証と、応答の組み立てのうち、入力だけから決まるもの。
// I/O（D1・AI）を持たない。index.ts がここの結果に従って動く。
import {
  HttpError, type JsonObject, assertOptionalBoolean, isObject, metadataJson, optionalString, positiveInteger, stringValue,
} from "./http-rules.ts";
import {
  MAX_CONTENT_LENGTH, MAX_TOPIC_LENGTH, UNCLASSIFIED_TOPIC, explicitTopicsFromMetadata, normalizeTopic, topicKey,
} from "./enrichment-rules.ts";
import { MAX_CONTAINER_TAG_LENGTH, MAX_LIMIT } from "./search-request-rules.ts";

export type DocumentProjection = "full" | "index" | "ids" | "capture";
const PROJECTIONS: readonly string[] = ["full", "index", "ids", "capture"];

// 保存・更新の直後に各段階へ置く状態。補強しないなら disabled、明示トピックがあれば補強の有無によらず pending。
export function initialEnrichmentStatuses(shouldEnrich: boolean, explicitTopics: string[] | undefined) {
  const stage = shouldEnrich ? "pending" : "disabled";
  return { enrichment: stage, vector: stage, topic: explicitTopics ? "pending" : stage };
}

// 既存の取り込みの再利用は、project 単位の Codex v2 capture（customId が captureKey から決まる）だけに許す。
export function assertReusableCapture(containerTag: string, requestedCustomId: string | undefined, metadata: JsonObject): {
  captureKey: string; projectId: string; customId: string;
} {
  const { captureKey, sm_project_id: projectId } = metadata;
  if (
    containerTag !== "memories" ||
    !requestedCustomId ||
    metadata.captureVersion !== 2 ||
    typeof captureKey !== "string" ||
    captureKey.length === 0 ||
    requestedCustomId !== `codex-turn-v2:${captureKey}` ||
    typeof projectId !== "string" ||
    projectId.length === 0 ||
    projectId.length > MAX_CONTAINER_TAG_LENGTH
  ) {
    throw new HttpError(400, "reuseExistingCapture requires an exact project-scoped Codex v2 capture");
  }
  return { captureKey, projectId, customId: requestedCustomId };
}

export type ListDocumentsRequest = {
  containerTag: string | undefined;
  requestedTopic: string | undefined;
  projection: DocumentProjection;
  enrichmentEligible: boolean;
  recentTasks: boolean;
  excludeSessionId: string | undefined;
  page: number;
  limit: number;
  offset: number;
};

export function parseListDocumentsRequest(body: JsonObject): ListDocumentsRequest {
  const containerTag = optionalString(body.containerTag, "containerTag", MAX_CONTAINER_TAG_LENGTH);
  const requestedTopic = optionalString(body.topic, "topic", MAX_TOPIC_LENGTH);
  if (body.projection !== undefined && (typeof body.projection !== "string" || !PROJECTIONS.includes(body.projection))) {
    throw new HttpError(400, "projection must be full, index, ids, or capture");
  }
  assertOptionalBoolean(body, "enrichmentEligible");
  const projection = (body.projection ?? "full") as DocumentProjection;
  assertOptionalBoolean(body, "recentTasks");
  const recentTasks = body.recentTasks === true;
  if (recentTasks && (projection !== "index" || containerTag || requestedTopic)) {
    throw new HttpError(400, "recentTasks requires index projection without containerTag or topic");
  }
  if (body.excludeSessionId !== undefined && (!recentTasks || typeof body.excludeSessionId !== "string" ||
      !body.excludeSessionId.trim() || body.excludeSessionId.length > 160)) {
    throw new HttpError(400, "excludeSessionId requires recentTasks and a nonempty string of at most 160 characters");
  }
  const page = positiveInteger(body.page, 1, 100_000);
  const limit = positiveInteger(body.limit, 10, MAX_LIMIT);
  return {
    containerTag,
    requestedTopic,
    projection,
    enrichmentEligible: body.enrichmentEligible === true,
    recentTasks,
    excludeSessionId: typeof body.excludeSessionId === "string" ? body.excludeSessionId : undefined,
    page,
    limit,
    offset: (page - 1) * limit,
  };
}

// 一覧の絞り込み。直近作業は射影テーブルの recent_eligible（想起可能条件を含む）で絞るため、想起可能条件を重ねない。
// 束縛値の順序は、直近作業の除外セッション、コンテナー、トピックの順（SQL の ? の並びと同じ）。
export function documentListFilters(request: ListDocumentsRequest): {
  conditions: string[]; parameters: (string | number)[]; recentConditions: string[];
} {
  const { containerTag, requestedTopic, enrichmentEligible, recentTasks, excludeSessionId } = request;
  const conditions = ["m.is_forgotten = 0"];
  if (enrichmentEligible && !recentTasks) {
    conditions.push("json_extract(m.metadata_json, '$.memoryIndex.recallable') IS NOT 0");
  }
  const parameters: (string | number)[] = [];
  const recentConditions = ["p.recent_eligible = 1"];
  if (recentTasks && excludeSessionId !== undefined) {
    recentConditions.push("p.task_session <> ?");
    parameters.push(excludeSessionId);
  }
  if (containerTag) {
    conditions.push("m.container_tag = ?");
    parameters.push(containerTag);
  }
  if (requestedTopic) {
    if (topicKey(requestedTopic) === UNCLASSIFIED_TOPIC) {
      conditions.push(
        `NOT EXISTS (
           SELECT 1 FROM memory_topics AS mt
           WHERE mt.memory_id = m.id AND mt.source_revision = m.topic_revision
         )`,
      );
    } else {
      const topic = normalizeTopic(requestedTopic);
      if (!topic) throw new HttpError(400, "topic must be a valid content topic");
      conditions.push(
        `EXISTS (
           SELECT 1 FROM memory_topics AS mt
           WHERE mt.memory_id = m.id AND mt.source_revision = m.topic_revision
             AND mt.topic_key = ?
         )`,
      );
      parameters.push(topicKey(topic));
    }
  }
  return { conditions, parameters, recentConditions };
}

// D1 の集計列は数値でも文字列でも返り得る。行が無い・オブジェクトでない・列が null のときは 0。
export function readTotal(row: unknown, key: string): number {
  const value = isObject(row) ? row[key] : 0;
  return typeof value === "number" ? value : Number(value ?? 0);
}

export function pagination(page: number, limit: number, total: number, withHasMore: boolean): JsonObject {
  return {
    currentPage: page,
    limit,
    totalItems: total,
    totalPages: Math.ceil(total / limit),
    ...(withHasMore ? { hasMore: page * limit < total } : {}),
  };
}

export function topicsResponse(
  page: number, limit: number, countRow: unknown, unclassifiedRow: unknown, topicRows: unknown[],
): JsonObject {
  return {
    topics: topicRows.map((row) => ({
      topic: isObject(row) && typeof row.topic === "string" ? row.topic : "",
      documentCount: readTotal(row, "documentCount"),
    })),
    unclassifiedCount: readTotal(unclassifiedRow, "total"),
    pagination: pagination(page, limit, readTotal(countRow, "total"), true),
  };
}

export function documentsResponse(
  documents: JsonObject[], projection: DocumentProjection, recentTasks: boolean, pageInfo: JsonObject,
): JsonObject {
  return {
    documents,
    ...(recentTasks ? { recentTasks: true } : {}),
    ...(projection === "full" ? {
      memoryEntries: documents.map((document) => ({
        id: document.id,
        memory: document.content,
        content: document.content,
        isForgotten: false,
        isLatest: true,
        createdAt: document.createdAt,
        updatedAt: document.updatedAt,
        topics: document.topics,
        provenance: document.provenance,
      })),
    } : {}),
    pagination: pageInfo,
  };
}

export function parseUpdateRequest(body: JsonObject): {
  content: string | undefined; metadata: string | undefined; explicitTopics: string[] | undefined;
} {
  const content = optionalString(body.content, "content", MAX_CONTENT_LENGTH);
  const metadata = body.metadata === undefined ? undefined : metadataJson(body.metadata);
  const explicitTopics = body.metadata === undefined ? undefined : explicitTopicsFromMetadata(body.metadata as JsonObject);
  if (content === undefined && metadata === undefined) throw new HttpError(400, "No update supplied");
  return { content, metadata, explicitTopics };
}

export function parseForgetRequest(body: JsonObject): { containerTag: string; content: string | undefined; documentId: string | undefined } {
  const containerTag = stringValue(body.containerTag, "containerTag", MAX_CONTAINER_TAG_LENGTH);
  const content = body.content === undefined ? undefined : stringValue(body.content, "content", MAX_CONTENT_LENGTH);
  const documentId = body.documentId === undefined ? undefined : stringValue(body.documentId, "documentId", 64);
  if (!content && !documentId) throw new HttpError(400, "content or documentId is required");
  return { containerTag, content, documentId };
}

// 保存済みの metadata.topics のうち文字列だけ（検証はしない）。
export function storedTopicStrings(metadata: JsonObject): string[] {
  return Array.isArray(metadata.topics) ? metadata.topics.filter((topic): topic is string => typeof topic === "string") : [];
}

// 再補強の計画。統合は事実を作らないため事実の段階を disabled にし、明示トピックは保存と同時に done になる。
export function enrichmentRetryPlan(metadata: JsonObject, explicitTopics: string[] | undefined) {
  const skipFacts = metadata.sm_consolidation === true;
  return {
    skipFacts,
    factStatus: skipFacts ? "disabled" : "pending",
    topicStatus: explicitTopics ? "done" : "pending",
    projectId: typeof metadata.sm_project_id === "string" ? metadata.sm_project_id : undefined,
  };
}
