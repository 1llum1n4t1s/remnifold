import test, { assert } from "./support/test.mjs";
import {
  base64, bearerToken, csrfCookie, escapeHtml, isTokenShape, isVerifierShape, parseRegistration, registrationIdentity, validRedirect,
} from "../src/mcp-oauth-rules.ts";

const TOKEN = "A".repeat(41) + "-_"; // 43 base64url characters
const registration = (fields) => JSON.stringify({ redirect_uris: ["https://client.example/callback"], ...fields });

// ---- base64 ----

test("base64: no bytes", () => {
  assert.equal(base64(new Uint8Array([])), "");
});

test("base64: bytes that use the + and / digits", () => {
  assert.equal(base64(new Uint8Array([0xfb, 0xff])), "-_8");
});

test("base64: one byte loses its two padding characters", () => {
  assert.equal(base64(new Uint8Array([1])), "AQ");
});

test("base64: two bytes lose their padding character", () => {
  assert.equal(base64(new Uint8Array([1, 2])), "AQI");
});

test("base64: three bytes need no padding", () => {
  assert.equal(base64(new Uint8Array([1, 2, 3])), "AQID");
});

// ---- escapeHtml ----

test("escapeHtml: an ampersand", () => {
  assert.equal(escapeHtml("a&b"), "a&amp;b");
});

test("escapeHtml: angle brackets", () => {
  assert.equal(escapeHtml("<b>"), "&lt;b&gt;");
});

test("escapeHtml: a double quote", () => {
  assert.equal(escapeHtml('say "hi"'), "say &quot;hi&quot;");
});

test("escapeHtml: a single quote", () => {
  assert.equal(escapeHtml("it's"), "it&#39;s");
});

test("escapeHtml: an already escaped entity is escaped again", () => {
  assert.equal(escapeHtml("&lt;"), "&amp;lt;");
});

test("escapeHtml: text without special characters", () => {
  assert.equal(escapeHtml("plain text 記憶"), "plain text 記憶");
});

// ---- validRedirect ----

test("validRedirect: an https callback on a public host", () => {
  assert.equal(validRedirect("https://client.example/callback"), true);
});

test("validRedirect: an https callback with a query string", () => {
  assert.equal(validRedirect("https://client.example/cb?fixed=a%26b&quoted=%22value%22"), true);
});

test("validRedirect: an http loopback by name with a port", () => {
  assert.equal(validRedirect("http://localhost:1234/callback"), true);
});

test("validRedirect: an http loopback by IPv4 address", () => {
  assert.equal(validRedirect("http://127.0.0.1:1234/callback"), true);
});

test("validRedirect: an http loopback by IPv6 address", () => {
  assert.equal(validRedirect("http://[::1]:1234/callback"), true);
});

test("validRedirect: an https loopback", () => {
  assert.equal(validRedirect("https://localhost/callback"), true);
});

test("validRedirect: an https IPv6 loopback", () => {
  assert.equal(validRedirect("https://[::1]/callback"), true);
});

test("validRedirect: a punycode host", () => {
  assert.equal(validRedirect("https://xn--bcher-kva.example/cb"), true);
});

test("validRedirect: a URL of exactly 2048 characters", () => {
  assert.equal(validRedirect(`https://a.example/${"a".repeat(2030)}`), true);
});

test("validRedirect: a URL of 2049 characters", () => {
  assert.equal(validRedirect(`https://a.example/${"a".repeat(2031)}`), false);
});

test("validRedirect: an empty string", () => {
  assert.equal(validRedirect(""), false);
});

test("validRedirect: a wildcard", () => {
  assert.equal(validRedirect("https://*.example/cb"), false);
});

test("validRedirect: a relative path", () => {
  assert.equal(validRedirect("/callback"), false);
});

test("validRedirect: text that is not a URL", () => {
  assert.equal(validRedirect("not a url"), false);
});

test("validRedirect: a username and password", () => {
  assert.equal(validRedirect("https://x:pw@client.example/cb"), false);
});

test("validRedirect: a username alone", () => {
  assert.equal(validRedirect("https://x@client.example/cb"), false);
});

test("validRedirect: a fragment", () => {
  assert.equal(validRedirect("https://client.example/cb#x"), false);
});

test("validRedirect: an upper-case host that the parser would rewrite", () => {
  assert.equal(validRedirect("https://CLIENT.example/cb"), false);
});

test("validRedirect: a host without a path that the parser would rewrite", () => {
  assert.equal(validRedirect("https://client.example"), false);
});

test("validRedirect: a default port that the parser would drop", () => {
  assert.equal(validRedirect("https://client.example:443/cb"), false);
});

test("validRedirect: a non-ASCII host that the parser would rewrite", () => {
  assert.equal(validRedirect("https://bücher.example/cb"), false);
});

test("validRedirect: a host with an underscore", () => {
  assert.equal(validRedirect("https://a_b.example/cb"), false);
});

test("validRedirect: an http URL on a public host", () => {
  assert.equal(validRedirect("http://example.com/cb"), false);
});

test("validRedirect: an http URL on another loopback address", () => {
  assert.equal(validRedirect("http://127.0.0.2/cb"), false);
});

