import { assert } from "./support/test.mjs";
import { migrations, applyMigrations } from "./support/migrations.mjs";
import { DatabaseSync } from "./support/sqlite.mjs";
import test from "./support/test.mjs";
import { authorizeMcp, oauthChallenge, routeOAuth } from "../src/mcp-oauth.ts";
import worker from "../src/index.ts";

function fixture() {
  const db = new DatabaseSync(":memory:");
  db.exec("PRAGMA foreign_keys = ON");
  applyMigrations(db);  function prepare(sql, values = []) {
    return {
      bind: (...args) => prepare(sql, args),
      first: async () => db.prepare(sql).get(...values) ?? null,
      all: async () => ({ results: db.prepare(sql).all(...values) }),
      run: async () => ({ meta: { changes: Number(db.prepare(sql).run(...values).changes) } }),
      execute: () => /^\s*(SELECT|WITH|PRAGMA)\b/iu.test(sql)
        ? { results: db.prepare(sql).all(...values), meta: { changes: 0 } }
        : { results: [], meta: { changes: Number(db.prepare(sql).run(...values).changes) } },
    };
  }
  const env = { MEMORY_API_KEY: "owner-secret", AI_ENRICHMENT_MODE: "off", DB: { prepare, batch: async (ops) => {
    return db.transaction(() => ops.map(op => op.execute()));
  } } };
  const request = (path, options) => worker.fetch(new Request(`https://memory.example${path}`, options), env, { waitUntil() {} });
  const post = (path, values, extra = {}) => request(path, { method: "POST", headers: { "content-type": "application/x-www-form-urlencoded", ...extra }, body: new URLSearchParams(values) });
  return { db, env, request, post };
}
async function register(f, redirects = ["https://client.example/callback"]) {
  const response = await f.request("/oauth/register", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ client_name: "<client>", redirect_uris: redirects, token_endpoint_auth_method: "none" }) });
  assert.equal(response.status, 201); return response.json();
}
async function authorization(f, client, options = {}) {
  const verifier = "v".repeat(43);
  const challenge = btoa(String.fromCharCode(...new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(verifier))))).replaceAll("+", "-").replaceAll("/", "_").replace(/=+$/, "");
  const params = new URLSearchParams({ client_id: client.client_id, redirect_uri: client.redirect_uris[0], response_type: "code", code_challenge_method: "S256", code_challenge: challenge, resource: "https://memory.example/mcp", state: options.state ?? "test-state" });
  const response = await f.request(`/oauth/authorize?${params}`);
  assert.equal(response.status, 200);
  assert.equal(response.headers.get("referrer-policy"), "same-origin", "Browser form POST must retain its Origin without leaking the authorization URL cross-origin");
  assert.equal(response.headers.get("content-security-policy"), "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'");
  const html = await response.text();
  assert.match(html, /&lt;client&gt;/); assert.doesNotMatch(html, /owner-secret/);
  const session = /name="session" value="([^"]+)"/.exec(html)[1];
  const cookie = response.headers.get("set-cookie").split(";")[0];
  const consent = await f.post("/oauth/authorize", { session, key: options.key ?? "owner-secret", decision: options.decision ?? "allow" }, { origin: options.origin ?? "https://memory.example", cookie });
  return { consent, verifier, cookie, session };
}
async function completionTarget(response) {
  assert.equal(response.status, 200);
  assert.equal(response.headers.get("location"), null);
  assert.equal(response.headers.get("referrer-policy"), "no-referrer");
  assert.equal(response.headers.get("cache-control"), "no-store");
  assert.match(response.headers.get("set-cookie"), /mcp_oauth_csrf=;.*Max-Age=0/);
  assert.equal(response.headers.get("content-security-policy"), "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'");
  const body = await response.clone().text();
  const decode = value => value.replace(/&(amp|quot|#39|lt|gt);/g, (_, entity) => ({ amp: "&", quot: '"', "#39": "'", lt: "<", gt: ">" })[entity]);
  const meta = /<meta http-equiv="refresh" content="0; url=([^"]+)">/.exec(body);
  const anchor = /<a href="([^"]+)" rel="noreferrer">/.exec(body);
  assert.ok(meta && anchor);
  assert.ok(body.indexOf(meta[0]) < body.indexOf("</head>"));
  assert.equal(decode(meta[1]), decode(anchor[1]));
  assert.doesNotMatch(body, /<(?:script|img|iframe|form)\b|\bonerror=|owner-secret/i);
  return new URL(decode(meta[1]));
}
function exchange(f, client, code, verifier, extra = {}) {
  return f.post("/oauth/token", { grant_type: "authorization_code", client_id: client.client_id, redirect_uri: client.redirect_uris[0], code, code_verifier: verifier, ...extra });
}

test("OAuth query and form validation retain decoded duplicate and field length boundaries", async () => {
  const f = fixture();
  try {
    const client = await register(f);
    const query = new URLSearchParams({ client_id: client.client_id, redirect_uri: client.redirect_uris[0], response_type: "code", code_challenge_method: "S256", code_challenge: "c".repeat(43) });
    const fields = new URLSearchParams({ client_id: client.client_id });
    const many = new URLSearchParams(Array.from({ length: 500 }, (_, i) => [`extra${i}`, ""])).toString();
    const cases = [
      ["extra=&other=", true],
      [many, true],
      [`${"k".repeat(100)}=${"v".repeat(4096)}`, true],
      [`${"k".repeat(101)}=v`, false],
      [`extra=${"v".repeat(4097)}`, false],
      ["extra=first&extra=second", false],
      ["extra=first&%65xtra=second", false],
      ["a+b=first&a%20b=second", false],
      ["%E8%A8%98%E6%86%B6=first&記憶=second", false],
      ["=first&=second", false],
    ];
    for (const [extra, valid] of cases) {
      const get = await f.request(`/oauth/authorize?${query}&${extra}`);
      assert.equal(get.status, valid ? 200 : 400, `query: ${extra.slice(0, 60)}`);
      if (!valid) assert.deepEqual(await get.json(), { error: "invalid_request" });
      const post = await f.request("/oauth/revoke", { method: "POST", headers: { "content-type": "application/x-www-form-urlencoded" }, body: `${fields}&${extra}` });
      assert.equal(post.status, valid ? 200 : 400, `form: ${extra.slice(0, 60)}`);
      if (!valid) assert.deepEqual(await post.json(), { error: "invalid_request" });
    }
    assert.equal(f.db.prepare("SELECT count(*) AS n FROM mcp_oauth_codes").get().n, 0);
  } finally { f.db.close(); }
});

