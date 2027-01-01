import type { ExtractedEnrichment } from "./enrichment-rules.ts";

export const EXTRACTION_BACKLOG_MAX_AHEAD_MS = 7 * 24 * 60 * 60_000;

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

export function factStage(skipFacts: boolean | undefined, result: EnrichmentSettled): FactStage {
  if (skipFacts) return { action: "skip" };
  if (result.status === "fulfilled") return { action: "replace", facts: result.value.facts };
  return { action: "fail", error: `fact extraction: ${String(result.reason)}` };
}

export type TopicStage =
  | { action: "skip" }
  | { action: "replace"; topics: string[] }
  | { action: "fail"; error: string };

export function topicStage(explicitTopics: string[] | undefined, result: EnrichmentSettled): TopicStage {
  if (explicitTopics) return { action: "skip" };
  if (result.status === "rejected") return { action: "fail", error: `topic classification: ${String(result.reason)}` };
  if (result.value.topics.length === 0) {
    return { action: "fail", error: "topic classification: Workers AI returned no valid content topics" };
  }
  return { action: "replace", topics: result.value.topics };
}

export function enrichmentLogFacts(skipFacts: boolean | undefined, errors: string[], result: EnrichmentSettled): "disabled" | "failed" | number {
  if (skipFacts) return "disabled";
  if (errors.some((error) => error.startsWith("fact"))) return "failed";
  return result.status === "fulfilled" ? result.value.facts.length : "failed";
}

export function enrichmentLogTopics(explicitTopics: string[] | undefined, errors: string[], result: EnrichmentSettled): string[] | "failed" | number {
  if (explicitTopics) return explicitTopics;
  if (errors.some((error) => error.startsWith("topic classification:"))) return "failed";
  return result.status === "fulfilled" ? result.value.topics.length : "failed";
}
