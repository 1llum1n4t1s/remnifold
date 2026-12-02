// 補強・抽出の再試行と、補強結果の記録のうち、入力だけから決まるもの。I/O（D1・AI）を持たない。
import type { ExtractedEnrichment } from "./enrichment-rules.ts";

export const EXTRACTION_BACKLOG_MAX_AHEAD_MS = 7 * 24 * 60 * 60_000;

// 一括モードか。EXTRACTION_BACKLOG_UNTIL が ISO 8601 UTC（Z 付き）で、scheduledTime より後、かつ7日以内のときだけ true。
export function extractionBacklogActive(untilValue: string | undefined, scheduledTime: number): boolean {
  const value = untilValue?.trim();
  if (!value || !Number.isFinite(scheduledTime) || !/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(:\d{2}(\.\d+)?)?Z$/u.test(value)) return false;
  const until = Date.parse(value);
  return until > scheduledTime && until <= scheduledTime + EXTRACTION_BACKLOG_MAX_AHEAD_MS;
}

export const extractionPending = (status: string): boolean => status === "pending" || status === "processing" || status === "failed";

type EnrichmentSettled = PromiseSettledResult<ExtractedEnrichment>;

export type FactStage =
  | { action: "skip" }
  | { action: "replace"; facts: ExtractedEnrichment["facts"] }
  | { action: "fail"; error: string };

// 事実の段階の次の動き。統合は原文の事実と重複するため保存しない。抽出が失敗していれば failed にする。
export function factStage(skipFacts: boolean | undefined, result: EnrichmentSettled): FactStage {
  if (skipFacts) return { action: "skip" };
  if (result.status === "fulfilled") return { action: "replace", facts: result.value.facts };
  return { action: "fail", error: `fact extraction: ${String(result.reason)}` };
}

export type TopicStage =
  | { action: "skip" }
  | { action: "replace"; topics: string[] }
  | { action: "fail"; error: string };

// トピックの段階の次の動き。明示トピックはAIなしで保存済みなので触らない。有効なトピックが0件なら失敗にする。
export function topicStage(explicitTopics: string[] | undefined, result: EnrichmentSettled): TopicStage {
  if (explicitTopics) return { action: "skip" };
  if (result.status === "rejected") return { action: "fail", error: `topic classification: ${String(result.reason)}` };
  if (result.value.topics.length === 0) {
    return { action: "fail", error: "topic classification: Workers AI returned no valid content topics" };
  }
  return { action: "replace", topics: result.value.topics };
}

// memory_enriched ログの facts 欄。事実の段階が失敗していれば、抽出結果の件数より先に failed を示す。
export function enrichmentLogFacts(skipFacts: boolean | undefined, errors: string[], result: EnrichmentSettled): "disabled" | "failed" | number {
  if (skipFacts) return "disabled";
  if (errors.some((error) => error.startsWith("fact"))) return "failed";
  return result.status === "fulfilled" ? result.value.facts.length : "failed";
}

// memory_enriched ログの topics 欄。明示トピックがあればそれをそのまま示す。
export function enrichmentLogTopics(explicitTopics: string[] | undefined, errors: string[], result: EnrichmentSettled): string[] | "failed" | number {
  if (explicitTopics) return explicitTopics;
  if (errors.some((error) => error.startsWith("topic classification:"))) return "failed";
  return result.status === "fulfilled" ? result.value.topics.length : "failed";
}
