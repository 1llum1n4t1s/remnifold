// 統合（checkpoint）の入力の予算・再生成の上限・実行対象の選定のうち、入力だけから決まるもの。I/O（D1・AI）を持たない。
import { truncateUtf16 } from "./shared/unicode-text.ts";
import type { ConsolidationPayload } from "./enrichment-rules.ts";
import type { JsonObject } from "./http-rules.ts";

export const MAX_CONSOLIDATION_INPUT_LENGTH = 90_000;
export const MAX_RECURRING_CONSOLIDATIONS = 25;

export type ConsolidationInputSource = { id: string; containerTag: string; createdAt: string; content: string };

// 前回の要約は20,000文字まで、各原文は残りの予算を件数で割って500〜5,000文字に切る。
export function consolidationInput(previousSummary: string | null, sources: ConsolidationInputSource[]) {
  const baseline = previousSummary ? truncateUtf16(previousSummary, 20_000) : null;
  const overhead = 250;
  const available = Math.max(1_000, MAX_CONSOLIDATION_INPUT_LENGTH - (baseline?.length ?? 0));
  const perSource = Math.max(500, Math.min(5_000, Math.floor(available / Math.max(1, sources.length)) - overhead));
  const records = sources.map((source) => ({
    id: source.id,
    containerTag: source.containerTag,
    createdAt: source.createdAt,
    content: truncateUtf16(source.content, perSource),
  }));
  return { baseline, records };
}

// 通常の出力も予算内に抑え、切断・不正JSON時だけ同じ入力で短い出力を一度再生成する。
export function consolidationLimits(compact: boolean) {
  return compact
    ? { titleLength: 80, overviewLength: 400, maxItems: 3, itemLength: 120 }
    : { titleLength: 120, overviewLength: 800, maxItems: 6, itemLength: 200 };
}

export type ConsolidationAttemptLog = {
  event: "memory_consolidation_output_invalid";
  attempt: number;
  finishReason: string | null;
  outputCharacters: number;
  sourceCount: number;
  retrying: boolean;
};

// 本文やAI出力は含めない（件数と終了理由だけ）。
export function consolidationInvalidLog(
  attemptIndex: number, finishReason: string | undefined, outputCharacters: number, sourceCount: number,
): ConsolidationAttemptLog {
  return {
    event: "memory_consolidation_output_invalid",
    attempt: attemptIndex + 1,
    finishReason: finishReason ?? null,
    outputCharacters,
    sourceCount,
    retrying: attemptIndex !== 1,
  };
}

export const MAX_STORED_CONSOLIDATION_SOURCE_CONTAINERS = 50;
export const MAX_STORED_CONSOLIDATION_SOURCE_IDS = 1_000;

export type ConsolidationRecordSource = { id: string; containerTag: string; scope: unknown };

// 新しい統合の metadata。原文IDは重複を除いて新しい1,000件、原文コンテナーは新しい50件だけ保存し、切り詰めを示す。
// sm_scope は原文（と前回の統合）の scope が1種類のときだけ付ける。
export function consolidationRecord(input: {
  payload: ConsolidationPayload;
  previousMetadata: JsonObject;
  priorSourceIds: string[];
  sources: ConsolidationRecordSource[];
  projectId: string | null;
  revision: number;
  now: string;
}): { metadata: JsonObject; sourceMemoryIds: string[]; storedSourceMemoryIds: string[] } {
  const { payload, previousMetadata, priorSourceIds, sources, projectId, revision, now } = input;
  const sourceMemoryIds = [...new Set([...priorSourceIds, ...sources.map((source) => source.id)])];
  const storedSourceMemoryIds = sourceMemoryIds.slice(-MAX_STORED_CONSOLIDATION_SOURCE_IDS);
  const sourceContainers = new Set<string>();
  if (Array.isArray(previousMetadata.sourceContainerTags)) {
    for (const value of previousMetadata.sourceContainerTags) {
      if (typeof value === "string" && value.length > 0) sourceContainers.add(value);
    }
  }
  for (const source of sources) sourceContainers.add(source.containerTag);
  const scopes = new Set(
    sources.flatMap((source) => typeof source.scope === "string" && source.scope.length > 0 ? [source.scope] : []),
  );
  if (typeof previousMetadata.sm_scope === "string") scopes.add(previousMetadata.sm_scope);
  const sections = [
    ...payload.verified.map((item) => `検証済み: ${item}`),
    ...payload.unverified.map((item) => `未検証: ${item}`),
    ...payload.unresolved.map((item) => `未解決: ${item}`),
    ...payload.nextActions.map((item) => `次の手: ${item}`),
  ].slice(0, 4).map((item) => truncateUtf16(item, 60));
  const allSourceContainerTags = [...sourceContainers];
  const storedSourceContainerTags = allSourceContainerTags.slice(-MAX_STORED_CONSOLIDATION_SOURCE_CONTAINERS);
  const metadata: JsonObject = {
    title: payload.title,
    sm_consolidation: true,
    sourceMemoryIds: storedSourceMemoryIds,
    sourceCount: sourceMemoryIds.length,
    sourceMemoryIdsTruncated: storedSourceMemoryIds.length < sourceMemoryIds.length,
    consolidationNewSourceMemoryIds: sources.map((source) => source.id),
    consolidationCreatedAt: now,
    consolidationRevision: revision,
    sourceContainerTags: storedSourceContainerTags,
    sourceContainerTagsTruncated: previousMetadata.sourceContainerTagsTruncated === true ||
      storedSourceContainerTags.length < allSourceContainerTags.length,
    ...(projectId ? { sm_project_id: projectId } : {}),
    ...(scopes.size === 1 ? { sm_scope: [...scopes][0] } : {}),
    memoryIndex: {
      version: 1,
      title: payload.title,
      description: truncateUtf16(payload.overview, 1_000),
      sections,
      recallable: true,
    },
  };
  return { metadata, sourceMemoryIds, storedSourceMemoryIds };
}

type ScheduledTarget = { initialBackfillCompleted: number | null };

// 初回バックフィル中の対象を先に全件、定期の対象は先頭25件だけを実行する。
export function scheduledConsolidationTargets<T extends ScheduledTarget>(due: T[]): T[] {
  const initial = due.filter((target) => target.initialBackfillCompleted !== 1);
  const recurring = due.filter((target) => target.initialBackfillCompleted === 1).slice(0, MAX_RECURRING_CONSOLIDATIONS);
  return [...initial, ...recurring];
}
