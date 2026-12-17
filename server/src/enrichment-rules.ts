// 事実・分類・統合要約の検証と整形のうち、入力だけから決まるもの。I/O（D1・AI）を持たない。
import { truncateUtf16 } from "./shared/unicode-text.ts";
import { HttpError, type JsonObject, isObject } from "./http-rules.ts";

export const MAX_FACTS_PER_MEMORY = 12;
export const MAX_TOPICS_PER_MEMORY = 5;
export const MAX_TOPIC_LENGTH = 80;
export const UNCLASSIFIED_TOPIC = "__unclassified__";
export const MAX_CONTENT_LENGTH = 200_000;

export type ExtractedFact = {
  subject: string;
  predicate: string;
  object: string;
  confidence: number;
  exclusive: boolean;
};

export type ExtractedEnrichment = {
  facts: ExtractedFact[];
  topics: string[];
};

export type ConsolidationPayload = {
  title: string;
  overview: string;
  verified: string[];
  unverified: string[];
  unresolved: string[];
  nextActions: string[];
};

export function normalizedFactPart(value: string): string {
  return value.normalize("NFKC").trim().replace(/\s+/gu, " ").toLocaleLowerCase();
}

export function clampConfidence(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value)
    ? Math.min(1, Math.max(0, value))
    : 0.5;
}

export function cleanFactPart(value: unknown, maxLength: number): string | null {
  if (typeof value !== "string") return null;
  const clean = value.normalize("NFKC").trim().replace(/\s+/gu, " ");
  return clean.length > 0 ? truncateUtf16(clean, maxLength) : null;
}

export function normalizeTopic(value: unknown): string | null {
  if (typeof value !== "string") return null;
  const topic = value.normalize("NFKC").trim().replace(/\s+/gu, " ");
  if (topic.length === 0 || topic.length > MAX_TOPIC_LENGTH) return null;
  if (topic.toLowerCase() === UNCLASSIFIED_TOPIC) return null;
  if (/[\u0000-\u001f\u007f]/u.test(topic)) return null;
  if (/^(?:[0-9a-f]{12,}|[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})$/iu.test(topic)) return null;
  if (/__[a-z0-9_-]*[0-9a-f]{8,}$/iu.test(topic)) return null;
  if (
    /^(?:session|thread|conversation|container|folder|repo|project)[\s:_-]*(?:[0-9a-f-]{8,}|[a-z0-9_-]{16,})$/iu.test(
      topic,
    )
  ) return null;
  return topic;
}

export function topicKey(topic: string): string {
  return topic.normalize("NFKC").toLowerCase();
}

export function validatedTopics(value: unknown, fieldName = "metadata.topics"): string[] {
  if (!Array.isArray(value) || value.length < 1 || value.length > MAX_TOPICS_PER_MEMORY) {
    throw new HttpError(400, `${fieldName} must contain 1 to ${MAX_TOPICS_PER_MEMORY} topic labels`);
  }
  const topics = new Map<string, string>();
  for (const candidate of value) {
    const topic = normalizeTopic(candidate);
    if (!topic) {
      throw new HttpError(
        400,
        `${fieldName} labels must be content topics up to ${MAX_TOPIC_LENGTH} characters`,
      );
    }
    const key = topicKey(topic);
    if (!topics.has(key)) topics.set(key, topic);
  }
  return [...topics.values()];
}

export function explicitTopicsFromMetadata(metadata: JsonObject): string[] | undefined {
  return metadata.topics === undefined ? undefined : validatedTopics(metadata.topics);
}

export function parseEmbedding(value: string | null): number[] | null {
  if (!value) return null;
  try {
    const parsed: unknown = JSON.parse(value);
    if (
      !Array.isArray(parsed) ||
      parsed.length !== 1_024 ||
      !parsed.every((item) => typeof item === "number" && Number.isFinite(item))
    ) {
      return null;
    }
    return parsed;
  } catch {
    return null;
  }
}

