import test, {assert} from './support/test.mjs';
import {fixture} from './worker-fixture.mjs';

const old = new Date(Date.now() - 4 * 24 * 60 * 60 * 1000).toISOString();
const recent = () => new Date().toISOString();

async function saveMemories(f, count, { containerTag, projectId }) {
  f.env.AI_ENRICHMENT_MODE = 'off';
  for (let i = 0; i < count; i++) {
    const saved = await f.api('/v3/documents', { containerTag, customId: `${containerTag}-${projectId ?? 'none'}-${i}`, content: `Verified due source ${i}`,
      metadata: projectId ? { sm_project_id: projectId } : {} });
    assert.equal(saved.status, 201, JSON.stringify(saved.body));
  }
  await f.drain();
  f.env.AI_ENRICHMENT_MODE = 'on';
}

function projectRow(f, { projectKey, containerTag }, { backfill, lastSuccessAt = null }) {
  f.db.prepare(`INSERT INTO memory_consolidation_projects (project_key, source_container_tag, initial_backfill_completed, last_success_at, created_at, updated_at)
    VALUES (?, ?, ?, ?, ?, ?)`).run(projectKey, containerTag, backfill, lastSuccessAt, old, old);
}

const scenarios = [
  { name: 'recent backfilled project is not due', due: false, count: 2, project: { backfill: 1, lastSuccessAt: recent } },
  { name: 'missing project row without count or age is not due', due: false, count: 2 },
  { name: 'unfinished initial backfill is due', due: true, count: 2, project: { backfill: 0 } },
  { name: 'last success older than three days is due', due: true, count: 2, project: { backfill: 1, lastSuccessAt: () => old } },
  { name: 'twenty unconsolidated memories are due', due: true, count: 20, project: { backfill: 1, lastSuccessAt: recent } },
  { name: 'oldest unconsolidated memory older than three days is due without a previous success', due: true, count: 2, project: { backfill: 1 }, aged: true },
];

for (const legacy of [false, true]) for (const scenario of scenarios) {
  test(`manual consolidation due check: ${scenario.name} (${legacy ? 'container' : 'project'} key)`, async () => {
    const f = fixture();
    try {
      const containerTag = legacy ? 'due-space' : 'due-shared';
      const projectId = legacy ? undefined : 'due-project';
      const scope = { containerTag, projectId, projectKey: legacy ? `container:${containerTag}` : `project:${projectId}` };
      await saveMemories(f, scenario.count, scope);
      if (scenario.aged) f.db.prepare('UPDATE memories SET created_at = ?').run(old);
      if (scenario.project) projectRow(f, scope, { backfill: scenario.project.backfill, lastSuccessAt: scenario.project.lastSuccessAt?.() ?? null });
      const response = await f.api('/v4/consolidate', { projectId: legacy ? containerTag : projectId });
      assert.ok(response.status < 300, JSON.stringify(response.body));
      if (scenario.due) assert.notEqual(response.body.status, 'not_due', JSON.stringify(response.body));
      else assert.equal(response.body.status, 'not_due', JSON.stringify(response.body));
    } finally { await f.drain(); }
  });
}