test("validRedirect: a custom scheme", () => {
  assert.equal(validRedirect("myapp://callback"), false);
});

test("validRedirect: a javascript URL", () => {
  assert.equal(validRedirect("javascript:alert(1)"), false);
});

test("validRedirect: an https private IPv4 address", () => {
  assert.equal(validRedirect("https://192.168.1.2/cb"), false);
});

test("validRedirect: an https IPv4 address that is not the loopback", () => {
  assert.equal(validRedirect("https://127.0.0.2/cb"), false);
});

test("validRedirect: an https IPv6 literal that is not the loopback", () => {
  assert.equal(validRedirect("https://[2001:db8::1]/cb"), false);
});

test("validRedirect: an https host without a dot", () => {
  assert.equal(validRedirect("https://singlelabel/cb"), false);
});

test("validRedirect: an https .local host", () => {
  assert.equal(validRedirect("https://printer.local/cb"), false);
});

test("validRedirect: an https .localhost host", () => {
  assert.equal(validRedirect("https://app.localhost/cb"), false);
});

test("validRedirect: an https .internal host", () => {
  assert.equal(validRedirect("https://svc.internal/cb"), false);
});

// ---- bearerToken ----

test("bearerToken: a well-formed header", () => {
  assert.equal(bearerToken(`Bearer ${TOKEN}`), TOKEN);
});

test("bearerToken: a lower-case scheme", () => {
  assert.equal(bearerToken(`bearer ${TOKEN}`), TOKEN);
});

test("bearerToken: no header", () => {
  assert.equal(bearerToken(null), "");
});

test("bearerToken: a token one character short", () => {
  assert.equal(bearerToken(`Bearer ${TOKEN.slice(1)}`), "");
});

test("bearerToken: a token one character long", () => {
  assert.equal(bearerToken(`Bearer ${TOKEN}A`), "");
});

test("bearerToken: a token with a character outside base64url", () => {
  assert.equal(bearerToken(`Bearer ${TOKEN.slice(1)}.`), "");
});

test("bearerToken: two spaces after the scheme", () => {
  assert.equal(bearerToken(`Bearer  ${TOKEN}`), "");
});

test("bearerToken: another scheme", () => {
  assert.equal(bearerToken(`Basic ${TOKEN}`), "");
});

// ---- isTokenShape / isVerifierShape ----

test("isTokenShape: 43 base64url characters", () => {
  assert.equal(isTokenShape(TOKEN), true);
});

test("isTokenShape: 42 characters", () => {
  assert.equal(isTokenShape(TOKEN.slice(1)), false);
});

test("isTokenShape: 44 characters", () => {
  assert.equal(isTokenShape(`${TOKEN}A`), false);
});

test("isTokenShape: a dot", () => {
  assert.equal(isTokenShape(`${TOKEN.slice(1)}.`), false);
});

test("isTokenShape: an empty string", () => {
  assert.equal(isTokenShape(""), false);
});

test("isTokenShape: a trailing newline", () => {
  assert.equal(isTokenShape(`${TOKEN}\n`), false);
});

test("isVerifierShape: the 43-character minimum", () => {
  assert.equal(isVerifierShape("v".repeat(43)), true);
});

test("isVerifierShape: the 128-character maximum", () => {
  assert.equal(isVerifierShape("v".repeat(128)), true);
});

test("isVerifierShape: 42 characters", () => {
  assert.equal(isVerifierShape("v".repeat(42)), false);
});

test("isVerifierShape: 129 characters", () => {
  assert.equal(isVerifierShape("v".repeat(129)), false);
});

test("isVerifierShape: the dot and tilde characters", () => {
  assert.equal(isVerifierShape(`${"v".repeat(41)}.~`), true);
});

test("isVerifierShape: a plus sign", () => {
  assert.equal(isVerifierShape(`${"v".repeat(42)}+`), false);
});

// ---- registrationIdentity ----

test("registrationIdentity: an IPv4 address", () => {
  assert.equal(registrationIdentity("192.0.2.1"), "192.0.2.1");
});

test("registrationIdentity: an upper-case IPv6 address is lower-cased", () => {
  assert.equal(registrationIdentity("2001:DB8::1"), "2001:db8::1");
});

test("registrationIdentity: a missing address", () => {
  assert.equal(registrationIdentity(""), "unknown");
});

test("registrationIdentity: an address of exactly 64 characters", () => {
  assert.equal(registrationIdentity("A".repeat(64)), "a".repeat(64));
});

test("registrationIdentity: an address of 65 characters", () => {
  assert.equal(registrationIdentity("a".repeat(65)), "unknown");
});

test("registrationIdentity: a character outside the address alphabet", () => {
  assert.equal(registrationIdentity("192.0.2.g"), "unknown");
});

test("registrationIdentity: a forwarded list of addresses", () => {
  assert.equal(registrationIdentity("1.2.3.4, 5.6.7.8"), "unknown");
});

// ---- parseRegistration ----

test("parseRegistration: the minimum metadata", () => {
  assert.deepEqual(parseRegistration(registration({})), { redirectUris: ["https://client.example/callback"], name: "OAuth client" });
});

