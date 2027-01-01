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
  assert.deepEqual(redact("x <PRIVATE>one\ntwo</Private> y"), { text: "x [REDACTED] y", count: 1 });
});

test("sanitizeText: each private block is counted", () => {
  assert.deepEqual(redact("<private>a</private> <private>b</private>"), { text: "[REDACTED] [REDACTED]", count: 2 });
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

test("sanitizeText: an Authorization header with a bearer token counts once and keeps the scheme", () => {
  assert.deepEqual(redact("Authorization: Bearer abcdefghijklmnop"), { text: "Authorization: Bearer [REDACTED]", count: 1 });
});

const sharedCases = [
  ["https://x/?api_key=abc&y=1", "https://x/?api_key=[REDACTED]&y=1", 1],
  ["https://x/?api_key=abc#top", "https://x/?api_key=[REDACTED]", 1],
  ["curl -d 'user=u&password=pa#ss'", "curl -d 'user=u&password=[REDACTED]", 1],
  ["https://x/?token='secretvalue", "https://x/?token=[REDACTED]", 1],
  ['https://x/?token="secretvalue', "https://x/?token=[REDACTED]", 1],
  ["https://x/?token=`secretvalue", "https://x/?token=[REDACTED]", 1],
  ["https://x/?token='sec ret'&y=1", "https://x/?token='[REDACTED]'&y=1", 1],
  ["https://x/?authorization=Bearer abcdefghijklmnop&y=1", "https://x/?authorization=Bearer [REDACTED]&y=1", 1],
  ["https://x/?token=\"[REDACTED]\"&y=1", "https://x/?token=\"[REDACTED]\"&y=1", 0],
  ["https://x/?token='[REDACTED]'&y=1", "https://x/?token='[REDACTED]'&y=1", 0],
  ["https://x/?a=1&token=t1&password=p2&b=2", "https://x/?a=1&token=[REDACTED]&password=[REDACTED]&b=2", 2],
  ["https://x/?x_api_key=abc&y=1", "https://x/?x_api_key=[REDACTED]&y=1", 1],
  ['https://x/?token="ab cd"&y=1', 'https://x/?token="[REDACTED]"&y=1', 1],
  ["password=ab&cd x", "password=[REDACTED] x", 1],
  ["Authorization: Bearer abcdefghijklmnop", "Authorization: Bearer [REDACTED]", 1],
  ['{"authorization":"Bearer abcdefghijklmnop"}', '{"authorization":"Bearer [REDACTED]"}', 1],
  ["Authorization: Bearer shorttok", "Authorization: [REDACTED]", 1],
  ["authorization: Basic dXNlcjpwYXNz", "authorization: [REDACTED]", 1],
  ["token: basic\nnext line", "token: [REDACTED]\nnext line", 1],
  ["token=[REDACTED]", "token=[REDACTED]", 0],
  ["https://x/?token=[REDACTED]&y=1", "https://x/?token=[REDACTED]&y=1", 0],
  ["https://x/?token='secret value", "https://x/?token=[REDACTED]", 1],
  ["https://x/?token='secret value&y=1", "https://x/?token=[REDACTED]", 1],
  ['password="secret value', "password=[REDACTED]", 1],
  ["token=`secret value", "token=[REDACTED]", 1],
  ['Authorization: "Bearer abc def', "Authorization: [REDACTED]", 1],
  ['password="secret value\nnext line', "password=[REDACTED]\nnext line", 1],
  ["curl -H \"X-Api-Key: abc123\" x", "curl -H \"X-Api-Key: [REDACTED]\" x", 1],
  ["curl -H 'Authorization: token abc123def' x", "curl -H 'Authorization: [REDACTED]' x", 1],
  ["curl -d \"password=hunter2\" x", "curl -d \"password=[REDACTED]\" x", 1],
  ["-H 'X-Api-Key: \"a b\"' x", "-H 'X-Api-Key: \"[REDACTED]\"' x", 1],
  [String.raw`{\"password\":\"hunter2\"}`, String.raw`{\"password\":\"[REDACTED]\"}`, 1],
  [String.raw`{\"password\":\"a\\\"b\",\"n\":1}`, String.raw`{\"password\":\"[REDACTED]\",\"n\":1}`, 1],
  ["Authorization: token abc123def", "Authorization: [REDACTED]", 1],
  ["Authorization: token [REDACTED]", "Authorization: [REDACTED] [REDACTED]", 1],
  ["-H \"Authorization: Basic dXNlcjpwYXNz\"", "-H \"Authorization: [REDACTED]\"", 1],
  ["-H \"Authorization: Bearer shorttok\"", "-H \"Authorization: [REDACTED]\"", 1],
  ["const a = \"token=\";\nkeep me\nconst b = \"x\";", "const a = \"token=\";\nkeep me\nconst b = \"x\";", 0],
  ["\"Authorization: \" + token; k = \"z\"", "\"Authorization: \" + token; k = \"z\"", 0],
  ["`grep -rn 'password=\"' src` は 3 件。画面は \"設定\" の順に直す。", "`grep -rn 'password=\"' src` は 3 件。画面は \"設定\" の順に直す。", 0],
  ["grep -rn \"token='\" src && cargo test && echo 'done'", "grep -rn \"token='\" src && cargo test && echo 'done'", 0],
  ['https://x/?a=1&client_secret=token api_key="s2"', 'https://x/?a=1&client_secret=[REDACTED] api_key="[REDACTED]"', 2],
  ["Authorization: Token token=\"abc\"", "Authorization: [REDACTED]\"[REDACTED]\"", 2],
  ["Authorization: ApiKey api_key=\"abc\"", "Authorization: [REDACTED]\"[REDACTED]\"", 2],
  ["Authorization: Bearer token=\"abc\"", "Authorization: [REDACTED]\"[REDACTED]\"", 2],
  ["Authorization: Token token = \"abc\"", "Authorization: [REDACTED] = \"[REDACTED]\"", 2],
  ["API_TOKEN=token PASSWORD=\"hunter2\" ./run", "API_TOKEN=[REDACTED]\"[REDACTED]\" ./run", 2],
  ["PASSWORD=abc;TOKEN=\"x y\"", "PASSWORD=[REDACTED]\"[REDACTED]\"", 2],
  ["-H \"Authorization: Token token=abc123\"", "-H \"Authorization: [REDACTED]\"", 1],
  ["password=token=\"x\"", "password=[REDACTED]\"[REDACTED]\"", 2],
  ["password=\\\"hunter2\\\"","password=\\\"[REDACTED]\\\"",1],
  ["password=\\'hunter2\\'","password=\\'[REDACTED]\\'",1],
  ["password=\\`hunter2\\`","password=\\`[REDACTED]\\`",1],
  ["password=\\\"my secret","password=\\\"[REDACTED]",1],
  ["\"password=\\\"my secret\\\"\"","\"password=\\\"[REDACTED]\\\"\"",1],
  ["\"export API_KEY=\\\"abc 123\\\" && run\"","\"export API_KEY=\\\"[REDACTED]\\\" && run\"",1],
  ["\\\"password=abc\\\"","\\\"password=[REDACTED]\\\"",1],
  ["{\\\"password\\\":\\\"a\\'b\\\"}","{\\\"password\\\":\\\"[REDACTED]\\\"}",1],
  ["{\\\\\\\"password\\\\\\\":\\\\\\\"a'b\\\\\\\\\\\\\\\"c\\\\\\\"}","{\\\\\\\"password\\\\\\\":\\\\\\\"[REDACTED]\\\\\\\"}",1],
  ["{\\\"password\\\":12345}","{\\\"password\\\":[REDACTED]}",1],
  ["$env:API_KEY=\"token=abc\"","$env:API_KEY=\"[REDACTED]\"",1],
  ["\"token=\\\"\" + x","\"token=\\\"\" + x",0],
  ["DB_PASSWORD=ZQ1-prod-secret\n=======", "DB_PASSWORD=[REDACTED]\n=======", 1],
  ["API_TOKEN=ZQ1_secret==", "API_TOKEN=[REDACTED]", 1],
  ["password=ZQ1-token => 200", "password=[REDACTED] =[REDACTED] 200", 2],
  ["Authorization: Basic ZQ1-token:ZQ2", "Authorization: [REDACTED]", 1],
  ["password=ZQ0/ZQ1-token:ZQ2", "password=[REDACTED]", 1],
  ["DB_PASSWORD=ZQ1-prod-secret\n===", "DB_PASSWORD=[REDACTED]\n===", 1],
  ["Token token=[REDACTED]", "Token token=[REDACTED]", 0],
  ["password=ab[REDACTED]cd next", "password=[REDACTED] next", 1],
  ["token: token: ZQ1\nkeep me", "token: [REDACTED] [REDACTED]\nkeep me", 2],
  ["secret: password = \"ZQ1\"\nkeep me", "secret: [REDACTED] = \"[REDACTED]\"\nkeep me", 2],
  ["x-mytoken=abc", "x-mytoken=abc", 0],
  ["mytoken=abc", "mytoken=abc", 0],
  ["password: \"\"", "password: \"[REDACTED]\"", 1],
  ["PASSWORD=abc\\\"", "PASSWORD=[REDACTED]\\\"", 1],
  ["args.push(\"--token=\" + token);\nkeep();\nrun(\"x\");", "args.push(\"--token=\" + token);\nkeep();\nrun(\"x\");", 0],
  ["[\"--password=\" + pw, \"--user=\" + user]", "[\"--password=\" + pw, \"--user=\" + user]", 0],
  ["if (arg.startsWith('--client-secret='))\n  keep()\n  log('x')", "if (arg.startsWith('--client-secret='))\n  keep()\n  log('x')", 0],
  ["users:\n  - password: |\n      Zq\n    name: bob", "users:\n  - password: [REDACTED]\n      Zq\n    name: bob", 1],
  ["log(\"bad token => \" + t);\nkeep();\nlog(\"x\");", "log(\"bad token =[REDACTED] \" + t);\nkeep();\nlog(\"x\");", 1],
  ["password=token=\"a\nkeep()\nrun(\"x\")", "password=[REDACTED]\"[REDACTED]\nkeep()\nrun(\"x\")", 2],
];
for (const [input, text, count] of sharedCases) {
  test(`sanitizeText: shared case ${JSON.stringify(input)}`, () => {
    assert.deepEqual(redact(input), { text, count });
  });
}

test("sanitizeText: repeated near-matches in a large text stay fast", () => {
  for (const unit of ["token: x=1\n", 'token=r#"x ', "token:|,", "token=token=", 'token=\\"x ']) {
    const input = unit.repeat(Math.ceil(1_000_000 / unit.length));
    const started = performance.now();
    redact(input);
    assert.ok(performance.now() - started < 20_000, unit);
  }
});

test("sanitizeText: a query secret never survives next to a separator", () => {
  assert.equal(redact("?a=1&api_key=SECRETVALUE&b=2").text.includes("SECRETVALUE"), false);
});

test("sanitizeText: a quoted query secret with a space leaks neither half", () => {
  const { text } = redact('?token="ab cd"&y=1');
  assert.equal(/ab|cd/.test(text), false);
});

test("sanitizeText: a query parameter whose value the assignment rule cannot read", () => {
  assert.deepEqual(redact("https://h/p?token=,abc&x=1"), { text: "https://h/p?token=[REDACTED]&x=1", count: 1 });
});

test("sanitizeText: a query parameter value does not end at a fragment", () => {
  assert.deepEqual(redact("https://h/p?x=1&password=,abc#top"), { text: "https://h/p?x=1&password=[REDACTED]", count: 1 });
});

test("sanitizeText: an unclosed quoted query secret does not leak", () => {
  for (const input of ["?token='secretvalue", '?token="secretvalue', "?token=`secretvalue", "curl -d 'u=1&password=pa#ss'"]) {
    assert.equal(/secretvalue|#ss/.test(redact(input).text), false, input);
  }
});

test("sanitizeText: an unclosed quoted secret with a space leaks no later word", () => {
  for (const input of ["?token='secret value", 'password="secret value', "token=`secret value", 'Authorization: "Bearer abc def']) {
    assert.equal(/secret|value|abc|def/.test(redact(input).text), false, input);
  }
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
