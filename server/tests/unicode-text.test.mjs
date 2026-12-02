import test, { assert } from "./support/test.mjs";
import { truncateUtf16 } from "../src/shared/unicode-text.ts";

const GRIN = "\u{1F600}"; // U+D83D U+DE00

test("truncateUtf16: text shorter than the limit", () => {
  assert.equal(truncateUtf16("abc", 10), "abc");
});

test("truncateUtf16: text cut inside plain ASCII", () => {
  assert.equal(truncateUtf16("abc", 2), "ab");
});

test("truncateUtf16: a limit of zero", () => {
  assert.equal(truncateUtf16("abc", 0), "");
});

test("truncateUtf16: a negative limit", () => {
  assert.equal(truncateUtf16("abc", -3), "");
});

test("truncateUtf16: a fractional limit truncates toward zero", () => {
  assert.equal(truncateUtf16("abc", 2.9), "ab");
});

test("truncateUtf16: a NaN limit", () => {
  assert.equal(truncateUtf16("abc", Number.NaN), "");
});

test("truncateUtf16: an empty string", () => {
  assert.equal(truncateUtf16("", 5), "");
});

test("truncateUtf16: a limit that would split a surrogate pair", () => {
  assert.equal(truncateUtf16(`a${GRIN}b`, 2), "a");
});

test("truncateUtf16: a limit just after a surrogate pair", () => {
  assert.equal(truncateUtf16(`a${GRIN}b`, 3), `a${GRIN}`);
});

test("truncateUtf16: a surrogate pair at the very start with a limit of one", () => {
  assert.equal(truncateUtf16(GRIN, 1), "");
});

test("truncateUtf16: a lone high surrogate followed by a non-surrogate is kept", () => {
  assert.equal(truncateUtf16("\uD83Dx", 1), "\uD83D");
});

test("truncateUtf16: a lone high surrogate at the end of the text is kept", () => {
  assert.equal(truncateUtf16("a\uD83D", 2), "a\uD83D");
});

test("truncateUtf16: a BMP non-ASCII character is cut by code unit", () => {
  assert.equal(truncateUtf16("漢字記", 2), "漢字");
});