test("parseRegistration: a client name is trimmed", () => {
  assert.equal(parseRegistration(registration({ client_name: "  My app " })).name, "My app");
});

test("parseRegistration: a blank client name falls back to the generic one", () => {
  assert.equal(parseRegistration(registration({ client_name: "   " })).name, "OAuth client");
});

test("parseRegistration: a client name of 200 characters", () => {
  assert.equal(parseRegistration(registration({ client_name: "n".repeat(200) })).name, "n".repeat(200));
});

test("parseRegistration: a client name of 201 characters", () => {
  assert.equal(parseRegistration(registration({ client_name: "n".repeat(201) })), null);
});

test("parseRegistration: a client name that is not a string", () => {
  assert.equal(parseRegistration(registration({ client_name: 5 })), null);
});

test("parseRegistration: text that is not JSON", () => {
  assert.equal(parseRegistration("{"), null);
});

test("parseRegistration: JSON null", () => {
  assert.equal(parseRegistration("null"), null);
});

test("parseRegistration: a JSON array", () => {
  assert.equal(parseRegistration("[]"), null);
});

test("parseRegistration: a JSON number", () => {
  assert.equal(parseRegistration("5"), null);
});

test("parseRegistration: no redirect URIs", () => {
  assert.equal(parseRegistration("{}"), null);
});

test("parseRegistration: redirect URIs that are not an array", () => {
  assert.equal(parseRegistration('{"redirect_uris":"https://client.example/cb"}'), null);
});

test("parseRegistration: an empty redirect list", () => {
  assert.equal(parseRegistration('{"redirect_uris":[]}'), null);
});

test("parseRegistration: ten redirect URIs", () => {
  const uris = Array.from({ length: 10 }, (_, i) => `https://c${i}.example/cb`);
  assert.deepEqual(parseRegistration(JSON.stringify({ redirect_uris: uris })), { redirectUris: uris, name: "OAuth client" });
});

test("parseRegistration: eleven redirect URIs", () => {
  const uris = Array.from({ length: 11 }, (_, i) => `https://c${i}.example/cb`);
  assert.equal(parseRegistration(JSON.stringify({ redirect_uris: uris })), null);
});

test("parseRegistration: a redirect URI that is not a string", () => {
  assert.equal(parseRegistration('{"redirect_uris":[5]}'), null);
});

test("parseRegistration: an untrusted redirect URI", () => {
  assert.equal(parseRegistration('{"redirect_uris":["http://example.com/cb"]}'), null);
});

test("parseRegistration: a duplicated redirect URI", () => {
  assert.equal(parseRegistration('{"redirect_uris":["https://client.example/cb","https://client.example/cb"]}'), null);
});

test("parseRegistration: the none authentication method", () => {
  assert.equal(parseRegistration(registration({ token_endpoint_auth_method: "none" })).name, "OAuth client");
});

test("parseRegistration: a client-secret authentication method", () => {
  assert.equal(parseRegistration(registration({ token_endpoint_auth_method: "client_secret_basic" })), null);
});

test("parseRegistration: the supported grant types", () => {
  assert.equal(parseRegistration(registration({ grant_types: ["authorization_code", "refresh_token"] })).name, "OAuth client");
});

test("parseRegistration: an empty grant type list", () => {
  assert.equal(parseRegistration(registration({ grant_types: [] })).name, "OAuth client");
});

test("parseRegistration: an unsupported grant type", () => {
  assert.equal(parseRegistration(registration({ grant_types: ["password"] })), null);
});

test("parseRegistration: grant types that are not an array", () => {
  assert.equal(parseRegistration(registration({ grant_types: "authorization_code" })), null);
});

test("parseRegistration: the code response type", () => {
  assert.equal(parseRegistration(registration({ response_types: ["code"] })).name, "OAuth client");
});

test("parseRegistration: an unsupported response type", () => {
  assert.equal(parseRegistration(registration({ response_types: ["token"] })), null);
});

test("parseRegistration: response types that are not an array", () => {
  assert.equal(parseRegistration(registration({ response_types: "code" })), null);
});

// ---- csrfCookie ----

test("csrfCookie: no cookies", () => {
  assert.equal(csrfCookie(""), "");
});

test("csrfCookie: the only cookie", () => {
  assert.equal(csrfCookie("mcp_oauth_csrf=abc"), "abc");
});

test("csrfCookie: a cookie among others", () => {
  assert.equal(csrfCookie("a=1; mcp_oauth_csrf=abc; b=2"), "abc");
});

test("csrfCookie: a separator without a space", () => {
  assert.equal(csrfCookie("a=1;mcp_oauth_csrf=abc"), "abc");
});

test("csrfCookie: a cookie whose name only ends with the expected name", () => {
  assert.equal(csrfCookie("xmcp_oauth_csrf=abc"), "");
});

test("csrfCookie: an empty value", () => {
  assert.equal(csrfCookie("mcp_oauth_csrf="), "");
});

test("csrfCookie: the first of two cookies with the same name", () => {
  assert.equal(csrfCookie("mcp_oauth_csrf=first; mcp_oauth_csrf=second"), "first");
});