test("database failures emit fixed diagnostics without exposing credentials", async () => {
  const f = fixture(), client = await register(f);
  const logs = [], original = console.error;
  console.error = (entry) => logs.push(JSON.parse(entry));
  try {
    const invalid = await exchange(f, client, "missing-code", "v".repeat(43));
    assert.equal(invalid.status, 400); assert.equal((await invalid.json()).error, "invalid_grant"); assert.deepEqual(logs, []);
    f.env.DB.prepare = () => { throw new Error("private-db-exception owner-secret query-secret body-secret token-secret"); };
    const token = "a".repeat(43);
    const denied = await f.request("/mcp?query-secret", { method: "POST", headers: { authorization: `Bearer ${token}`, "content-type": "application/json" }, body: "body-secret" });
    assert.equal(denied.status, 401);
    assert.deepEqual(logs.splice(0), [{ event: "mcp_oauth_failed", operation: "authorize_mcp" }]);
    const unavailable = await f.request("/oauth/register?query-secret", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ client_name: "body-secret", redirect_uris: ["https://client.example/callback"] }) });
    assert.equal(unavailable.status, 503); assert.equal((await unavailable.json()).error, "temporarily_unavailable");
    assert.deepEqual(logs.splice(0), [{ event: "mcp_oauth_failed", endpoint: "/oauth/register" }]);
  } finally { console.error = original; f.db.close(); }
});

test('OAuth MCP follows a discovered summary through checkpoint pages to the original document', async () => {
  const f = fixture();
  try {
    const client = await register(f);
    const { consent, verifier } = await authorization(f, client);
    const code = (await completionTarget(consent)).searchParams.get('code');
    const tokens = await (await exchange(f, client, code, verifier)).json();
    const call = async (name, args) => {
      const response = await f.request('/mcp', { method: 'POST', headers: { Authorization: `Bearer ${tokens.access_token}`, 'Content-Type': 'application/json', Accept: 'application/json, text/event-stream' }, body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } }) });
      assert.equal(response.status, 200);
      const { result } = await response.json(); assert.equal(result.isError, undefined, JSON.stringify(result)); return result.structuredContent;
    };
    const ids = [];
    for (let n = 0; n < 9; n++) ids.push((await call('add_memory', { content: n < 7 ? `OAuthJourney original evidence ${n}` : n === 7 ? 'OAuthJourney historical checkpoint' : 'OAuthJourney final conclusion' })).id);
    f.db.prepare("INSERT INTO memory_consolidation_projects(project_key,source_container_tag,created_at,updated_at) VALUES ('oauth-journey','memories','now','now')").run();
    f.db.prepare("INSERT INTO memory_consolidations VALUES ('oauth-journey','oauth-journey',?,1,'active','now','now')").run(ids[7]);
    f.db.prepare("INSERT INTO memory_consolidation_sources SELECT 'oauth-journey',id,COALESCE(topic_revision,updated_at) FROM memories WHERE id IN(SELECT value FROM json_each(?))").run(JSON.stringify(ids.slice(0,7)));
    f.db.prepare("INSERT INTO memory_organization_summaries VALUES ('oauth-journey',?,'r1','active','now')").run(ids[8]);
    f.db.prepare("INSERT INTO memory_organization_versions VALUES (?,'oauth-journey')").run(ids[8]);
    f.db.prepare("INSERT INTO memory_organization_dependencies SELECT 'oauth-journey',id,COALESCE(topic_revision,updated_at) FROM memories WHERE id=?").run(ids[7]);
    const summary = (await call('search_memory', { query: 'OAuthJourney final conclusion' })).results.find(row => row.id === ids[8]);
    assert.ok(summary);
    const source = (await call('getDocument', { documentId: summary.id })).organizationSources.sources[0];
    assert.equal(source.id, ids[7]); assert.equal(source.sourceKind, 'checkpoint');
    const first = (await call('getDocument', { documentId: source.id })).organizationSources;
    assert.equal(first.sources.length, 5); assert.equal(first.hasMore, true);
    const continuation = await call('getDocument', { documentId: source.id, sourceCursor: first.nextCursor });
    assert.deepEqual(Object.keys(continuation), ['organizationSources']);
    const second = continuation.organizationSources;
    assert.equal(second.sources.length, 2); assert.equal(second.hasMore, false);
    assert.equal(second.sources[0].sourceKind, 'document');
    assert.match((await call('getDocument', { documentId: second.sources[0].id })).content, /OAuthJourney original evidence/);
    const denied = await f.request('/v4/organize/sources', { method: 'POST', headers: { Authorization: `Bearer ${tokens.access_token}`, 'Content-Type': 'application/json' }, body: JSON.stringify({ documentId: source.id }) });
    assert.equal(denied.status, 401);
  } finally { f.db.close(); }
});

test("an owner key stored with surrounding whitespace works for consent, MCP saves, and the API", async () => {
  const f = fixture();
  try {
    f.env.MEMORY_API_KEY = " owner-secret\n";
    const { tokens } = await issued(f);
    const response = await f.request("/mcp", { method: "POST", headers: { Authorization: `Bearer ${tokens.access_token}`, "Content-Type": "application/json", Accept: "application/json, text/event-stream" }, body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "add_memory", arguments: { content: "Trimmed key decision" } } }) });
    const { result } = await response.json();
    assert.equal(result.isError, undefined, JSON.stringify(result));
    assert.equal((await f.request("/v3/session", { headers: { Authorization: "Bearer owner-secret" } })).status, 200);
  } finally { f.db.close(); }
});