export function cosineSimilarity(left: number[], right: number[]): number {
  let dot = 0;
  let leftNorm = 0;
  let rightNorm = 0;
  for (let index = 0; index < left.length; index += 1) {
    const leftValue = left[index] ?? 0;
    const rightValue = right[index] ?? 0;
    dot += leftValue * rightValue;
    leftNorm += leftValue * leftValue;
    rightNorm += rightValue * rightValue;
  }
  if (leftNorm === 0 || rightNorm === 0) return 0;
  return dot / Math.sqrt(leftNorm * rightNorm);
}

export function parseEnrichmentPayload(contentJson: string): ExtractedEnrichment {
  const parsed: unknown = JSON.parse(contentJson);
  // 抽出はトピックだけを要求するので、facts は無くてよい。
  const facts: unknown = isObject(parsed) && parsed.facts !== undefined ? parsed.facts : [];
  if (!isObject(parsed) || !Array.isArray(facts) || !Array.isArray(parsed.topics)) {
    throw new Error("Workers AI returned an invalid enrichment payload");
  }

  const unique = new Map<string, ExtractedFact>();
  for (const value of facts.slice(0, MAX_FACTS_PER_MEMORY)) {
    if (!isObject(value)) continue;
    const subject = cleanFactPart(value.subject, 200);
    const predicate = cleanFactPart(value.predicate, 160);
    const object = cleanFactPart(value.object, 1_000);
    if (!subject || !predicate || !object) continue;
    const key = `${normalizedFactPart(subject)}\u0000${normalizedFactPart(predicate)}\u0000${normalizedFactPart(object)}`;
    unique.set(key, {
      subject,
      predicate,
      object,
      confidence: clampConfidence(value.confidence),
      exclusive: value.exclusive === true,
    });
  }
  const topics = new Map<string, string>();
  for (const value of parsed.topics.slice(0, MAX_TOPICS_PER_MEMORY)) {
    const topic = normalizeTopic(value);
    if (topic) {
      const key = topicKey(topic);
      if (!topics.has(key)) topics.set(key, topic);
    }
  }
  return { facts: [...unique.values()], topics: [...topics.values()] };
}

export function cleanConsolidationText(value: unknown, maxLength: number): string | null {
  if (typeof value !== "string") return null;
  const clean = value.normalize("NFKC").trim().replace(/[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f]/gu, "");
  return clean.length > 0 ? truncateUtf16(clean, maxLength) : null;
}

export function consolidationList(value: unknown): string[] {
  if (!Array.isArray(value) || value.length > 30) {
    throw new Error("Workers AI returned an invalid consolidation list");
  }
  const result: string[] = [];
  for (const item of value) {
    const clean = cleanConsolidationText(item, 1_000);
    if (!clean) throw new Error("Workers AI returned an invalid consolidation item");
    result.push(clean);
  }
  return result;
}

export function parseConsolidationPayload(contentJson: string): ConsolidationPayload {
  const parsed: unknown = JSON.parse(contentJson);
  if (!isObject(parsed)) throw new Error("Workers AI returned an invalid consolidation payload");
  const title = cleanConsolidationText(parsed.title, 200);
  const overview = cleanConsolidationText(parsed.overview, 4_000);
  if (!title || !overview) throw new Error("Workers AI returned an invalid consolidation payload");
  return {
    title,
    overview,
    verified: consolidationList(parsed.verified),
    unverified: consolidationList(parsed.unverified),
    unresolved: consolidationList(parsed.unresolved),
    nextActions: consolidationList(parsed.nextActions),
  };
}

export function renderConsolidation(payload: ConsolidationPayload): string {
  const section = (heading: string, items: string[]) =>
    `## ${heading}\n\n${items.length > 0 ? items.map((item) => `- ${item}`).join("\n") : "- なし"}`;
  return truncateUtf16([
    `# ${payload.title}`,
    payload.overview,
    section("検証済み", payload.verified),
    section("未検証", payload.unverified),
    section("未解決", payload.unresolved),
    section("次の手", payload.nextActions),
  ].join("\n\n"), MAX_CONTENT_LENGTH);
}
