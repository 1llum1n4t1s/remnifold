const REDACTED = "[REDACTED]";

// 秘密の代入だけを消費し、長い接頭辞の途中から繰り返し探索しない。
const secretName = /(?:[a-z0-9]+[_-])*(?:api[_-]?key|api[_-]?token|access[_-]?key|access[_-]?token|refresh[_-]?token|authorization|auth[_-]?token|client[_-]?secret|secret|password|private[_-]?key|token)/.source;
// 引用符なしの値の `&` は秘密値の一部として伏せる。クエリ文字列は代入より前に専用の規則で処理する。
// 先頭の Bearer/Basic（同一行）は認証方式の語として値に含める。伏せ済みの `Bearer [REDACTED]` はそのまま残す。
const bareValue = /((?:(?:Bearer|Basic)[ \t]+)?(?:\[REDACTED\]|[^\s,"'`}\]\)]+))/.source;
// 引用符で始まり閉じない値は、行末まで（改行の手前まで）を 1 つの値として伏せる（最後の選択肢）。
const unclosedValue = String.raw`(["'\x60][^\n]+)`;
const quotedValue = String.raw`(?:"((?:\\[\s\S]|[^"\\])*)"|'((?:\\[\s\S]|''|[^'\\])*)'|${bareValue}|${unclosedValue})`;
const shellValue = String.raw`(?:"((?:\\[\s\S]|\x60[\s\S]|[^"\\\x60])*)"|'((?:\\[\s\S]|''|[^'\\])*)'|${bareValue}|${unclosedValue})`;
// backtick escapeは明示されたPowerShell環境変数だけ。JSONや通常記述では通常文字。
const assignmentPatterns = [
  [String.raw`(?<![\w-])(["'])(${secretName})\1`, quotedValue],
  [String.raw`(?<![\w"'-])(?<!\$env:)()(${secretName})`, quotedValue],
  [String.raw`(?<=\$env:)()(${secretName})`, shellValue],
].map(([prefix, valuePattern]) => new RegExp(`${prefix}(\\s*[:=]\\s*)${valuePattern}`, "gi"));

// クエリの秘密値は `#` を区切りにせず、`&` と空白で終える。先頭の Bearer/Basic（同一行）は値に含める。
// 本線は引用符・バッククォートで始まる値を代入の規則に任せ、補助は代入が取りこぼした値も伏せる。
const queryScheme = String.raw`(?:(?:Bearer|Basic)[ \t]+)?`;
const queryPattern = new RegExp(String.raw`([?&](?:${secretName})=)(${queryScheme}[^&\s"'\x60][^&\s]*)`, "gi");
const queryFallbackPattern = new RegExp(String.raw`([?&](?:${secretName})=)(${queryScheme}[^&\s]+)`, "gi");

// 伏せ済みの値（`[REDACTED]`、引用付き、先頭の Bearer/Basic 付き）。再び数えない。
function isRedactedValue(value: string) {
  const rest = value.replace(/^(?:bearer|basic)[ \t]+/i, "");
  return rest === REDACTED || rest === `"${REDACTED}"` || rest === `'${REDACTED}'`;
}

function redactQueryValues(text: string, pattern: RegExp, counter: RedactionCounter) {
  return text.replace(pattern, (match, prefix, queryValue) => {
    if (isRedactedValue(queryValue)) return match;
    counter.count += 1;
    return `${prefix}${REDACTED}`;
  });
}

type RedactionCounter = { count: number };
// String.replaceは文字列キャプチャの後に数値の位置と元の文字列を渡す。
type ReplaceCallback = (...args: (string | number | undefined)[]) => string;

function replaceWithCount(text: string, pattern: RegExp, replacement: string | ReplaceCallback, counter: RedactionCounter) {
  return text.replace(pattern, (...args) => {
    counter.count += 1;
    return typeof replacement === "function" ? replacement(...args) : replacement;
  });
}

export function sanitizeText(value: unknown, knownSecrets: Iterable<string>, counter: RedactionCounter) {
  if (typeof value !== "string") return "";
  let text = replaceWithCount(value, /<private>[\s\S]*?<\/private>/gi, REDACTED, counter)
    .replace(/<system-reminder>[\s\S]*?<\/system-reminder>/gi, "")
    .replace(/<(?:remnifold|kagayoi-memory|supermemory)-context>[\s\S]*?<\/(?:remnifold|kagayoi-memory|supermemory)-context>/gi, "")
    .replace(/\r\n/g, "\n")
    .trim();

  for (const secret of knownSecrets) {
    if (secret.length > 0 && text.includes(secret)) {
      text = text.split(secret).join(REDACTED);
      counter.count += 1;
    }
  }

  text = replaceWithCount(
    text,
    /-----BEGIN(?: [A-Z0-9]+)? PRIVATE KEY-----[\s\S]*?-----END(?: [A-Z0-9]+)? PRIVATE KEY-----/g,
    REDACTED,
    counter,
  );
  text = replaceWithCount(text, /\bBearer\s+[A-Za-z0-9._~+/=-]{12,}\b/gi, "Bearer [REDACTED]", counter);
  text = redactQueryValues(text, queryPattern, counter);
  for (const pattern of assignmentPatterns) text = text.replace(
    pattern,
    (match, nameQuote, name, separator, doubleQuoted, singleQuoted, unquoted, unclosed) => {
      const valueQuote = doubleQuoted !== undefined ? '"' : singleQuoted !== undefined ? "'" : "";
      const value = doubleQuoted ?? singleQuoted ?? unquoted ?? unclosed;
      if (isRedactedValue(value)) return match;
      counter.count += 1;
      return `${nameQuote}${name}${nameQuote}${separator}${valueQuote}${REDACTED}${valueQuote}`;
    },
  );
  // 補助: 閉じない引用やバッククォートで始まる値など、代入の規則に当たらなかったクエリ値を伏せる。
  text = redactQueryValues(text, queryFallbackPattern, counter);
  text = replaceWithCount(
    text,
    /\b(?:sk-(?:proj-)?[A-Za-z0-9_-]{16,}|sm_[A-Za-z0-9_-]{16,}|gh[pousr]_[A-Za-z0-9_-]{16,}|github_pat_[A-Za-z0-9_]{16,}|xox[baprs]-[A-Za-z0-9-]{10,}|AIza[A-Za-z0-9_-]{20,})\b/g,
    REDACTED,
    counter,
  );
  return text.trim();
}