test("discovery, consent, PKCE, rotation, replay, revocation, and owner key rotation", async () => {
  const f = fixture(), client = await register(f);
  assert.equal((await (await f.request("/.well-known/oauth-protected-resource/mcp")).json()).resource, "https://memory.example/mcp");
  assert.match(oauthChallenge(new Request("https://memory.example/mcp")).headers.get("www-authenticate"), /oauth-protected-resource\/mcp/);
  const { consent, verifier } = await authorization(f, client);
  const location = await completionTarget(consent);
  assert.equal(location.searchParams.get("state"), "test-state");
  const code = location.searchParams.get("code");
  assert.equal((await exchange(f, client, code, "w".repeat(43))).status, 400);
  assert.equal((await exchange(f, client, code, verifier, { resource: "https://other.example/mcp" })).status, 400);
  const issued = await (await exchange(f, client, code, verifier)).json();
  assert.equal((await exchange(f, client, code, verifier)).status, 400);
  const auth = token => authorizeMcp(new Request("https://memory.example/mcp", { headers: { authorization: `Bearer ${token}` } }), f.env);
  assert.equal(await auth(issued.access_token), true);
  const call = async (name, args) => {
    const response = await f.request("/mcp", { method: "POST", headers: { Authorization: `Bearer ${issued.access_token}`, "Content-Type": "application/json", Accept: "application/json, text/event-stream" }, body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name, arguments: args } }) });
    assert.equal(response.status, 200);
    const { result } = await response.json();
    assert.equal(result.isError, undefined, JSON.stringify(result));
    return result.structuredContent;
  };
  const saved = await call("add_memory", { content: `Durable OAuth decision ${issued.access_token}`, projectId: "cloud-project", idempotencyKey: "oauth-save" });
  const stored = await call("getDocument", { documentId: saved.id });
  assert.equal(stored.content, "Durable OAuth decision [REDACTED]");
  assert.equal(stored.metadata.sm_project_id, "cloud-project");
  assert.equal((await f.request("/v3/session", { headers: { Authorization: `Bearer ${issued.access_token}` } })).status, 401);
  assert.equal((await f.request("/v4/organize/sources", { method: "POST", headers: { Authorization: `Bearer ${issued.access_token}`, "Content-Type": "application/json" }, body: JSON.stringify({ documentId: saved.id }) })).status, 401);
  assert.equal(await authorizeMcp(new Request("https://memory.example/v3/session", { headers: { authorization: `Bearer ${issued.access_token}` } }), f.env), false);
  assert.equal(await authorizeMcp(new Request("https://other.example/mcp", { headers: { authorization: `Bearer ${issued.access_token}` } }), f.env), false);
  const refresh = value => f.post("/oauth/token", { grant_type: "refresh_token", client_id: client.client_id, refresh_token: value });
  const rotated = await (await refresh(issued.refresh_token)).json();
  assert.equal(await auth(rotated.access_token), true);
  assert.equal((await refresh(issued.refresh_token)).status, 400);
  assert.equal(await auth(rotated.access_token), false);
  const second = await authorization(f, client);
  const code2 = (await completionTarget(second.consent)).searchParams.get("code");
  const token2 = await (await exchange(f, client, code2, second.verifier)).json();
  f.env.MEMORY_API_KEY = "rotated-key";
  assert.equal(await auth(token2.access_token), false);
  assert.equal((await refresh(token2.refresh_token)).status, 400);
  assert.equal(f.db.prepare("SELECT count(*) AS n FROM mcp_oauth_tokens WHERE hash = ?").get(token2.access_token).n, 0);
  f.db.close();
});

test("concurrent exchanges are one-time, revocation is client-bound, and missing migration fails closed", async () => {
  const f = fixture(), client = await register(f), other = await register(f);
  const { consent, verifier } = await authorization(f, client);
  const code = (await completionTarget(consent)).searchParams.get("code");
  const responses = await Promise.all([exchange(f, client, code, verifier), exchange(f, client, code, verifier)]);
  assert.deepEqual(responses.map(r => r.status).sort(), [200, 400]);
  const tokens = await responses.find(r => r.status === 200).json();
  const auth = () => authorizeMcp(new Request("https://memory.example/mcp", { headers: { authorization: `Bearer ${tokens.access_token}` } }), f.env);
  assert.equal((await f.post("/oauth/revoke", { client_id: other.client_id, token: tokens.refresh_token })).status, 200);
  assert.equal(await auth(), true);
  assert.equal((await f.post("/oauth/revoke", { client_id: client.client_id, token: tokens.refresh_token })).status, 200);
  assert.equal(await auth(), false);
  f.db.exec("DROP TABLE mcp_oauth_clients");
  assert.equal((await f.request("/oauth/register", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ redirect_uris: ["https://client.example/callback"] }) })).status, 503);
  f.db.close();
});

test("concurrent refresh reuse revokes the whole token family", async () => {
  const f = fixture(), client = await register(f);
  const { consent, verifier } = await authorization(f, client);
  const code = (await completionTarget(consent)).searchParams.get("code");
  const tokens = await (await exchange(f, client, code, verifier)).json();
  const refresh = () => f.post("/oauth/token", { grant_type: "refresh_token", client_id: client.client_id, refresh_token: tokens.refresh_token });
  const results = await Promise.all([refresh(), refresh()]);
  assert.deepEqual(results.map(r => r.status).sort(), [200, 400]);
  const rotated = await results.find(r => r.status === 200).json();
  assert.equal(await authorizeMcp(new Request("https://memory.example/mcp", { headers: { authorization: `Bearer ${rotated.access_token}` } }), f.env), false);
  f.db.close();
});

test("registration rate is atomic and pending exhaustion recovers while approved clients persist", async () => {
  const f = fixture();
  const registerFrom = ip => f.request("/oauth/register", { method: "POST", headers: { "content-type": "application/json", "cf-connecting-ip": ip }, body: JSON.stringify({ redirect_uris: ["https://client.example/callback"] }) });
  const burst = await Promise.all(Array.from({ length: 20 }, () => registerFrom("192.0.2.1")));
  assert.equal(burst.filter(r => r.status === 201).length, 10);
  assert.equal(burst.filter(r => r.status === 429).length, 10);
  const client = await register(f);
  await completionTarget((await authorization(f, client)).consent);
  f.db.prepare("UPDATE mcp_oauth_clients SET created_at = 1 WHERE id = ?").run(client.client_id);
  f.db.exec(`WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x < 990)
    INSERT INTO mcp_oauth_clients (id, name, redirects, created_at)
    SELECT 'attacker-' || x, 'attacker', '["https://client.example/callback"]', unixepoch() FROM n`);
  assert.equal((await registerFrom("192.0.2.2")).status, 503);
  f.db.exec("UPDATE mcp_oauth_clients SET created_at = 1 WHERE authorized_at IS NULL");
  assert.equal((await registerFrom("192.0.2.2")).status, 201);
  assert.ok(f.db.prepare("SELECT authorized_at FROM mcp_oauth_clients WHERE id = ?").get(client.client_id).authorized_at);
  await completionTarget((await authorization(f, client)).consent);
  assert.equal(f.db.prepare("SELECT count(*) AS n FROM mcp_oauth_registration_limits WHERE bucket = ?").get("192.0.2.1").n, 0);
  f.db.close();
});

