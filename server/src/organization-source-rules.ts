export type Kind = 'summary' | 'checkpoint';
export type Phase = 'direct' | 'group' | 'checkpoint';
export type Position = { phase: Phase; group: string; after: string };
export type Member = { id: string; source_revision: string; part?: number; read_offset?: number; total?: number | null };
export type Row = { id: string; containerTag: string; createdAt: string; updatedAt: string; revision: string; forgotten: number; generated: number; checkpoint: number; filepath: string | null; filepathTruncated: number };
export type Source = { id: string; containerTag: string; createdAt: string; updatedAt: string; sourceKind: 'document' | 'checkpoint' | 'capturePart'; groupId?: string; part?: number; filepath?: string; filepathTruncated?: true };

export type CursorResult = { position: Position } | { rejection: 'invalid' | 'restart' };

export function parseSourceCursor(cursor: string, documentId: string, kind: Kind, rootId: string, revision: string): CursorResult {
  if (cursor.length > 2048) return { rejection: 'invalid' };
  try {
    const value: unknown = JSON.parse(decodeURIComponent(cursor));
    if (!Array.isArray(value) || value.length !== 8 || value[0] !== 2 || value.slice(1).some(item => typeof item !== 'string')) return { rejection: 'invalid' };
    if (value[1] !== documentId || value[2] !== kind || value[3] !== rootId || value[4] !== revision) return { rejection: 'restart' };
    const [, , , , , phase, group, after] = value as [number,string,string,string,string,string,string,string];
    if (!['direct','group','checkpoint'].includes(phase) || group.length > 64 || after.length > 64) return { rejection: 'invalid' };
    if (kind === 'checkpoint' ? phase !== 'checkpoint' || group !== '' : phase === 'checkpoint') return { rejection: 'invalid' };
    if (phase === 'group' ? !group || !/^\d{1,5}$/.test(after) || Number(after) > 10000 : group !== '' || !after) return { rejection: 'invalid' };
    return { position: { phase: phase as Phase, group, after } };
  } catch { return { rejection: 'invalid' }; }
}

export function memberStale(row: Row, member: Member, phase: Phase): boolean {
  return row.revision !== member.source_revision || phase === 'group' && (member.total === null || member.total === undefined || member.read_offset! < member.total);
}

export function sourceEntry(row: Row, member: Member, position: Position): Source {
  const source: Source = { id: row.id, containerTag: row.containerTag, createdAt: row.createdAt, updatedAt: row.updatedAt,
    sourceKind: position.phase === 'group' ? 'capturePart' : row.checkpoint ? 'checkpoint' : 'document' };
  if (position.phase === 'group') { source.groupId = position.group; source.part = member.part!; }
  if (row.filepathTruncated || typeof row.filepath === 'string' && row.filepath.length > 4096) source.filepathTruncated = true;
  else if (typeof row.filepath === 'string' && row.filepath.trim()) source.filepath = row.filepath;
  return source;
}

export function nextSourceCursor(documentId: string, kind: Kind, rootId: string, revision: string, position: Position): string {
  return encodeURIComponent(JSON.stringify([2, documentId, kind, rootId, revision, position.phase, position.group, position.after]));
}
