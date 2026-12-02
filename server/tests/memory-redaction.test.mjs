import test, { assert } from "./support/test.mjs";
import { sanitizeText } from "../src/shared/memory-redaction.ts";

function redact(value, knownSecrets = []) {
  const counter = { count: 0 };
  const text = sanitizeText(value, knownSecrets, counter);
  return { text, count: counter.count };
}

test("sanitizeText: a non-string value", () => {
  assert.deepEqual(redact(42), { text: "", count: 0 });
});

test("sanitizeText: surrounding whitespace and CRLF line breaks", () => {
  assert.deepEqual(redact("  a\r\nb \n"), { text: "a\nb", count: 0 });
});

test("sanitizeText: a private block, including a multi-line one in any case", () => {
  assert.deepEqual(redact("x <PRIVATE>one\ntwo</Private> y"), { text: "x [REDACTED] y", count: 0 });
});

test("sanitizeText: a system reminder is removed", () => {
  assert.deepEqual(redact("<system-reminder>hidden</system-reminder> kept"), { text: "kept", count: 0 });
});

test("sanitizeText: injected recall context of each product name is removed", () => {
  const text = "<remnifold-context>a</remnifold-context>1<kagayoi-memory-context>b</kagayoi-memory-context>2<supermemory-context>c</supermemory-context>3";
  assert.deepEqual(redact(text), { text: "123", count: 0 });
});

test("sanitizeText: a known secret that appears twice counts once", () => {
  assert.deepEqual(redact("k-1 and k-1", ["k-1"]), { text: "[REDACTED] and [REDACTED]", count: 1 });
});

test("sanitizeText: two known secrets count separately", () => {
  assert.deepEqual(redact("alpha beta", ["alpha", "beta"]), { text: "[REDACTED] [REDACTED]", count: 2 });
});

test("sanitizeText: an empty known secret and an absent one change nothing", () => {
  assert.deepEqual(redact("plain text", ["", "absent"]), { text: "plain text", count: 0 });
});

test("sanitizeText: a private key block", () => {
  const text = "a -----BEGIN RSA PRIVATE KEY-----\nMIIB\n-----END RSA PRIVATE KEY----- b";
  assert.deepEqual(redact(text), { text: "a [REDACTED] b", count: 1 });
});

test("sanitizeText: a private key block without an algorithm name", () => {
  assert.deepEqual(redact("-----BEGIN PRIVATE KEY-----\nMIIB\n-----END PRIVATE KEY-----"), { text: "[REDACTED]", count: 1 });
});

test("sanitizeText: a bearer token of twelve characters", () => {
  assert.deepEqual(redact("send bearer abcdefghijkl now"), { text: "send Bearer [REDACTED] now", count: 1 });
});

test("sanitizeText: a bearer value shorter than twelve characters is kept", () => {
  assert.deepEqual(redact("Bearer abcdefghijk"), { text: "Bearer abcdefghijk", count: 0 });
});

test("sanitizeText: an unquoted assignment", () => {
  assert.deepEqual(redact("password=hunter2 next"), { text: "password=[REDACTED] next", count: 1 });
});

test("sanitizeText: a double-quoted assignment keeps its quotes", () => {
  assert.deepEqual(redact('password = "hunter 2" next'), { text: 'password = "[REDACTED]" next', count: 1 });
});

test("sanitizeText: a single-quoted assignment with a doubled quote", () => {
  assert.deepEqual(redact("secret: 'it''s' next"), { text: "secret: '[REDACTED]' next", count: 1 });
});

test("sanitizeText: a JSON member with a quoted name", () => {
  assert.deepEqual(redact('{"token": "abc", "n": 1}'), { text: '{"token": "[REDACTED]", "n": 1}', count: 1 });
});

test("sanitizeText: a single-quoted name", () => {
  assert.deepEqual(redact("{'client_secret': 'abc'}"), { text: "{'client_secret': '[REDACTED]'}", count: 1 });
});

test("sanitizeText: a name with a vendor prefix and hyphens", () => {
  assert.deepEqual(redact("x-api-key: abc123"), { text: "x-api-key: [REDACTED]", count: 1 });
});

test("sanitizeText: a value that is already redacted is not counted again", () => {
  assert.deepEqual(redact("password=[REDACTED]"), { text: "password=[REDACTED]", count: 0 });
});

test("sanitizeText: a longer word that merely ends in a secret name is kept", () => {
  assert.deepEqual(redact("mytoken=abc"), { text: "mytoken=abc", count: 0 });
});

test("sanitizeText: a secret name followed by more letters is kept", () => {
  assert.deepEqual(redact("tokens=abc"), { text: "tokens=abc", count: 0 });
});

test("sanitizeText: a backtick escape ends a double-quoted value only outside PowerShell", () => {
  assert.deepEqual(redact('API_KEY="a`"b" x'), { text: 'API_KEY="[REDACTED]"b" x', count: 1 });
});

test("sanitizeText: a PowerShell environment assignment honours the backtick escape", () => {
  assert.deepEqual(redact('$env:API_KEY="a`"b" x'), { text: '$env:API_KEY="[REDACTED]" x', count: 1 });
});

test("sanitizeText: an Authorization header with a bearer token is redacted twice", () => {
  assert.deepEqual(redact("Authorization: Bearer abcdefghijklmnop"), { text: "Authorization: [REDACTED] [REDACTED]", count: 2 });
});

test("sanitizeText: a query parameter whose value the assignment rule cannot read", () => {
  assert.deepEqual(redact("https://h/p?token=,abc&x=1"), { text: "https://h/p?token=[REDACTED]&x=1", count: 1 });
});

test("sanitizeText: a query parameter value ends at a fragment", () => {
  assert.deepEqual(redact("https://h/p?x=1&password=,abc#top"), { text: "https://h/p?x=1&password=[REDACTED]#top", count: 1 });
});

test("sanitizeText: an OpenAI-style key", () => {
  assert.deepEqual(redact("key sk-abcdefghijklmnop end"), { text: "key [REDACTED] end", count: 1 });
});

test("sanitizeText: an OpenAI-style key that is too short is kept", () => {
  assert.deepEqual(redact("sk-abcdefghijklmno"), { text: "sk-abcdefghijklmno", count: 0 });
});

test("sanitizeText: a project-scoped OpenAI-style key", () => {
  assert.deepEqual(redact("sk-proj-abcdefghijklmnop1"), { text: "[REDACTED]", count: 1 });
});

test("sanitizeText: a Supermemory-style key", () => {
  assert.deepEqual(redact("sm_abcdefghijklmnop"), { text: "[REDACTED]", count: 1 });
});

test("sanitizeText: a GitHub token", () => {
  assert.deepEqual(redact("ghs_abcdefghijklmnop"), { text: "[REDACTED]", count: 1 });
});

test("sanitizeText: a GitHub fine-grained token", () => {
  assert.deepEqual(redact("github_pat_abcdefghijklmnop"), { text: "[REDACTED]", count: 1 });
});

test("sanitizeText: a Slack token", () => {
  assert.deepEqual(redact("xoxb-abcdefghij"), { text: "[REDACTED]", count: 1 });
});

test("sanitizeText: a Google API key", () => {
  assert.deepEqual(redact("AIzaabcdefghijklmnopqrst"), { text: "[REDACTED]", count: 1 });
});
