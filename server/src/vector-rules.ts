import { isObject } from "./http-rules.ts";
import { parseEmbedding } from "./enrichment-rules.ts";

export const VECTOR_RETRY_AFTER_MS = 10 * 60 * 1_000;

type VectorMetadata = { metadata?: VectorizeVector["metadata"] };

export type VectorCandidateRow = {
  vector_status: string;
  vector_attempted_at: string | null;
  topic_revision: string | null;
  organization_attempt: string | null;
};

export function vectorMutationId(value: unknown): string | null {
  return isObject(value) && typeof value.mutationId === "string" ? value.mutationId : null;
}

export function vectorRevision(topicRevision: string | null): string {
  return topicRevision ?? "";
}

export function vectorMetadataRevision(value: VectorMetadata): string | null {
  return isObject(value.metadata) && typeof value.metadata.topic_revision === "string"
    ? value.metadata.topic_revision
    : null;
}

export function vectorMatchesCurrent(value: VectorMetadata, topicRevision: string | null, attempt?: string | null): boolean {
  return vectorMetadataRevision(value) === vectorRevision(topicRevision) && (!attempt || value.metadata?.organization_attempt === attempt);
}

export function vectorNeedsReupsert(row: VectorCandidateRow, existing: VectorMetadata | undefined, now: number): boolean {
  if (existing) return !vectorMatchesCurrent(existing, row.topic_revision, row.organization_attempt);
  if (row.vector_status === "disabled") return true;
  const attemptedAt = row.vector_attempted_at ? Date.parse(row.vector_attempted_at) : 0;
  return !Number.isFinite(attemptedAt) || attemptedAt <= now - VECTOR_RETRY_AFTER_MS;
}

export function forgottenVectorStatus(visible: boolean, deleteFailed: boolean, mutation: unknown): {
  status: "pending" | "queued" | "disabled"; mutationId: string | null;
} {
  if (!visible) return { status: "disabled", mutationId: null };
  return deleteFailed
    ? { status: "pending", mutationId: null }
    : { status: "queued", mutationId: vectorMutationId(mutation) };
}

type RestorableRow = {
  is_forgotten: number;
  organizationHidden: number;
  organization_attempt: string | null;
  embedding_status: string;
  embedding_json: string | null;
};

export function restorableEmbedding(row: RestorableRow | null | undefined, automaticAllowed: () => boolean): number[] | null {
  if (!row || row.is_forgotten !== 0 || row.organizationHidden) return null;
  if (row.organization_attempt && row.embedding_status !== "done") return null;
  return automaticAllowed() ? parseEmbedding(row.embedding_json) : null;
}

export function vectorUpsertMetadata(row: Pick<VectorCandidateRow, "topic_revision" | "organization_attempt">): Record<string, string> {
  return {
    topic_revision: vectorRevision(row.topic_revision),
    ...(row.organization_attempt ? { organization_attempt: row.organization_attempt } : {}),
  };
}
