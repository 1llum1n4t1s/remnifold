// MCP OAuth の判定のうち、入力だけから決まるもの。I/O を持たず、mcp-oauth.ts が結果に従って動く。
export function base64(bytes: Uint8Array): string {
  let value = "";
  for (const byte of bytes) value += String.fromCharCode(byte);
  return btoa(value).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

export function escapeHtml(value: string): string { return value.replace(/[&<>"']/g, c => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]!); }

export function validRedirect(input: string): boolean {
  if (input.length > 2048 || !input || input.includes("*")) return false;
  try {
    const u = new URL(input);
    if (u.username || u.password || u.hash || u.href !== input) return false;
    const host = u.hostname.toLowerCase();
    if (!/^(?:[a-z0-9.-]+|\[[a-f0-9:]+\])$/.test(host)) return false;
    const loopback = host === "localhost" || host === "127.0.0.1" || host === "[::1]";
    if (u.protocol === "http:") return loopback;
    if (u.protocol !== "https:") return false;
    // Refuse IP literals and local hostnames other than the explicit loopbacks.
    return loopback || (!host.includes(":") && !/^\d+(?:\.\d+)*$/.test(host) && host.includes(".") && !host.endsWith(".local") && !host.endsWith(".localhost") && !host.endsWith(".internal"));
  } catch { return false; }
}

export function bearerToken(header: string | null): string { return /^Bearer ([A-Za-z0-9_-]{43})$/i.exec(header ?? "")?.[1] ?? ""; }

// 認可コード・更新トークン・PKCE challenge は 32 バイトの base64url（43 文字）。
export function isTokenShape(value: string): boolean { return /^[A-Za-z0-9_-]{43}$/.test(value); }
export function isVerifierShape(value: string): boolean { return /^[A-Za-z0-9._~-]{43,128}$/.test(value); }

// Cloudflare supplies this header; never persist the address itself. Missing or
// malformed addresses share one fallback bucket rather than bypassing limits.
export function registrationIdentity(address: string): string {
  return address && address.length <= 64 && /^[0-9a-fA-F:.]+$/.test(address) ? address.toLowerCase() : "unknown";
}

export function parseRegistration(text: string): { redirectUris: string[]; name: string } | null {
  let value: Record<string, unknown>;
  try { value = JSON.parse(text) as Record<string, unknown>; if (!value || Array.isArray(value) || typeof value !== "object") throw Error(); } catch { return null; }
  const uris = value.redirect_uris;
  if (!Array.isArray(uris) || uris.length < 1 || uris.length > 10 || !uris.every(x => typeof x === "string" && validRedirect(x)) || new Set(uris).size !== uris.length || (value.token_endpoint_auth_method !== undefined && value.token_endpoint_auth_method !== "none") || (value.client_name !== undefined && (typeof value.client_name !== "string" || value.client_name.length > 200))) return null;
  if (value.grant_types !== undefined && (!Array.isArray(value.grant_types) || !value.grant_types.every(x => x === "authorization_code" || x === "refresh_token"))) return null;
  if (value.response_types !== undefined && (!Array.isArray(value.response_types) || !value.response_types.every(x => x === "code"))) return null;
  const name = typeof value.client_name === "string" && value.client_name.trim() ? value.client_name.trim() : "OAuth client";
  return { redirectUris: uris as string[], name };
}

export function validAuthorizeParams(p: URLSearchParams, expectedResource: string): boolean {
  return p.get("response_type") === "code" && p.get("code_challenge_method") === "S256" && isTokenShape(p.get("code_challenge") ?? "") &&
    (!p.has("resource") || p.get("resource") === expectedResource) && (!p.has("scope") || p.get("scope") === "memory");
}

export function csrfCookie(header: string): string { return /(?:^|;\s*)mcp_oauth_csrf=([^;]*)/.exec(header)?.[1] ?? ""; }