test("browser OAuth endpoints expose CORS without weakening consent origin checks", async () => {
  const f = fixture();
  for (const path of ["/.well-known/oauth-protected-resource/mcp", "/.well-known/oauth-authorization-server", "/oauth/register", "/oauth/token", "/oauth/revoke"]) {
    const preflight = await f.request(path, { method: "OPTIONS", headers: { origin: "https://client.example", "access-control-request-method": path.startsWith("/.well-known/") ? "GET" : "POST", "access-control-request-headers": "content-type" } });
    assert.equal(preflight.status, 204, path);
    assert.equal(preflight.headers.get("access-control-allow-origin"), "*");
  }
  assert.equal((await f.request("/.well-known/oauth-authorization-server")).headers.get("access-control-allow-origin"), "*");
  assert.equal((await f.post("/oauth/token", {})).headers.get("access-control-allow-origin"), "*");
  const client = await register(f);
  const forged = await authorization(f, client, { origin: "https://evil.example" });
  assert.equal(forged.consent.status, 400);
  assert.equal(forged.consent.headers.get("access-control-allow-origin"), null);
  assert.equal((await authorization(f, client, { origin: "null" })).consent.status, 400);
  f.db.close();
});

test("completion documents preserve validated callback URLs and hostile-looking state without external form targets", async () => {
  const f = fixture();
  try {
    const state = `quotes '" & ; url=https://other.example/ <img src=x onerror=alert(1)>`;
    for (const redirect of ["https://www.cursor.com/agents/mcp/oauth/callback", "https://chatgpt.com/connector/oauth/test", "https://client.example/call'back?fixed=a%26b&quoted=%22value%22"]) {
      const client = await register(f, [redirect]);
      const { consent, verifier } = await authorization(f, client, { state });
      const target = await completionTarget(consent);
      const expected = new URL(redirect);
      expected.searchParams.set("state", state);
      expected.searchParams.set("code", target.searchParams.get("code"));
      assert.equal(target.href, expected.href);
      assert.equal((await exchange(f, client, target.searchParams.get("code"), verifier)).status, 200);
    }
    const insecure = await f.request("/oauth/register", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ redirect_uris: ["http://www.cursor.com/agents/mcp/oauth/callback"] }) });
    assert.equal(insecure.status, 400);
  } finally { f.db.close(); }
});

test("registration and consent reject untrusted redirects, invalid origins, and invalid credentials", async () => {
  const f = fixture();
  for (const redirect of ["http://example.com/cb", "https://192.168.1.2/cb", "https://client.example/cb#x", "https://x:pw@client.example/cb", "http://127.0.0.2/cb", "https://*.example/cb", "https://client.example;upgrade-insecure-requests/cb"]) {
    const response = await f.request("/oauth/register", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ redirect_uris: [redirect] }) });
    assert.equal(response.status, 400, redirect);
  }
  await register(f, ["http://127.0.0.1:1234/callback", "http://localhost:1234/callback", "http://[::1]:1234/callback"]);
  const client = await register(f);
  assert.equal((await authorization(f, client, { origin: "https://evil.example" })).consent.status, 400);
  assert.equal((await authorization(f, client, { key: "wrong" })).consent.status, 403);
  const denied = await authorization(f, client, { decision: "deny" });
  assert.equal((await completionTarget(denied.consent)).searchParams.get("error"), "access_denied");
  assert.equal(f.db.prepare("SELECT count(*) AS n FROM mcp_oauth_codes").get().n, 0);
  assert.equal((await authorization(f, client, { key: " owner-secret　" })).consent.status, 200);
  f.db.close();
});

const TOKEN_SHAPE = /^[A-Za-z0-9_-]{43}$/;
const CALLBACK = "https://client.example/callback";
const jsonPost = (f, path, body, extra = {}) => f.request(path, { method: "POST", headers: { "content-type": "application/json", ...extra }, body: typeof body === "string" ? body : JSON.stringify(body) });
const authorizeQuery = (client, overrides = {}) => new URLSearchParams({ client_id: client.client_id, redirect_uri: client.redirect_uris[0], response_type: "code", code_challenge_method: "S256", code_challenge: "c".repeat(43), ...overrides });
async function consentPage(f, client) {
  const response = await f.request(`/oauth/authorize?${authorizeQuery(client, { resource: "https://memory.example/mcp" })}`);
  assert.equal(response.status, 200);
  return { session: /name="session" value="([^"]+)"/.exec(await response.text())[1], cookie: response.headers.get("set-cookie").split(";")[0] };
}
async function issued(f) {
  const client = await register(f);
  const { consent, verifier } = await authorization(f, client);
  const code = (await completionTarget(consent)).searchParams.get("code");
  const response = await exchange(f, client, code, verifier);
  assert.equal(response.status, 200);
  return { client, code, verifier, tokens: await response.json() };
}
const mcpRequest = (token, url = "https://memory.example/mcp") => new Request(url, { headers: { authorization: `Bearer ${token}` } });

test("POST /oauth/register 201: minimal client metadata", async () => {
  const f = fixture();
  try {
    const response = await jsonPost(f, "/oauth/register", { redirect_uris: [CALLBACK] });
    const body = await response.json();
    assert.equal(response.status, 201);
    assert.deepEqual({ ...body, client_id: "<id>", client_id_issued_at: 0 }, {
      client_id: "<id>", client_id_issued_at: 0, client_name: "OAuth client", redirect_uris: [CALLBACK],
      token_endpoint_auth_method: "none", grant_types: ["authorization_code", "refresh_token"], response_types: ["code"],
    });
    assert.match(body.client_id, TOKEN_SHAPE);
    assert.equal(Number.isInteger(body.client_id_issued_at), true);
    assert.equal(response.headers.get("cache-control"), "no-store");
    assert.equal(f.db.prepare("SELECT count(*) AS n FROM mcp_oauth_clients WHERE id = ? AND authorized_at IS NULL").get(body.client_id).n, 1);
  } finally { f.db.close(); }
});

