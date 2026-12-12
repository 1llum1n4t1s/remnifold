// 手動整理の「直近N日分」指定(prepare days)の契約を、移行済みSQLiteと実Workerで確認する。
// 範囲外の除外、全体カーソル/公平性レーンの不変、延期済みの再出現防止、要約の再選択防止、
// 分割キャプチャの範囲跨ぎ、入力検証、従来の {} prepare の互換性を対象にする。
import test,{assert} from './support/test.mjs';
import {fixture} from './worker-fixture.mjs';

const cursorState=f=>({
  global:f.db.prepare('SELECT last_id,next_lane FROM memory_organization_cursor WHERE singleton=1').get(),
  lanes:f.db.prepare('SELECT kind,last_id FROM memory_organization_lane_cursors ORDER BY kind').all(),
});

// 直近の記録2件と30日前の記録1件。直近の1件を完了、もう1件を延期として公開する。
async function recentWindow(f) {
  const save=async(content,metadata={})=>{const r=await f.api('/v3/documents',{containerTag:'memories',content,metadata});assert.equal(r.status,201);await f.drain();return r.body.id;};
  const recent=await save('Recent decision and its reasons.');
  const deferred=await save('Recent ambiguous decision.');
  const old=await save('Old decision and its reasons.');
  f.db.prepare("UPDATE memories SET created_at=strftime('%Y-%m-%dT%H:%M:%fZ','now','-30 days') WHERE id=?").run(old);
  const before=cursorState(f);
  const first=await f.api('/v4/organize/prepare',{days:7});
  assert.equal(first.status,200,JSON.stringify(first.body));
  return {recent,deferred,old,before,first};
}
async function committedRecent(f) {
  const state=await recentWindow(f);
  const source=state.first.body.sources.find(item=>item.id===state.recent);
  const later=state.first.body.sources.find(item=>item.id===state.deferred);
  const committed=await f.api('/v4/organize/commit',{batchId:state.first.body.batchId,
    summaries:[{ref:'s',title:'Recent conclusion',topic:'Evidence',content:'The recent decision follows from its stated reasons.',sources:[state.recent]}],
    coverage:[{id:source.id,revision:source.revision,status:'complete',summaries:['s']},
      {id:later.id,revision:later.revision,status:'deferred',summaries:[],memo:'Evidence is ambiguous; retry later.'}]});
  assert.equal(committed.status,200,JSON.stringify(committed.body));
  return state;
}
const withFixture=(name,run)=>test(name,async()=>{const f=fixture();try{await run(f);}finally{await f.drain();}});

withFixture('organization days: the created_at index serves the range query',async f=>{
  const plan=f.db.prepare("EXPLAIN QUERY PLAN SELECT id FROM memories WHERE created_at>=strftime('%Y-%m-%dT%H:%M:%fZ','now',?)").all('-7 days');
  assert.ok(plan.some(row=>String(row.detail).includes('idx_memories_created')),JSON.stringify(plan));
});
withFixture('organization days: the first prepare selects only the recent eligible records',async f=>{
  const {first,recent,deferred}=await recentWindow(f);
  assert.deepEqual(first.body.sources.map(source=>source.id).sort(),[recent,deferred].sort());
});
withFixture('organization days: the first prepare leaves the global discovery state unchanged',async f=>{
  const {before}=await recentWindow(f);
  assert.deepEqual(cursorState(f),before);
});
// 完了済み原本・新しい要約・延期中の記録は、同じ実行の次の prepare に出ない。
withFixture('organization days: the next prepare after commit returns no sources, no group and an exhausted range',async f=>{
  await committedRecent(f);
  const second=await f.api('/v4/organize/prepare',{days:7});
  assert.deepEqual({status:second.status,sources:second.body.sources,group:second.body.group,range:second.body.range},{status:200,sources:[],group:undefined,range:{cursor:null,exhausted:true}});
});
withFixture('organization days: the next prepare after commit leaves the global discovery state unchanged',async f=>{
  const {before}=await committedRecent(f);
  await f.api('/v4/organize/prepare',{days:7});
  assert.deepEqual(cursorState(f),before);
});
// 範囲を広げると古い記録だけが対象になる。
withFixture('organization days: widening to 60 days selects only the old record',async f=>{
  const {old}=await committedRecent(f);
  const wide=await f.api('/v4/organize/prepare',{days:60});
  assert.deepEqual({status:wide.status,ids:wide.body.sources.map(item=>item.id)},{status:200,ids:[old]});
});
withFixture('organization days: widening to 60 days leaves the global discovery state unchanged',async f=>{
  const {before}=await committedRecent(f);
  await f.api('/v4/organize/prepare',{days:60});
  assert.deepEqual(cursorState(f),before);
});
// 従来の {} prepare は全体カーソルを従来どおり進める。
withFixture('organization days: a plain {} prepare still advances the global discovery state',async f=>{
  const {before}=await committedRecent(f);
  f.db.prepare('DELETE FROM memory_organization_leases').run();
  const plain=await f.api('/v4/organize/prepare',{});
  assert.deepEqual({status:plain.status,moved:JSON.stringify(cursorState(f))!==JSON.stringify(before)},{status:200,moved:true});
});

