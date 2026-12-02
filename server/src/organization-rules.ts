import { documentIndex } from './shared/memory-index.ts';
import { truncateUtf16 } from './shared/unicode-text.ts';

// organization.ts から取り出した、DB・時計を持たない規則。挙動は取り出し前と同じ。
export type ObjectValue = Record<string, unknown>;
export type CaptureVariant = {kind:'verified-single-part-v2';chronology:'turn-order-untrusted'};
export type RecallClass = 'excluded' | 'manual' | 'automatic';
export class Failure extends Error { constructor(readonly status: number, message: string) { super(message); } }
export const fail = (message: string): never => { throw new Failure(400, message); };
export const object = (value: unknown): ObjectValue => value !== null && typeof value === 'object' && !Array.isArray(value) ? value as ObjectValue : fail('Expected an object');
export const text = (value: unknown, max: number): string => typeof value === 'string' && value.trim().length > 0 && value.length <= max ? value : fail('Invalid text field');
export const list = (value: unknown, max: number): unknown[] => Array.isArray(value) && value.length <= max ? value : fail('Invalid array field');

export const nativeCaptureIdentity=(metadata:ObjectValue)=>typeof metadata.sessionId==='string' && metadata.sessionId!==''
  && Number.isInteger(metadata.turn) && Number.isInteger(metadata.part) && metadata.sm_consolidation!==true;