test("POST /oauth/register 400: a content type that is not JSON", async () => {
  const f = fixture();
  try {
    const response = await f.request("/oauth/register", { method: "POST", headers: { "content-type": "text/plain" }, body: JSON.stringify({ redirect_uris: [CALLBACK] }) });
    assert.equal(response.status, 400);
    assert.deepEqual(await response.json(), { error: "invalid_client_metadata" });
  } finally { f.db.close(); }
});

test("POST /oauth/register 400: a body that is not JSON", async () => {
  const f = fixture();
  try {
    const response = await jsonPost(f, "/oauth/register", "{");
    assert.equal(response.status, 400);
    assert.deepEqual(await response.json(), { error: "invalid_client_metadata" });
  } finally { f.db.close(); }
});

test("POST /oauth/register 400: metadata with an untrusted redirect", async () => {
  const f = fixture();
  try {
    const response = await jsonPost(f, "/oauth/register", { redirect_uris: ["http://example.com/cb"] });
    assert.equal(response.status, 400);
    assert.deepEqual(await response.json(), { error: "invalid_client_metadata" });
    assert.equal(f.db.prepare("SELECT count(*) AS n FROM mcp_oauth_clients").get().n, 0);
  } finally { f.db.close(); }
});

test("POST /oauth/register 400: a body one byte over the size limit", async () => {
  const f = fixture();
  try {
    const head = JSON.stringify({ redirect_uris: [CALLBACK], pad: "" });
    const response = await jsonPost(f, "/oauth/register", JSON.stringify({ redirect_uris: [CALLBACK], pad: "x".repeat(16385 - head.length) }));
    assert.equal(response.status, 400);
    assert.deepEqual(await response.json(), { error: "invalid_client_metadata" });
  } finally { f.db.close(); }
});

test("POST /oauth/register 201: a body of exactly the size limit", async () => {
  const f = fixture();
  try {
    const head = JSON.stringify({ redirect_uris: [CALLBACK], pad: "" });
    const response = await jsonPost(f, "/oauth/register", JSON.stringify({ redirect_uris: [CALLBACK], pad: "x".repeat(16384 - head.length) }));
    assert.equal(response.status, 201);
  } finally { f.db.close(); }
});

test("POST /oauth/register 429: the eleventh registration in a window says when to retry", async () => {
  const f = fixture();
  try {
    for (let n = 0; n < 10; n++) assert.equal((await jsonPost(f, "/oauth/register", { redirect_uris: [CALLBACK] }, { "cf-connecting-ip": "192.0.2.9" })).status, 201);
    const response = await jsonPost(f, "/oauth/register", { redirect_uris: [CALLBACK] }, { "cf-connecting-ip": "192.0.2.9" });
    assert.equal(response.status, 429);
    assert.deepEqual(await response.json(), { error: "temporarily_unavailable" });
    assert.match(response.headers.get("retry-after"), /^(?:[1-9]\d{0,3})$/);
  } finally { f.db.close(); }
});

test("POST /oauth/register 201: another address has its own registration allowance", async () => {
  const f = fixture();
  try {
    for (let n = 0; n < 10; n++) await jsonPost(f, "/oauth/register", { redirect_uris: [CALLBACK] }, { "cf-connecting-ip": "192.0.2.9" });
    assert.equal((await jsonPost(f, "/oauth/register", { redirect_uris: [CALLBACK] }, { "cf-connecting-ip": "192.0.2.10" })).status, 201);
  } finally { f.db.close(); }
});

test("POST /oauth/register 503: no API key is configured", async () => {
  const f = fixture();
  try {
    f.env.MEMORY_API_KEY = "";
    const response = await jsonPost(f, "/oauth/register", { redirect_uris: [CALLBACK] });
    assert.equal(response.status, 503);
    assert.deepEqual(await response.json(), { error: "temporarily_unavailable" });
  } finally { f.db.close(); }
});

test("POST /oauth/register 400: a request over plain http", async () => {
  const f = fixture();
  try {
    const response = await worker.fetch(new Request("http://memory.example/oauth/register", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ redirect_uris: [CALLBACK] }) }), f.env, { waitUntil() {} });
    assert.equal(response.status, 400);
    assert.deepEqual(await response.json(), { error: "invalid_request" });
  } finally { f.db.close(); }
});

test("GET /oauth/register 405: the wrong method", async () => {
  const f = fixture();
  try {
    const response = await f.request("/oauth/register");
    assert.equal(response.status, 405);
    assert.deepEqual(await response.json(), { error: "invalid_request" });
  } finally { f.db.close(); }
});

test("GET /.well-known/oauth-protected-resource 200: the resource document", async () => {
  const f = fixture();
  try {
    const response = await f.request("/.well-known/oauth-protected-resource");
    assert.equal(response.status, 200);
    assert.deepEqual(await response.json(), { resource: "https://memory.example/mcp", authorization_servers: ["https://memory.example"], bearer_methods_supported: ["header"], scopes_supported: ["memory"] });
  } finally { f.db.close(); }
});

test("GET /.well-known/oauth-authorization-server 200: the server document", async () => {
  const f = fixture();
  try {
    const response = await f.request("/.well-known/oauth-authorization-server");
    assert.equal(response.status, 200);
    assert.deepEqual(await response.json(), {
      issuer: "https://memory.example", authorization_endpoint: "https://memory.example/oauth/authorize", token_endpoint: "https://memory.example/oauth/token",
      registration_endpoint: "https://memory.example/oauth/register", revocation_endpoint: "https://memory.example/oauth/revoke",
      response_types_supported: ["code"], grant_types_supported: ["authorization_code", "refresh_token"], token_endpoint_auth_methods_supported: ["none"],
      revocation_endpoint_auth_methods_supported: ["none"], code_challenge_methods_supported: ["S256"], scopes_supported: ["memory"],
    });
  } finally { f.db.close(); }
});

test("OPTIONS /oauth/token 204: a preflight lists the POST method", async () => {
  const f = fixture();
  try {
    const response = await f.request("/oauth/token", { method: "OPTIONS" });
    assert.equal(response.status, 204);
    assert.equal(response.headers.get("access-control-allow-methods"), "POST, OPTIONS");
    assert.equal(response.headers.get("access-control-allow-headers"), "content-type, authorization");
  } finally { f.db.close(); }
});

