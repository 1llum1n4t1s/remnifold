const REDACTED = "[REDACTED]";

const secretCore = /(?:api[_-]?key|api[_-]?token|access[_-]?key|access[_-]?token|refresh[_-]?token|authorization|auth[_-]?token|client[_-]?secret|secret|password|private[_-]?key|token)/.source;
const secretName = String.raw`(?:[a-z0-9]+[_-])*${secretCore}`;
const scheme = String.raw`(?:Bearer|Basic|Token|ApiKey)[ \t]+`;
const headScheme = String.raw`(?:Bearer|Basic)[ \t]+`;

const queryScheme = `(?:${headScheme})?`;
const queryPattern = new RegExp(String.raw`([?&](?:${secretName})=)(${queryScheme}[^&\s"'\x60][^&\s]*)`, "gi");
const queryFallbackPattern = new RegExp(String.raw`([?&](?:${secretName})=)(${queryScheme}[^&\s]+)`, "gi");

const leadingSchemes = [new RegExp(`^${scheme}`, "i"), new RegExp(`^${headScheme}`, "i")] as const;
function isPlaceholders(value: string) {
  return value !== "" && value.replaceAll(REDACTED, "") === "";
}
function isRedactedValue(value: string, base: boolean) {
  const rest = value.replace(leadingSchemes[base ? 1 : 0], "");
  const quoted = rest.length >= 2 && (rest[0] === '"' || rest[0] === "'") && rest.at(-1) === rest[0];
  return isPlaceholders(quoted ? rest.slice(1, -1) : rest);
}

type Range = [number, number];
type RedactionCounter = { count: number };
type ReplaceCallback = (...args: (string | number | undefined)[]) => string;

function replaceWithCount(text: string, pattern: RegExp, replacement: string | ReplaceCallback, counter: RedactionCounter) {
  return text.replace(pattern, (...args) => {
    counter.count += 1;
    return typeof replacement === "function" ? replacement(...args) : replacement;
  });
}

function queryValues(text: string, pattern: RegExp, base: boolean): Range[] {
  const found: Range[] = [];
  pattern.lastIndex = 0;
  for (const match of text.matchAll(pattern)) {
    if (isRedactedValue(match[2]!, base)) continue;
    const start = match.index + match[1]!.length;
    found.push([start, start + match[2]!.length]);
  }
  return found;
}

const separator = String.raw`\s*[:=]\s*`;
const names = {
  embeddedJson: new RegExp(String.raw`(?<!\\)(?:\\+"(${secretName})\\+"|\\+'(${secretName})\\+')${separator}`, "gi"),
  quotedName: new RegExp(String.raw`(?<![\w-])(?:"(${secretName})"|'(${secretName})')${separator}`, "gi"),
  bare: new RegExp(String.raw`(?<![\w-])(${secretName})${separator}`, "gi"),
};

const unclosedValue = String.raw`(["'\x60][^\n]+)`;
const singleValue = String.raw`'((?:\\[\s\S]|''|[^'\\])*)'`;
const quotedValue = new RegExp(String.raw`"((?:\\[\s\S]|[^"\\])*)"|${singleValue}|${unclosedValue}`, "y");
const shellValue = new RegExp(String.raw`"((?:\\[\s\S]|\x60[\s\S]|[^"\\\x60])*)"|${singleValue}|${unclosedValue}`, "y");
const insideDoubleValue = /'((?:''|[^'"\r\n])*)'/y;
const insideSingleValue = /"((?:\\[^'\r\n]|[^"'\\\r\n])*)"/y;

type Assignment = "embeddedJson" | "quotedName" | "bare" | "env" | "inDouble" | "inSingle";
const baseAssignments: Assignment[] = ["quotedName", "bare", "env"];
const assignments: Assignment[] = ["embeddedJson", "quotedName", "bare", "env", "inDouble", "inSingle"];
type Span = { start: number; end: number; next: number; bare: boolean };

function matchAt(pattern: RegExp, text: string, at: number) {
  pattern.lastIndex = at;
  return pattern.exec(text);
}

function escapedValue(text: string, at: number): Span | undefined {
  let depth = 0;
  while (text[at + depth] === "\\") depth += 1;
  const quote = text[at + depth];
  if (depth === 0 || (quote !== '"' && quote !== "'" && quote !== "`")) return;
  const start = at + depth + 1;
  const span = (end: number) => ({ start, end, next: end, bare: false });
  let slashes = 0;
  for (let i = start; i < text.length; i += 1) {
    const c = text[i];
    if (c === "\n") return span(i);
    if (c === quote && slashes <= depth) return span(i - slashes);
    slashes = c === "\\" ? slashes + 1 : 0;
  }
  return span(text.length);
}