export function boundary(content: string, offset: number, size: number): number {
  let end = Math.min(content.length, offset + size);
  if (end < content.length && /[\uD800-\uDBFF]/u.test(content[end - 1]!) && /[\uDC00-\uDFFF]/u.test(content[end]!)) end--;
  return end;
}
export function canonical(value: unknown): string {
  if (Array.isArray(value)) return `[${value.map(canonical).join(',')}]`;
  if (value !== null && typeof value === 'object') return `{${Object.keys(value).sort().map(key => `${JSON.stringify(key)}:${canonical((value as ObjectValue)[key])}`).join(',')}}`;
  return JSON.stringify(value);
}
export const provenanceFields = ['sm_scope', 'sm_project_id', 'project'] as const;
export function provenance(metadata: ObjectValue): ObjectValue {
  return Object.fromEntries(provenanceFields.filter(key => typeof metadata[key] === 'string').map(key => [key, metadata[key]]));
}
export function recallClass(metadata: ObjectValue, content: string): RecallClass {
  const index = metadata.memoryIndex;
  if (index !== null && typeof index === 'object' && ((index as ObjectValue).recallable === false || (index as ObjectValue).recallable === 0)) return 'excluded';
  return documentIndex({ content, metadata }).recallable === true ? 'automatic' : 'manual';
}
export async function fingerprint(containerTag: string, metadata: ObjectValue, content: string, generated = false): Promise<string> {
  const tuple = [containerTag, ...provenanceFields.map(key => typeof metadata[key] === 'string' ? ['string', metadata[key]] : ['absent']), generated && metadata.sm_organization_manual_only === true ? 'manual' : recallClass(metadata, content)];
  return [...new Uint8Array(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(JSON.stringify(tuple))))].map(byte => byte.toString(16).padStart(2, '0')).join('');
}
export function projectedMetadata(metadata: ObjectValue): ObjectValue {
  const result: ObjectValue = {};
  for (const [key, maximum] of Object.entries({title: 200, type: 40, filepath: 2048, sessionId: 160, rootSessionId: 160, sm_scope: 160, sm_project_id: 160, project: 160, sourceTimestamp: 64, completedAt: 64})) {
    const value = metadata[key];
    if (typeof value === 'string' && value.length <= maximum) result[key] = value;
  }
  for (const key of ['turn', 'part', 'parts', 'captureVersion']) if (Number.isSafeInteger(metadata[key])) result[key] = metadata[key];
  if (Array.isArray(metadata.topics)) result.topics = metadata.topics.filter(value => typeof value === 'string' && value.length <= 80).slice(0, 8);
  return result;
}
export function evidenceDates(row:{created_at?:string;updated_at?:string},metadata:ObjectValue):ObjectValue {
  const normalized=(value:unknown):string|null=>typeof value==='string' && /^\d{4}-\d{2}-\d{2}T/u.test(value)
    && Number.isFinite(Date.parse(value)) ? new Date(value).toISOString():null;
  const index=metadata.memoryIndex!==null && typeof metadata.memoryIndex==='object' ? metadata.memoryIndex as ObjectValue:{};
  return {createdAt:normalized(row.created_at),updatedAt:normalized(row.updated_at),sourceTimestamp:normalized(metadata.sourceTimestamp),
    sourceUpdatedAt:normalized(metadata.sourceUpdatedAt),completedAt:normalized(metadata.completedAt),memoryIndexSourceUpdatedAt:normalized(index.sourceUpdatedAt)};
}
export function summaryIndex(title: string, content: string) {
  // Organization conclusions are authored documents, not capture prompts. Keep
  // meaningful headings and bullets instead of applying capture-only heuristics.
  const lines = content.split(/\r?\n/u).map(line => line
    .replace(/^\s{0,3}(?:#{1,6}\s*|>\s*|[-+*]\s+|\d+[.)]\s+)/u, '')
    .replace(/!?\[([^\]]*)\]\([^)]*\)/gu, '$1').replace(/[`*_~]/gu, '').trim())
    .filter(line => /[\p{L}\p{N}\p{Extended_Pictographic}]/u.test(line));
  if (!lines.length) fail('A summary must contain a displayable conclusion or reason');
  return { version: 1, title: truncateUtf16(title, 100), description: truncateUtf16(lines.join(' '), 180),
    sections: [...new Set(lines)].slice(0, 4).map(line => truncateUtf16(line, 60)), recallable: true,
    sourceKind: 'organization' };
}
export async function verifiedCaptureVariant(content:string, metadata:ObjectValue):Promise<CaptureVariant|undefined> {
  if(metadata.captureVersion!==2 || metadata.part!==1 || metadata.parts!==1
    || typeof metadata.sessionId!=='string' || !metadata.sessionId || !Number.isSafeInteger(metadata.turn) || Number(metadata.turn)<1
    || typeof metadata.captureKey!=='string' || typeof metadata.title!=='string')return;
  const prefix=`${metadata.sessionId}:${metadata.turn}:`;
  if(!metadata.captureKey.startsWith(prefix))return;
  const tail=metadata.captureKey.slice(prefix.length);
  if(!/^[0-9a-f]{64}:1:[0-9a-f]{16}$/u.test(tail) || tail.slice(67)!==tail.slice(0,16))return;
  const current=`# ${metadata.title}\n\n`;
  const historical=`${current}Session: ${metadata.sessionId}\nTurn: ${metadata.turn}\n\nPart: 1/1\n\n`;
  for(const wrapper of [historical,current])if(content.startsWith(wrapper)) {
    const hash=[...new Uint8Array(await crypto.subtle.digest('SHA-256',new TextEncoder().encode(content.slice(wrapper.length))))].map(b=>b.toString(16).padStart(2,'0')).join('');
    if(hash===tail.slice(0,64))return {kind:'verified-single-part-v2',chronology:'turn-order-untrusted'};
  }
}

// 走査位置は (created_at,id) のJSONをbase64urlにした不透明トークンとして返す。
// シェル引数で安全に渡せる文字だけを使い、内容はサーバー側で厳密に検証する。
export function encodeRangeCursor(position:[string,string]):string {
  const bytes=new TextEncoder().encode(JSON.stringify(position));
  let binary='';for(const byte of bytes)binary+=String.fromCharCode(byte);
  return btoa(binary).replaceAll('+','-').replaceAll('/','_').replace(/=+$/,'');
}
export function decodeRangeCursor(value:unknown):[string,string] {
  if(typeof value!=='string' || !value || value.length>1024 || !/^[A-Za-z0-9_-]+$/.test(value))fail('Invalid rangeCursor');
  try {
    const binary=atob((value as string).replaceAll('-','+').replaceAll('_','/'));
    const parsed=JSON.parse(new TextDecoder('utf-8',{fatal:true}).decode(Uint8Array.from(binary,char=>char.charCodeAt(0))));
    if(Array.isArray(parsed) && parsed.length===2 && parsed.every(part=>typeof part==='string' && part.length>0 && part.length<=128))return [parsed[0],parsed[1]];
  } catch {}
  return fail('Invalid rangeCursor');
}

// ---- prepare / commit / captureGroup から取り出した検証と判定 ----

// capture key の末尾2要素（part とハッシュ）を除いた、グループを識別する接頭辞。
export const capturePrefixOf=(key:string):string=>key.split(':').slice(0,-2).join(':');

export function prepareRequest(body: ObjectValue): {requested?: string[]; days?: number; rangeStart?: [string,string]} {
  if (Object.keys(body).some(key=>key!=='sourceIds' && key!=='days' && key!=='rangeCursor')) fail('Unknown prepare field');
  const requested=body.sourceIds===undefined?undefined:list(body.sourceIds,20).map(id=>text(id,64));
  if(requested && (!requested.length || new Set(requested).size!==requested.length))fail('Invalid sourceIds');
  // days は「直近N日に作成された記憶だけ」を対象にする手動実行用の範囲指定。
  // sourceIds の対象指定は延期・再試行待ちを迂回するため、併用を拒否する。
  const days=body.days===undefined?undefined:body.days;
  if(days!==undefined && (typeof days!=='number' || !Number.isInteger(days) || days<1 || days>3650))fail('Invalid days');
  if(days!==undefined && requested)fail('days cannot be combined with sourceIds');
  // rangeCursor は日数指定の走査位置を表す不透明トークン。日数指定なしでは受け付けない。
  if(body.rangeCursor!==undefined && days===undefined)fail('rangeCursor requires days');
  const rangeStart=body.rangeCursor===undefined?undefined:decodeRangeCursor(body.rangeCursor);
  return {requested,days:days as number|undefined,rangeStart};
}

// captureGroup の入口検査。グループの識別子（接頭辞）を返し、未対応・不一致は 409 で拒否する。
export function captureGroupPrefix(metadata: ObjectValue): string {
  const key = typeof metadata.captureKey === 'string' ? metadata.captureKey : '';
  const prefix = capturePrefixOf(key);
  if (!prefix || prefix.length>1024 || typeof metadata.sessionId!=='string' || metadata.sessionId.length>160
    || !Number.isSafeInteger(metadata.turn) || !Number.isSafeInteger(metadata.parts) || Number(metadata.parts)<2 || Number(metadata.parts)>10000) {
    throw new Failure(409, 'Capture identity is unsupported; keep this source visible');
  }
  const identityStart=`${metadata.sessionId}:${metadata.turn}:`;
  if(!prefix.startsWith(identityStart) || !prefix.slice(identityStart.length) || prefix.slice(identityStart.length).includes(':')
    || key.split(':').at(-2)!==String(metadata.part) || !key.split(':').at(-1)) {
    throw new Failure(409,'Capture identity disagrees with its session, turn or part; keep this source visible');
  }
  return prefix;
}

// 発見中に見つけた同じ prefix の部品が、グループの期待と食い違うか。
export function capturePartDisagrees(metadata: ObjectValue, captureKey: string, expectedParts: number): boolean {
  return metadata.parts!==expectedParts || !Number.isInteger(metadata.part) || Number(metadata.part)<1 || Number(metadata.part)>expectedParts
    || captureKey.split(':').at(-2)!==String(metadata.part) || !captureKey.split(':').at(-1);
}

// 通常の（グループ化されない）読み取りで、複数部品の capture が続きを持つか。
export function captureContinuation(metadata: ObjectValue): {capture?: {prefix: string; parts: number}; completeCapture: boolean} {
  if (!nativeCaptureIdentity(metadata) || !(Number(metadata.parts) > 1)) return {completeCapture: true};
  const prefix = capturePrefixOf(typeof metadata.captureKey === 'string' ? metadata.captureKey : '');
  if (!prefix || prefix.length > 1024 || !Number.isInteger(metadata.parts) || Number(metadata.parts) > 10000) return {completeCapture: false};
  // Group continuation must read every part before publication.
  return {capture: {prefix, parts: Number(metadata.parts)}, completeCapture: false};
}

export type DeferFacts = {unsafe: boolean; ambiguous: boolean; checkpointConflict: boolean; coarseConflict: boolean; verified: boolean;
  enrichmentOn: boolean; hasEmbedding: boolean; recall: RecallClass};
export function sourceDeferReason(facts: DeferFacts): string | undefined {
  if (facts.unsafe) return 'Capture identity exceeds the safe numeric range';
  if (facts.ambiguous || facts.checkpointConflict) return 'Duplicate or conflicting capture identity';
  if (facts.coarseConflict && !facts.verified) return 'capture-hash-unverifiable';
  if (facts.enrichmentOn && facts.hasEmbedding && facts.recall === 'excluded') return 'Source embedding requires a summary excluded from enrichment';
  return undefined;
}

// 応答が1MiBに達する間、候補→余分な source の順に末尾から削る（配列を直接変更する）。
export function trimToByteBound(response: object, candidates: unknown[], sources: unknown[]): void {
  while (new TextEncoder().encode(JSON.stringify(response)).byteLength >= 1024 * 1024) {
    if (candidates.length) candidates.pop();
    else if (sources.length > 1) sources.pop();
    else throw new Failure(413, 'Prepared organization response exceeds its safe byte bound');
  }
}

// 検索語が topics か「題名+本文」に含まれるか。語が空なら常に一致する。
export function summaryMatches(query: string, metadata: ObjectValue, content: string): boolean {
  if (!query) return true;
  const needle = query.normalize('NFKC').toLowerCase();
  const topics = (metadata.topics as {toString(): string} | null | undefined)?.toString().normalize('NFKC').toLowerCase();
  return !!topics?.includes(needle) || `${metadata.title ?? ''}\n${content}`.normalize('NFKC').toLowerCase().includes(needle);
}

// commit の group 継続（partial / deferred）の検証。status と memo を返す。
export function groupProgress(phase: string, body: ObjectValue): {status: string; memo: string} {
  if(phase==='active')fail('A completed capture group cannot accept continuation or deferred progress');
  const progress=object(body.groupProgress);
  const status=text(progress.status,16);
  if(status!=='partial' && status!=='deferred') fail('Group continuation requires partial or deferred status');
  if(phase==='deferred' && status!=='deferred') fail('A deferred capture group requires deferred status');
  if(phase==='ready' && status!=='deferred') fail('A ready capture group requires publication or deferred status');
  const memo=progress.memo===undefined?'':text(progress.memo,4000);
  if(phase==='reading' && status==='partial' && !memo) fail('Group continuation requires a private memo');
  if(list(body.summaries,8).length || list(body.coverage,20).length) fail('Group continuation cannot publish summaries or coverage');
  return {status,memo};
}

// 要約の topic の正規化と検証。
export function summaryTopic(value: unknown): string {
  const topic = text(value, 80).normalize('NFKC').trim().replace(/\s+/gu, ' ');
  if (!topic || topic.length > 80 || /[\u0000-\u001f\u007f]/u.test(topic) || topic.toLowerCase() === '__unclassified__') fail('Invalid summary topic');
  return topic;
}

// organization の要求本文を最大128000バイトまで読み、JSONオブジェクトとして返す。
export async function readOrganizationBody(request: Request): Promise<ObjectValue> {
  const reader = request.body?.getReader();
  const chunks: Uint8Array[] = [];
  let size = 0;
  if (reader) try {
    for (;;) {
      const chunk = await reader.read();
      if (chunk.done) break;
      size += chunk.value.byteLength;
      if (size > 128000) { await reader.cancel(); throw new Failure(413, 'Organization input is too large'); }
      chunks.push(chunk.value);
    }
  } finally { reader.releaseLock(); }
  const bytes = new Uint8Array(size);
  let offset = 0;
  for (const chunk of chunks) { bytes.set(chunk, offset); offset += chunk.byteLength; }
  const raw = new TextDecoder('utf-8', { fatal: true }).decode(bytes);
  try { return object(JSON.parse(raw)); } catch { return fail('Invalid organization JSON'); }
}
