// 検索の語抽出・絞り込み条件（SQL 文字列と束縛値）・結果整形・順位付けのうち、入力だけから決まるもの。
// I/O（D1・Vectorize・AI）を持たない。index.ts がここの結果に従って動く。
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

// 索引行が、検索語のいずれかに索引・分類で一致するか。検索語が空なら一致しない。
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

// 検索の絞り込み。id は metadata.sessionId、source は metadata.sm_source（codex / claude-code）の完全一致。
// until は ID ごとの時刻の上限（sessionUntil）。その ID の記録は、元ターンの時刻（射影の source_date）が上限以下のものだけが一致する。
export type SessionFilter = { ids: string[]; source?: string; until?: Record<string, string> };
// sessionIds（再開で ID が変わった同じ会話の ID 群）を含め、一度に指定できる ID の上限。
export const MAX_SESSION_IDS = 8;
// 射影の列（prefix は "" か "p."）で書いた絞り込み。上限なしの ID は IN、上限ありの ID は「ID 一致 かつ source_date <= julianday(上限)」の OR。
// 上限の時刻が解釈できない（julianday が NULL）場合は比較が偽になり、その ID の記録は一致しない（fail closed）。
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
    // 記録のメタデータ sessionId の完全一致。値は射影テーブルの task_session（migration 0014）と同じ式で、型の違う値は一致しない。
    const match = sessionClause(session, "");
    conditions.push(`${prefix}id IN (SELECT memory_id FROM memory_search_projection WHERE ${match.clause})`);
    parameters.push(...match.parameters);
    if (session.source !== undefined) {
      // クライアント種別（metadata.sm_source）の完全一致。sm_source の無い旧記録は種別不明として一致しない。
      conditions.push(`json_extract(${prefix}metadata_json, '$.sm_source') = ?`);
      parameters.push(session.source);
    }
  }
  if (indexOnly) conditions.push(`json_extract(${prefix}metadata_json, '$.memoryIndex.recallable') IS NOT 0`);
  if (indexOnly && !manualContext) conditions.push(`NOT (json_extract(${prefix}metadata_json, '$.sm_organization_manual_only') IS 1 AND EXISTS(SELECT 1 FROM memory_organization_versions WHERE memory_id=${prefix}id))`);
  return { clause: conditions.join(" AND "), parameters };
}

// searchConditions と同じ絞り込みを、射影テーブル memory_search_projection（別名 p）の列で書いたもの。
// 射影は migration 0014 のトリガーで書込みのたびに保守され、忘却済みの行を含まないため is_forgotten の条件は不要。
// 列の値は旧来の json_extract 式と同じ値（ビュー memory_search_projection_source が唯一の定義）なので、絞り込み結果も同じになる。
// 束縛値の順序は searchConditions と同じ（コンテナ、スコープ）。
// 非表示判定（organizationVisibleId）は他テーブルに依存するため含めない。呼び出し元が、判定回数が最も少なくなる段で加える。
// containerColumn は、memories を外側で読む文（本文の部分一致）で memories 側の列を指定し、
// idx_memories_container_updated による絞り込みを使うためのもの（射影の container_tag は memories と常に同じ値）。
export function projectionSearchConditions(containerTag: string | undefined, scope: string | undefined, indexOnly: boolean, manualContext = false, containerColumn = "p.container_tag", session?: SessionFilter) {
  const conditions: string[] = [];
  const parameters: (string | number)[] = [];
  if (containerTag !== undefined) {
    // セッション絞り込みでは、コンテナの索引ではなく task_session の索引（migration 0015）で絞らせる。
    // 統計の無い D1 ではコンテナの索引が選ばれやすいため、射影側の列には単項プラスを付けて索引の候補から外す（値は変わらない）。
    conditions.push(`${session !== undefined && containerColumn === "p.container_tag" ? "+" : ""}${containerColumn} = ?`);
    parameters.push(containerTag);
  }
  if (scope) {
    // sm_scope は型宣言のない列に生の値で保存しているため、旧式の json_extract(...) = ? と同じ比較になる。
    conditions.push("p.sm_scope = ?");
    parameters.push(scope);
  }
  if (session !== undefined) {
    // 候補窓を決める前の絞り込み。sessionId の無い記録（NULL）や別の型の値は一致しない。
    const match = sessionClause(session, "p.");
    conditions.push(match.clause);
    parameters.push(...match.parameters);
    if (session.source !== undefined) {
      // 種別は memories の metadata を rowid で引いて確かめる（セッションで絞られた候補だけが対象）。
      conditions.push("EXISTS (SELECT 1 FROM memories AS session_source WHERE session_source.rowid = p.memory_rowid AND json_extract(session_source.metadata_json, '$.sm_source') = ?)");
      parameters.push(session.source);
    }
  }
  if (indexOnly) conditions.push("p.recallable = 1");
  if (indexOnly && !manualContext) conditions.push("NOT (p.manual_only_marker = 1 AND EXISTS(SELECT 1 FROM memory_organization_versions WHERE memory_id=p.memory_id))");
  return { clause: conditions.length ? conditions.join(" AND ") : "1 = 1", parameters };
}