function quotedSpan(text: string, at: number, mode: Assignment): Span | undefined {
  if (mode === "embeddedJson") return;
  const pattern = mode === "env" ? shellValue : mode === "inDouble" ? insideDoubleValue : mode === "inSingle" ? insideSingleValue : quotedValue;
  const match = matchAt(pattern, text, at);
  if (!match) return;
  const value = match[1] ?? match[2] ?? match[3] ?? "";
  const next = at + match[0].length;
  return match[3] !== undefined
    ? { start: at, end: next, next, bare: false }
    : { start: at + 1, end: at + 1 + value.length, next, bare: false };
}

const leadingSchemeAt = [new RegExp(scheme, "iy"), new RegExp(headScheme, "iy")] as const;
const bareRun = /[^\s,"'\x60}\]\)]*/y;
const runEnd = (text: string, from: number) => {
  matchAt(bareRun, text, from);
  return bareRun.lastIndex;
};
const isPlaceholderAt = (text: string, at: number) => text.slice(at, at + 10).toUpperCase() === REDACTED;

function bareSpan(text: string, at: number, base: boolean): Span | undefined {
  const leading = matchAt(leadingSchemeAt[base ? 1 : 0], text, at);
  let end: number | undefined;
  for (const from of leading ? [at + leading[0].length, at] : [at]) {
    if (base && isPlaceholderAt(text, from)) {
      end = from + 10;
      break;
    }
    let stop = runEnd(text, from);
    while (!base && text[stop] === "]" && stop >= from + 9 && isPlaceholderAt(text, stop - 9)) {
      if (text[stop + 1] === "&") {
        stop += 1;
        break;
      }
      stop = runEnd(text, stop + 1);
    }
    if (stop > from) {
      end = stop;
      break;
    }
  }
  if (end === undefined) return;
  if (!base && (text[end] === '"' || text[end] === "'" || text[end] === "`")) while (end > at && text[end - 1] === "\\") end -= 1;
  if (end > at) return { start: at, end, next: end, bare: true };
}

function valueSpan(text: string, at: number, mode: Assignment, base: boolean) {
  const escaped = base ? undefined : escapedValue(text, at);
  if (escaped) return escaped.start < escaped.end ? escaped : undefined;
  return quotedSpan(text, at, mode) ?? bareSpan(text, at, base);
}

const followingOperator = /[ \t]*[:=][ \t]*/y;
const secretTail = new RegExp(String.raw`${secretCore}$`, "i");
const endsWithName = (value: string) => secretTail.test(value.slice(-20));
function continuedAt(text: string, { start, end }: Span) {
  const value = text.slice(start, end);
  if ((value.endsWith(":") || value.endsWith("=")) && endsWithName(value.slice(0, -1))) {
    let at = end;
    while (text[at] === " " || text[at] === "\t") at += 1;
    return at;
  }
  if (!endsWithName(value)) return;
  const operator = matchAt(followingOperator, text, end);
  if (operator) return end + operator[0].length;
}

function followsEnv(text: string, at: number) {
  return text.slice(Math.max(0, at - 5), at).toLowerCase() === "$env:";
}

function accepts(text: string, at: number, mode: Assignment) {
  const before = text[at - 1];
  if (mode === "bare") return before !== '"' && before !== "'" && !followsEnv(text, at);
  if (mode === "env") return followsEnv(text, at);
  if (mode === "inDouble") return before === '"';
  if (mode === "inSingle") return before === "'";
  return true;
}

function assignmentValues(text: string, mode: Assignment, base: boolean): Range[] {
  const pattern = mode === "embeddedJson" ? names.embeddedJson : mode === "quotedName" ? names.quotedName : names.bare;
  const values: Range[] = [];
  let at = 0;
  for (;;) {
    const found = matchAt(pattern, text, at);
    if (!found) break;
    const name = found[1] ?? found[2]!;
    at = found.index + found[0].indexOf(name) + name.length;
    if (!accepts(text, found.index, mode)) continue;
    let span = valueSpan(text, found.index + found[0].length, mode, base);
    while (span) {
      at = span.next;
      const newline = base ? -1 : text.slice(span.start, span.end).indexOf("\n");
      const end = newline < 0 ? span.end : span.start + newline;
      if (newline !== 0 && !isRedactedValue(text.slice(span.start, end), base)) values.push([span.start, end]);
      const next: number | undefined = !base && span.bare ? continuedAt(text, span) : undefined;
      span = next === undefined ? undefined : valueSpan(text, next, mode, base);
    }
  }
  return values;
}

function mergeRanges(ranges: Range[]) {
  ranges.sort((a, b) => a[0] - b[0] || a[1] - b[1]);
  const merged: Range[] = [];
  for (const [start, end] of ranges) {
    const last = merged.at(-1);
    if (last && (start < last[1] || start === last[0])) last[1] = Math.max(last[1], end);
    else merged.push([start, end]);
  }
  return merged;
}

function trimEscape(text: string, [start, end]: Range): Range {
  let from = end;
  while (from > start && text[from - 1] === "\\") from -= 1;
  return (end - from) % 2 === 1 && `"'\x60`.includes(text[end] ?? " ") ? [start, from] : [start, end];
}

function mask(text: string, ranges: Range[]) {
  const parts: string[] = [];
  let copied = 0;
  for (const [start, end] of ranges) {
    parts.push(text.slice(copied, start), REDACTED);
    copied = end;
  }
  parts.push(text.slice(copied));
  return parts.join("");
}

function addMasked(spans: Range[], found: Range[]) {
  if (!found.length) return spans;
  let removed = 0;
  const placed = spans.map(([start, end]) => {
    const at = start - removed;
    removed += end - start - REDACTED.length;
    return { at, start, end };
  });
  const original = (position: number, ending: boolean) => {
    let low = 0;
    let high = placed.length;
    while (low < high) {
      const middle = (low + high) >> 1;
      const { at } = placed[middle]!;
      if (at < position || (!ending && at === position)) low = middle + 1;
      else high = middle;
    }
    const span = placed[low - 1];
    if (!span) return position;
    const after = span.at + REDACTED.length;
    if (position < after || (ending && position === after)) return ending ? span.end : span.start;
    return span.end + (position - after);
  };
  return mergeRanges([
    ...spans,
    ...found.map(([start, end]): Range => {
      const from = original(start, false);
      return [from, Math.max(original(end, true), from)];
    }),
  ]);
}

function secretRanges(text: string, base: boolean) {
  let spans = addMasked([], queryValues(text, queryPattern, base));
  for (const mode of base ? baseAssignments : assignments) spans = addMasked(spans, assignmentValues(mask(text, spans), mode, base));
  return addMasked(spans, queryValues(mask(text, spans), queryFallbackPattern, base));
}

function replaceBlocks(text: string, open: RegExp, close: RegExp, replace: () => string) {
  const parts: string[] = [];
  let copied = 0;
  for (;;) {
    const start = matchAt(open, text, copied);
    if (!start || !matchAt(close, text, start.index + start[0].length)) break;
    parts.push(text.slice(copied, start.index), replace());
    copied = close.lastIndex;
  }
  parts.push(text.slice(copied));
  return parts.join("");
}

export function sanitizeText(value: unknown, knownSecrets: Iterable<string>, counter: RedactionCounter) {
  if (typeof value !== "string") return "";
  let text = replaceBlocks(value, /<private>/gi, /<\/private>/gi, () => {
    counter.count += 1;
    return REDACTED;
  });
  text = replaceBlocks(text, /<system-reminder>/gi, /<\/system-reminder>/gi, () => "");
  text = replaceBlocks(text, /<(?:remnifold|kagayoi-memory|supermemory)-context>/gi, /<\/(?:remnifold|kagayoi-memory|supermemory)-context>/gi, () => "")
    .replace(/\r\n/g, "\n")
    .trim();

  for (const secret of knownSecrets) {
    if (secret.length > 0 && text.includes(secret)) {
      text = text.split(secret).join(REDACTED);
      counter.count += 1;
    }
  }

  text = replaceBlocks(text, /-----BEGIN(?: [A-Z0-9]+)? PRIVATE KEY-----/g, /-----END(?: [A-Z0-9]+)? PRIVATE KEY-----/g, () => {
    counter.count += 1;
    return REDACTED;
  });
  text = replaceWithCount(text, /\bBearer\s+[A-Za-z0-9._~+/=-]{12,}\b/gi, "Bearer [REDACTED]", counter);
  const found = mergeRanges([...secretRanges(text, true), ...secretRanges(text, false)])
    .flatMap((range) => {
      const [start, end] = trimEscape(text, range);
      return end === range[1] || start < end ? [[start, end] as Range] : [];
    })
    .filter(([start, end]) => !isPlaceholders(text.slice(start, end)));
  counter.count += found.length;
  text = mask(text, found);
  text = replaceWithCount(
    text,
    /\b(?:sk-(?:proj-)?[A-Za-z0-9_-]{16,}|sm_[A-Za-z0-9_-]{16,}|gh[pousr]_[A-Za-z0-9_-]{16,}|github_pat_[A-Za-z0-9_]{16,}|xox[baprs]-[A-Za-z0-9-]{10,}|AIza[A-Za-z0-9_-]{20,})\b/g,
    REDACTED,
    counter,
  );
  return text.trim();
}