test("OPTIONS /.well-known/oauth-authorization-server 204: a preflight lists the GET method", async () => {
  const f = fixture();
  try {
    const response = await f.request("/.well-known/oauth-authorization-server", { method: "OPTIONS" });
    assert.equal(response.status, 204);
    assert.equal(response.headers.get("access-control-allow-methods"), "GET, OPTIONS");
  } finally { f.db.close(); }
});

test("GET /oauth/authorize 200: a valid request with the memory scope", async () => {
  const f = fixture();
  try {
    const client = await register(f);
    const response = await f.request(`/oauth/authorize?${authorizeQuery(client, { scope: "memory", resource: "https://memory.example/mcp" })}`);
    assert.equal(response.status, 200);
    assert.match(response.headers.get("set-cookie"), /^mcp_oauth_csrf=[A-Za-z0-9_-]{43}; Path=\/oauth\/authorize; Max-Age=300; HttpOnly; Secure; SameSite=Lax$/);
  } finally { f.db.close(); }
});

test("GET /oauth/authorize 400: an unknown client", async () => {
  const f = fixture();
  try {
    const client = await register(f);
    const response = await f.request(`/oauth/authorize?${authorizeQuery(client, { client_id: "unknown" })}`);
    assert.equal(response.status, 400);
    assert.deepEqual(await response.json(), { error: "invalid_request" });
  } finally { f.db.close(); }
});

test("GET /oauth/authorize 400: a redirect that was not registered", async () => {
  const f = fixture();
  try {
    const client = await register(f);
    const response = await f.request(`/oauth/authorize?${authorizeQuery(client, { redirect_uri: "https://client.example/other" })}`);
    assert.equal(response.status, 400);
    assert.deepEqual(await response.json(), { error: "invalid_request" });
  } finally { f.db.close(); }
});

test("GET /oauth/authorize 400: a response type other than code", async () => {
  const f = fixture();
  try {
    const client = await register(f);
    assert.equal((await f.request(`/oauth/authorize?${authorizeQuery(client, { response_type: "token" })}`)).status, 400);
  } finally { f.db.close(); }
});

test("GET /oauth/authorize 400: a challenge method other than S256", async () => {
  const f = fixture();
  try {
    const client = await register(f);
    assert.equal((await f.request(`/oauth/authorize?${authorizeQuery(client, { code_challenge_method: "plain" })}`)).status, 400);
  } finally { f.db.close(); }
});

test("GET /oauth/authorize 400: a challenge of the wrong length", async () => {
  const f = fixture();
  try {
    const client = await register(f);
    assert.equal((await f.request(`/oauth/authorize?${authorizeQuery(client, { code_challenge: "c".repeat(42) })}`)).status, 400);
  } finally { f.db.close(); }
});

test("GET /oauth/authorize 400: a resource of another origin", async () => {
  const f = fixture();
  try {
    const client = await register(f);
    assert.equal((await f.request(`/oauth/authorize?${authorizeQuery(client, { resource: "https://other.example/mcp" })}`)).status, 400);
  } finally { f.db.close(); }
});

test("GET /oauth/authorize 400: a scope other than memory", async () => {
  const f = fixture();
  try {
    const client = await register(f);
    assert.equal((await f.request(`/oauth/authorize?${authorizeQuery(client, { scope: "admin" })}`)).status, 400);
  } finally { f.db.close(); }
});

test("POST /oauth/authorize 400: a consent without an Origin header", async () => {
  const f = fixture();
  try {
    const page = await consentPage(f, await register(f));
    const response = await f.post("/oauth/authorize", { session: page.session, key: "owner-secret", decision: "allow" }, { cookie: page.cookie });
    assert.equal(response.status, 400);
    assert.deepEqual(await response.json(), { error: "invalid_request" });
  } finally { f.db.close(); }
});

test("POST /oauth/authorize 400: a session whose signature was altered", async () => {
  const f = fixture();
  try {
    const page = await consentPage(f, await register(f));
    const response = await f.post("/oauth/authorize", { session: `${page.session}x`, key: "owner-secret", decision: "allow" }, { origin: "https://memory.example", cookie: page.cookie });
    assert.equal(response.status, 400);
  } finally { f.db.close(); }
});

test("POST /oauth/authorize 400: a consent without the CSRF cookie", async () => {
  const f = fixture();
  try {
    const page = await consentPage(f, await register(f));
    const response = await f.post("/oauth/authorize", { session: page.session, key: "owner-secret", decision: "allow" }, { origin: "https://memory.example" });
    assert.equal(response.status, 400);
    assert.equal(f.db.prepare("SELECT count(*) AS n FROM mcp_oauth_codes").get().n, 0);
  } finally { f.db.close(); }
});

test("POST /oauth/authorize 400: a consent with another CSRF cookie", async () => {
  const f = fixture();
  try {
    const page = await consentPage(f, await register(f));
    const response = await f.post("/oauth/authorize", { session: page.session, key: "owner-secret", decision: "allow" }, { origin: "https://memory.example", cookie: `mcp_oauth_csrf=${"z".repeat(43)}` });
    assert.equal(response.status, 400);
  } finally { f.db.close(); }
});

test("POST /oauth/authorize 400: a consent that is not a form", async () => {
  const f = fixture();
  try {
    const response = await f.request("/oauth/authorize", { method: "POST", headers: { "content-type": "application/json", origin: "https://memory.example" }, body: "{}" });
    assert.equal(response.status, 400);
  } finally { f.db.close(); }
});

test("POST /oauth/authorize 403: a wrong key writes no code", async () => {
  const f = fixture();
  try {
    const page = await consentPage(f, await register(f));
    const response = await f.post("/oauth/authorize", { session: page.session, key: "wrong", decision: "allow" }, { origin: "https://memory.example", cookie: page.cookie });
    assert.equal(response.status, 403);
    assert.equal(f.db.prepare("SELECT count(*) AS n FROM mcp_oauth_codes").get().n, 0);
  } finally { f.db.close(); }
});

test("POST /oauth/authorize 403: an unknown decision writes no code", async () => {
  const f = fixture();
  try {
    const page = await consentPage(f, await register(f));
    const response = await f.post("/oauth/authorize", { session: page.session, key: "owner-secret", decision: "maybe" }, { origin: "https://memory.example", cookie: page.cookie });
    assert.equal(response.status, 403);
    assert.equal(f.db.prepare("SELECT count(*) AS n FROM mcp_oauth_codes").get().n, 0);
  } finally { f.db.close(); }
});