test('organization days: bounded range windows reach work behind thousands of ineligible rows',{timeout:90000},async()=>{
  const f=fixture();
  try {
    // 範囲内に適格でない行を大量に置き、その後ろにある1件へ有界な走査で到達できることを確認する。
    // 先に通常保存で 'memories' コンテナを作り、一括挿入の外部キーを満たす。
    const anchor=await f.api('/v3/documents',{containerTag:'memories',content:'Container anchor.',metadata:{}});
    assert.equal(anchor.status,201);await f.drain();
    f.db.prepare("UPDATE memories SET is_forgotten=1 WHERE id=?").run(anchor.body.id);
    f.db.exec(`WITH RECURSIVE n(i) AS(VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<6000)
      INSERT INTO memories(id,custom_id,container_tag,content,metadata_json,is_forgotten,created_at,updated_at)
      SELECT printf('r-%05d',i),printf('r-%05d',i),'memories','Forgotten row','{}',1,
        strftime('%Y-%m-%dT%H:%M:%fZ','now','-1 days'),strftime('%Y-%m-%dT%H:%M:%fZ','now','-1 days') FROM n;`);
    const saved=await f.api('/v3/documents',{containerTag:'memories',content:'Newest decision and its reasons.',metadata:{}});
    assert.equal(saved.status,201);await f.drain();
    const before=cursorState(f);
    let windows=0;f.DB.hooks.all=sql=>{if(sql.includes('ORDER BY created_at,id LIMIT 512'))windows++;};
    let cursor;let found;const calls=[];
    for(let call=0;call<5 && !found;call++) {
      windows=0;
      const prepared=await f.api('/v4/organize/prepare',{days:7,...(cursor?{rangeCursor:cursor}:{})});
      assert.equal(prepared.status,200,JSON.stringify(prepared.body));
      calls.push(windows);
      assert.ok(windows<=8,`window scans per prepare: ${windows}`);
      if(prepared.body.sources.length)found=prepared.body;
      else {assert.equal(prepared.body.range.exhausted,false);cursor=prepared.body.range.cursor;assert.match(cursor,/^[A-Za-z0-9_-]+$/);}
    }
    assert.ok(found,JSON.stringify(calls));
    assert.deepEqual(found.sources.map(source=>source.id),[saved.body.id]);
    assert.ok(calls.length>=2,'the first call stops at its window bound');
    assert.deepEqual(cursorState(f),before);

    // 完了後、同じカーソルから範囲の終端まで有界に進んで exhausted を返す。
    const source=found.sources[0];
    const committed=await f.api('/v4/organize/commit',{batchId:found.batchId,
      summaries:[{ref:'s',title:'Newest conclusion',topic:'Evidence',content:'The newest decision follows from its reasons.',sources:[source.id]}],
      coverage:[{id:source.id,revision:source.revision,status:'complete',summaries:['s']}]});
    assert.equal(committed.status,200,JSON.stringify(committed.body));
    const done=await f.api('/v4/organize/prepare',{days:7,rangeCursor:found.range.cursor??undefined});
    assert.equal(done.status,200,JSON.stringify(done.body));
    assert.deepEqual(done.body.sources,[]);
    assert.deepEqual(done.body.range,{cursor:null,exhausted:true});

    for(const body of [{rangeCursor:cursor},{days:7,rangeCursor:'not valid!'},{days:7,rangeCursor:'e30'},{days:7,rangeCursor:''}]) {
      const rejected=await f.api('/v4/organize/prepare',body);
      assert.equal(rejected.status,400,JSON.stringify(body));
    }
  } finally {f.DB.hooks.all=undefined;await f.drain();}
});

async function multipartWithOldPart(f) {
  const save=async(content,metadata={})=>{const r=await f.api('/v3/documents',{containerTag:'memories',content,metadata});assert.equal(r.status,201);await f.drain();return r.body.id;};
  const parts=[];
  for(let part=1;part<=2;part++)parts.push(await save(`Capture conclusion part ${part}.`,{sessionId:'days',turn:1,part,parts:2,captureKey:`days:1:body:${part}:hash`}));
  f.db.prepare("UPDATE memories SET created_at=strftime('%Y-%m-%dT%H:%M:%fZ','now','-30 days') WHERE id=?").run(parts[0]);
  const prepared=await f.api('/v4/organize/prepare',{days:7});
  assert.equal(prepared.status,200,JSON.stringify(prepared.body));
  return {parts,prepared};
}
withFixture('organization days: a multipart capture with one in-range part is prepared as a group',async f=>{
  assert.ok((await multipartWithOldPart(f)).prepared.body.group);
});
withFixture('organization days: the multipart group prepares at least one source',async f=>{
  assert.ok((await multipartWithOldPart(f)).prepared.body.sources.length>=1);
});
withFixture('organization days: every multipart source belongs to the capture',async f=>{
  const {parts,prepared}=await multipartWithOldPart(f);
  assert.ok(prepared.body.sources.every(source=>parts.includes(source.id)));
});

for(const body of [{days:0},{days:1.5},{days:'7'},{days:3651},{days:-1},{days:null},{days:7,sourceIds:['any']}]) {
  withFixture(`organization days: rejects ${JSON.stringify(body)} with 400`,async f=>{
    const saved=await f.api('/v3/documents',{containerTag:'memories',content:'Recent decision.',metadata:{}});await f.drain();
    const request=body.sourceIds?{...body,sourceIds:[saved.body.id]}:body;
    assert.equal((await f.api('/v4/organize/prepare',request)).status,400,JSON.stringify(body));
  });
}
withFixture('organization days: rejected ranges take no lease',async f=>{
  const saved=await f.api('/v3/documents',{containerTag:'memories',content:'Recent decision.',metadata:{}});await f.drain();
  for(const body of [{days:0},{days:1.5},{days:'7'},{days:3651},{days:-1},{days:null},{days:7,sourceIds:[saved.body.id]}])await f.api('/v4/organize/prepare',body);
  assert.equal(f.db.prepare('SELECT COUNT(*) n FROM memory_organization_leases').get().n,0);
});