export type IndexPattern = { weight: number; pattern: string };

// indexQueryPatterns の JSON を、文ごとに個別の束縛値へ展開できる形に戻す。
// 重みは語長由来の小さな整数だけなので、SQL へ数値リテラルとして埋め込んでも注入にならない。
export function indexPatternList(json: string): IndexPattern[] {
  const patterns = JSON.parse(json) as IndexPattern[];
  for (const { weight, pattern } of patterns) {
    if (!Number.isSafeInteger(weight) || weight < 0 || typeof pattern !== "string") throw new Error("invalid index pattern");
  }
  return patterns;
}

// 一致した検索語の重みの合計。照合対象は外側の列を参照するだけで再計算しない。
export function indexWeightSql(haystack: string, patterns: IndexPattern[]): string {
  if (patterns.length === 0) return "0";
  return patterns.map(({ weight }) => `CASE WHEN ${haystack} GLOB ? THEN ${weight} ELSE 0 END`).join(" + ");
}

// 索引を持つ行は、いずれかの検索語が索引または分類に一致したときだけ優先する。
// 本文だけの大量一致が、索引や分類に一致する入口を候補上限から押し出さない。
// 旧実装の3値論理をそのまま保つ: 版が整数1以外と確定した行（index_v1=0）は常に優先し、
// memoryIndex.version が無い行（index_v1=NULL）は索引版の行と同じく検索語の一致で決まる。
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

// Vectorize の topK を占有しない行（登録済みで非表示判定も済んだ行）を D1 の候補から外す条件。
// scope・セッション指定、または非表示行のベクトルが残り得るときは、状態で絞らない。
export function semanticVectorStatusClause(scope: string | undefined, session: SessionFilter | undefined, hiddenVectorsPending: boolean): string {
  return scope || session !== undefined || hiddenVectorsPending ? "" : " AND vector_status IN ('pending','queued','failed','disabled')";
}

export type SemanticMatch = { id: string; score: number; metadata?: VectorizeVector["metadata"] };

// D1 から読んだ埋め込みを持つ行を、問い合わせベクトルとの余弦類似度で採点する。埋め込みが読めない行は除く。
export function scoreEmbeddedRows(vector: number[], rows: RankedMemoryRow[]): Map<string, RankedMemoryRow> {
  const byId = new Map<string, RankedMemoryRow>();
  for (const row of rows) {
    const embedding = parseEmbedding(row.embedding_json ?? null);
    if (!embedding) continue;
    byId.set(row.id, { ...row, semanticScore: cosineSimilarity(vector, embedding) });
  }
  return byId;
}

// Vectorize の一致を採点済みの行へ合わせ、類似度の高い順に上限まで返す。
// 索引の版が現行と違う一致は、行の現在の埋め込みで再採点する（埋め込みが無ければ捨てる）。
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
  // 任意。記録のメタデータ sessionId が完全一致するものだけに、候補窓を決める前から絞る（検索入口・全文・意味検索の全経路）。
  const validSessionId = (value: unknown): value is string => typeof value === "string" && value.trim().length > 0 && value.length <= 160;
  if (body.sessionId !== undefined && !validSessionId(body.sessionId)) {
    throw new HttpError(400, "sessionId must be a nonempty string of at most 160 characters");
  }
  // sessionIds は再開で ID が変わった同じ会話の ID 群。sessionId との併用は意味が二重になるため 400 にする（クライアントはどちらか一方だけを送る）。
  // 重複は除去する（順序は結果に影響しない）。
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
  // sessionUntil は sessionIds の ID ごとの時刻の上限（{ID: 時刻}）。フォーク・再開で引き継いだ旧 ID の、それより後の記録（親の並行作業）を除く。
  // 上限を知らない旧サーバーは無視するため、クライアントも同じ条件で絞る。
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