test("POST /oauth/authorize 200: an allowed consent stores one hashed code and approves the client", async () => {
  const f = fixture();
  try {
    const client = await register(f);
    const page = await consentPage(f, client);
    const response = await f.post("/oauth/authorize", { session: page.session, key: "owner-secret", decision: "allow" }, { origin: "https://memory.example", cookie: page.cookie });
    const code = (await completionTarget(response)).searchParams.get("code");
    assert.match(code, TOKEN_SHAPE);
    assert.equal(f.db.prepare("SELECT count(*) AS n FROM mcp_oauth_codes WHERE hash = ?").get(code).n, 0);
    assert.equal(f.db.prepare("SELECT count(*) AS n FROM mcp_oauth_codes").get().n, 1);
    assert.ok(f.db.prepare("SELECT authorized_at FROM mcp_oauth_clients WHERE id = ?").get(client.client_id).authorized_at);
  } finally { f.db.close(); }
});

test("POST /oauth/token 200: a code exchange returns an access and a refresh token", async () => {
  const f = fixture();
  try {
    const { tokens } = await issued(f);
    assert.deepEqual({ ...tokens, access_token: "<a>", refresh_token: "<r>" }, { access_token: "<a>", token_type: "Bearer", expires_in: 3600, refresh_token: "<r>", scope: "memory" });
    assert.match(tokens.access_token, TOKEN_SHAPE);
    assert.match(tokens.refresh_token, TOKEN_SHAPE);
    assert.notEqual(tokens.access_token, tokens.refresh_token);
  } finally { f.db.close(); }
});

test("POST /oauth/token 200: a refresh exchange rotates both tokens", async () => {
  const f = fixture();
  try {
    const { client, tokens } = await issued(f);
    const response = await f.post("/oauth/token", { grant_type: "refresh_token", client_id: client.client_id, refresh_token: tokens.refresh_token });
    const rotated = await response.json();
    assert.equal(response.status, 200);
    assert.deepEqual({ ...rotated, access_token: "<a>", refresh_token: "<r>" }, { access_token: "<a>", token_type: "Bearer", expires_in: 3600, refresh_token: "<r>", scope: "memory" });
    assert.notEqual(rotated.refresh_token, tokens.refresh_token);
  } finally { f.db.close(); }
});

test("POST /oauth/token 401: an unknown client", async () => {
  const f = fixture();
  try {
    const response = await f.post("/oauth/token", { grant_type: "authorization_code", client_id: "unknown" });
    assert.equal(response.status, 401);
    assert.deepEqual(await response.json(), { error: "invalid_client" });
  } finally { f.db.close(); }
});

test("POST /oauth/token 400: a request that is not a form", async () => {
  const f = fixture();
  try {
    const response = await jsonPost(f, "/oauth/token", {});
    assert.equal(response.status, 400);
    assert.deepEqual(await response.json(), { error: "invalid_request" });
  } finally { f.db.close(); }
});

test("POST /oauth/token 400: a grant type that is not supported", async () => {
  const f = fixture();
  try {
    const client = await register(f);
    const response = await f.post("/oauth/token", { grant_type: "password", client_id: client.client_id });
    assert.equal(response.status, 400);
    assert.deepEqual(await response.json(), { error: "unsupported_grant_type" });
  } finally { f.db.close(); }
});

test("POST /oauth/token 400: a resource of another origin", async () => {
  const f = fixture();
  try {
    const client = await register(f);
    const response = await f.post("/oauth/token", { grant_type: "refresh_token", client_id: client.client_id, resource: "https://other.example/mcp" });
    assert.equal(response.status, 400);
    assert.deepEqual(await response.json(), { error: "invalid_target" });
  } finally { f.db.close(); }
});

test("POST /oauth/token 400: a code of the wrong shape", async () => {
  const f = fixture();
  try {
    const client = await register(f);
    const response = await exchange(f, client, "short", "v".repeat(43));
    assert.equal(response.status, 400);
    assert.deepEqual(await response.json(), { error: "invalid_grant" });
  } finally { f.db.close(); }
});

test("POST /oauth/token 400: a verifier of 42 characters", async () => {
  const f = fixture();
  try {
    const { client, code } = await issued(f);
    const response = await exchange(f, client, code, "v".repeat(42));
    assert.equal(response.status, 400);
    assert.deepEqual(await response.json(), { error: "invalid_grant" });
  } finally { f.db.close(); }
});

test("POST /oauth/token 400: a code that was already used", async () => {
  const f = fixture();
  try {
    const { client, code, verifier } = await issued(f);
    const response = await exchange(f, client, code, verifier);
    assert.equal(response.status, 400);
    assert.deepEqual(await response.json(), { error: "invalid_grant" });
  } finally { f.db.close(); }
});

test("POST /oauth/token 400: a code with another redirect URI", async () => {
  const f = fixture();
  try {
    const client = await register(f);
    const { consent, verifier } = await authorization(f, client);
    const code = (await completionTarget(consent)).searchParams.get("code");
    const response = await exchange(f, client, code, verifier, { redirect_uri: "https://client.example/other" });
    assert.equal(response.status, 400);
    assert.deepEqual(await response.json(), { error: "invalid_grant" });
  } finally { f.db.close(); }
});

test("POST /oauth/token 400: a code issued to another client", async () => {
  const f = fixture();
  try {
    const client = await register(f), other = await register(f);
    const { consent, verifier } = await authorization(f, client);
    const code = (await completionTarget(consent)).searchParams.get("code");
    const response = await exchange(f, other, code, verifier);
    assert.equal(response.status, 400);
    assert.deepEqual(await response.json(), { error: "invalid_grant" });
  } finally { f.db.close(); }
});

test("POST /oauth/token 400: an expired code", async () => {
  const f = fixture();
  try {
    const client = await register(f);
    const { consent, verifier } = await authorization(f, client);
    const code = (await completionTarget(consent)).searchParams.get("code");
    f.db.exec("UPDATE mcp_oauth_codes SET expires_at = 1");
    const response = await exchange(f, client, code, verifier);
    assert.equal(response.status, 400);
    assert.deepEqual(await response.json(), { error: "invalid_grant" });
  } finally { f.db.close(); }
});

