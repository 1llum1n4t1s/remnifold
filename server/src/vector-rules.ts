// ベクトル索引の照合・再登録の判定のうち、入力だけから決まるもの。I/O（D1・Vectorize）を持たない。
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

// 索引済みの版が現行と違えば再登録する。索引に無い行は、無効化されていたか、前回の試行から10分以上たっていれば再登録する。
export function vectorNeedsReupsert(row: VectorCandidateRow, existing: VectorMetadata | undefined, now: number): boolean {
  if (existing) return !vectorMatchesCurrent(existing, row.topic_revision, row.organization_attempt);
  if (row.vector_status === "disabled") return true;
  const attemptedAt = row.vector_attempted_at ? Date.parse(row.vector_attempted_at) : 0;
  return !Number.isFinite(attemptedAt) || attemptedAt <= now - VECTOR_RETRY_AFTER_MS;
}

// 忘却済み・非表示の行の索引を消したあとに行へ書く状態。索引に残っていた行は、削除が成功すれば queued（変更IDつき）、失敗すれば pending。
// 索引に無かった行は disabled。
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

// 削除の後に索引へ戻してよい埋め込み。生きていて、整理で隠れておらず、まとめの試行中なら埋め込み完了済みで、
// 自動補強が許されている行だけが対象。それ以外は null（戻さない）。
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