test("POST /oauth/token 400: a refresh token of the wrong shape", async () => {
  const f = fixture();
  try {
    const client = await register(f);
    const response = await f.post("/oauth/token", { grant_type: "refresh_token", client_id: client.client_id, refresh_token: "short" });
    assert.equal(response.status, 400);
    assert.deepEqual(await response.json(), { error: "invalid_grant" });
  } finally { f.db.close(); }
});

test("POST /oauth/token 400: a refresh token that was never issued", async () => {
  const f = fixture();
  try {
    const client = await register(f);
    const response = await f.post("/oauth/token", { grant_type: "refresh_token", client_id: client.client_id, refresh_token: "n".repeat(43) });
    assert.equal(response.status, 400);
    assert.deepEqual(await response.json(), { error: "invalid_grant" });
  } finally { f.db.close(); }
});

test("POST /oauth/token 400: a refresh token presented by another client", async () => {
  const f = fixture();
  try {
    const { tokens } = await issued(f);
    const other = await register(f);
    const response = await f.post("/oauth/token", { grant_type: "refresh_token", client_id: other.client_id, refresh_token: tokens.refresh_token });
    assert.equal(response.status, 400);
    assert.deepEqual(await response.json(), { error: "invalid_grant" });
  } finally { f.db.close(); }
});

test("POST /oauth/token 400: an expired refresh token", async () => {
  const f = fixture();
  try {
    const { client, tokens } = await issued(f);
    f.db.exec("UPDATE mcp_oauth_tokens SET expires_at = 1 WHERE kind = 'refresh'");
    const response = await f.post("/oauth/token", { grant_type: "refresh_token", client_id: client.client_id, refresh_token: tokens.refresh_token });
    assert.equal(response.status, 400);
    assert.deepEqual(await response.json(), { error: "invalid_grant" });
  } finally { f.db.close(); }
});

test("POST /oauth/revoke 200: a refresh token revokes its access token", async () => {
  const f = fixture();
  try {
    const { client, tokens } = await issued(f);
    const response = await f.post("/oauth/revoke", { client_id: client.client_id, token: tokens.refresh_token });
    assert.equal(response.status, 200);
    assert.equal(await response.text(), "");
    assert.equal(await authorizeMcp(mcpRequest(tokens.access_token), f.env), false);
  } finally { f.db.close(); }
});

test("POST /oauth/revoke 200: an unknown token changes nothing", async () => {
  const f = fixture();
  try {
    const { client, tokens } = await issued(f);
    const response = await f.post("/oauth/revoke", { client_id: client.client_id, token: "n".repeat(43) });
    assert.equal(response.status, 200);
    assert.equal(await authorizeMcp(mcpRequest(tokens.access_token), f.env), true);
  } finally { f.db.close(); }
});

test("POST /oauth/revoke 200: a malformed token changes nothing", async () => {
  const f = fixture();
  try {
    const { client, tokens } = await issued(f);
    const response = await f.post("/oauth/revoke", { client_id: client.client_id, token: "short" });
    assert.equal(response.status, 200);
    assert.equal(await authorizeMcp(mcpRequest(tokens.access_token), f.env), true);
  } finally { f.db.close(); }
});

test("POST /oauth/revoke 401: an unknown client", async () => {
  const f = fixture();
  try {
    const response = await f.post("/oauth/revoke", { client_id: "unknown", token: "n".repeat(43) });
    assert.equal(response.status, 401);
    assert.deepEqual(await response.json(), { error: "invalid_client" });
  } finally { f.db.close(); }
});

test("POST /oauth/revoke 400: a request that is not a form", async () => {
  const f = fixture();
  try {
    const response = await jsonPost(f, "/oauth/revoke", {});
    assert.equal(response.status, 400);
    assert.deepEqual(await response.json(), { error: "invalid_request" });
  } finally { f.db.close(); }
});

test("authorizeMcp: a live access token for the MCP path", async () => {
  const f = fixture();
  try {
    const { tokens } = await issued(f);
    assert.equal(await authorizeMcp(mcpRequest(tokens.access_token), f.env), true);
  } finally { f.db.close(); }
});

test("authorizeMcp: no authorization header", async () => {
  const f = fixture();
  try {
    assert.equal(await authorizeMcp(new Request("https://memory.example/mcp"), f.env), false);
  } finally { f.db.close(); }
});

test("authorizeMcp: a token that was never issued", async () => {
  const f = fixture();
  try {
    assert.equal(await authorizeMcp(mcpRequest("n".repeat(43)), f.env), false);
  } finally { f.db.close(); }
});

test("authorizeMcp: a refresh token is not an access token", async () => {
  const f = fixture();
  try {
    const { tokens } = await issued(f);
    assert.equal(await authorizeMcp(mcpRequest(tokens.refresh_token), f.env), false);
  } finally { f.db.close(); }
});

test("authorizeMcp: an expired access token", async () => {
  const f = fixture();
  try {
    const { tokens } = await issued(f);
    f.db.exec("UPDATE mcp_oauth_tokens SET expires_at = 1 WHERE kind = 'access'");
    assert.equal(await authorizeMcp(mcpRequest(tokens.access_token), f.env), false);
  } finally { f.db.close(); }
});

test("authorizeMcp: a server with no API key configured", async () => {
  const f = fixture();
  try {
    const { tokens } = await issued(f);
    f.env.MEMORY_API_KEY = " ";
    assert.equal(await authorizeMcp(mcpRequest(tokens.access_token), f.env), false);
  } finally { f.db.close(); }
});

test("authorizeMcp: a path other than /mcp", async () => {
  const f = fixture();
  try {
    const { tokens } = await issued(f);
    assert.equal(await authorizeMcp(mcpRequest(tokens.access_token, "https://memory.example/mcp/other"), f.env), false);
  } finally { f.db.close(); }
});

test("oauthChallenge 401: points at the protected-resource metadata", async () => {
  const response = oauthChallenge(new Request("https://memory.example/mcp"));
  assert.equal(response.status, 401);
  assert.equal(response.headers.get("www-authenticate"), 'Bearer resource_metadata="https://memory.example/.well-known/oauth-protected-resource/mcp"');
  assert.equal(response.headers.get("cache-control"), "no-store");
  assert.equal(await response.text(), "Unauthorized");
});
