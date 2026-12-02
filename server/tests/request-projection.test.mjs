import test, { assert } from "./support/test.mjs";
import { projectTextSlice, requestProjectionEdits } from "../src/shared/request-projection.ts";

const SKILL = "<skill><name>foo</name><path>/p</path></skill>"; // 46 code units
const BROWSER = '<in-app-browser-context source="ambient-ui-state">x</in-app-browser-context>'; // 76 code units

test("requestProjectionEdits: an empty value", () => {
  assert.deepEqual(requestProjectionEdits(""), []);
});

test("requestProjectionEdits: a nullish value", () => {
  assert.deepEqual(requestProjectionEdits(undefined), []);
});

test("requestProjectionEdits: a plain request", () => {
  assert.deepEqual(requestProjectionEdits("Please fix the build"), []);
});

test("requestProjectionEdits: a skill definition block", () => {
  assert.deepEqual(requestProjectionEdits(`> ${SKILL} <`), [{ start: 2, end: 48, text: "" }]);
});

test("requestProjectionEdits: a skill block with an upper-case tag and an attribute", () => {
  const text = '<SKILL v="1"><name>foo</name><path>/p</path></SKILL >';
  assert.deepEqual(requestProjectionEdits(text), [{ start: 0, end: 53, text: "" }]);
});

test("requestProjectionEdits: a skill block without a path is not a definition", () => {
  assert.deepEqual(requestProjectionEdits("<skill><name>foo</name></skill>"), []);
});

test("requestProjectionEdits: ambient browser state", () => {
  assert.deepEqual(requestProjectionEdits(`go ${BROWSER}`), [{ start: 3, end: 79, text: "" }]);
});

test("requestProjectionEdits: ambient browser state with a single-quoted source", () => {
  const text = "<in-app-browser-context source='ambient-ui-state'>x</in-app-browser-context>";
  assert.deepEqual(requestProjectionEdits(text), [{ start: 0, end: 76, text: "" }]);
});

test("requestProjectionEdits: browser context from another source is kept", () => {
  assert.deepEqual(requestProjectionEdits('<in-app-browser-context source="user">x</in-app-browser-context>'), []);
});

test("requestProjectionEdits: an open-page block", () => {
  const text = '<external_codex_apps_open_page url="u">x</external_codex_apps_open_page>';
  assert.deepEqual(requestProjectionEdits(text), [{ start: 0, end: 72, text: "" }]);
});

test("requestProjectionEdits: a skill invocation link is dropped", () => {
  assert.deepEqual(requestProjectionEdits("use [$foo](/a/SKILL.md) now"), [{ start: 4, end: 23, text: "" }]);
});

test("requestProjectionEdits: a skill invocation link with a fragment keeps the name when asked", () => {
  assert.deepEqual(requestProjectionEdits("[$foo:bar](/a/SKILL.md#top)", { keepInvocation: true }), [{ start: 0, end: 27, text: "$foo:bar" }]);
});

test("requestProjectionEdits: a link that does not point at SKILL.md is kept", () => {
  assert.deepEqual(requestProjectionEdits("[$foo](/a/README.md)"), []);
});

test("requestProjectionEdits: a bare invocation of a declared skill is dropped with its indentation", () => {
  const text = `${SKILL}\n  $foo args`;
  assert.deepEqual(requestProjectionEdits(text), [{ start: 0, end: 46, text: "" }, { start: 47, end: 53, text: "" }]);
});

test("requestProjectionEdits: a slash invocation of a declared skill at the end of the text", () => {
  const text = `${SKILL}\n/foo`;
  assert.deepEqual(requestProjectionEdits(text), [{ start: 0, end: 46, text: "" }, { start: 47, end: 51, text: "" }]);
});

test("requestProjectionEdits: a bare invocation is kept when the invocation is requested", () => {
  assert.deepEqual(requestProjectionEdits(`${SKILL}\n$foo args`, { keepInvocation: true }), [{ start: 0, end: 46, text: "" }]);
});

test("requestProjectionEdits: a longer word that starts with a declared name is kept", () => {
  assert.deepEqual(requestProjectionEdits(`${SKILL}\n$foobar`), [{ start: 0, end: 46, text: "" }]);
});

test("requestProjectionEdits: an invocation of an undeclared skill is kept", () => {
  assert.deepEqual(requestProjectionEdits("$foo args"), []);
});

test("requestProjectionEdits: a declared name in the middle of a line is kept", () => {
  assert.deepEqual(requestProjectionEdits(`${SKILL}\nplease $foo`), [{ start: 0, end: 46, text: "" }]);
});

test("requestProjectionEdits: an invocation link inside a skill block merges into the block", () => {
  const text = "<skill><name>foo</name><path>/p</path>[$foo](/a/SKILL.md)</skill>";
  assert.deepEqual(requestProjectionEdits(text), [{ start: 0, end: 65, text: "" }]);
});

test("requestProjectionEdits: a kept invocation inside a skill block is skipped", () => {
  const text = "<skill><name>foo</name><path>/p</path>[$foo](/a/SKILL.md)</skill>";
  assert.deepEqual(requestProjectionEdits(text, { keepInvocation: true }), [{ start: 0, end: 65, text: "" }]);
});

test("requestProjectionEdits: a kept invocation link outside any block", () => {
  assert.deepEqual(requestProjectionEdits(`[$foo](/a/SKILL.md) ${SKILL}`, { keepInvocation: true }), [
    { start: 0, end: 19, text: "$foo" },
    { start: 20, end: 66, text: "" },
  ]);
});

test("requestProjectionEdits: partially overlapping removals merge into one range", () => {
  const text = '<skill><name>a</name><path>p</path><in-app-browser-context source="ambient-ui-state"></skill></in-app-browser-context>';
  assert.deepEqual(requestProjectionEdits(text), [{ start: 0, end: 118, text: "" }]);
});

test("requestProjectionEdits: edits found out of order are returned sorted", () => {
  assert.deepEqual(requestProjectionEdits(`[$foo](/a/SKILL.md) ${SKILL}`), [
    { start: 0, end: 19, text: "" },
    { start: 20, end: 66, text: "" },
  ]);
});

test("projectTextSlice: no edits", () => {
  assert.equal(projectTextSlice("abcdef", 1, 4, []), "bcd");
});

test("projectTextSlice: an empty window", () => {
  assert.equal(projectTextSlice("abcdef", 2, 2, [{ start: 0, end: 6, text: "X" }]), "");
});

test("projectTextSlice: an edit fully inside the window", () => {
  assert.equal(projectTextSlice("abcdef", 0, 6, [{ start: 2, end: 4, text: "XY" }]), "abXYef");
});

test("projectTextSlice: a removal inside the window", () => {
  assert.equal(projectTextSlice("abcdef", 0, 6, [{ start: 2, end: 4, text: "" }]), "abef");
});

test("projectTextSlice: an edit that ends at the window start is ignored", () => {
  assert.equal(projectTextSlice("abcdef", 2, 6, [{ start: 0, end: 2, text: "X" }]), "cdef");
});

test("projectTextSlice: an edit that starts at the window end is ignored", () => {
  assert.equal(projectTextSlice("abcdef", 0, 4, [{ start: 4, end: 6, text: "X" }]), "abcd");
});

test("projectTextSlice: an edit that straddles the window start drops its replacement", () => {
  assert.equal(projectTextSlice("abcdef", 3, 6, [{ start: 1, end: 4, text: "X" }]), "ef");
});

test("projectTextSlice: an edit that straddles the window end keeps its replacement and stops", () => {
  assert.equal(projectTextSlice("abcdef", 0, 3, [{ start: 2, end: 5, text: "X" }]), "abX");
});

test("projectTextSlice: an edit that covers the whole window", () => {
  assert.equal(projectTextSlice("abcdef", 2, 4, [{ start: 0, end: 6, text: "X" }]), "");
});

test("projectTextSlice: several edits in order", () => {
  const edits = [{ start: 1, end: 2, text: "-" }, { start: 3, end: 5, text: "" }];
  assert.equal(projectTextSlice("abcdef", 0, 6, edits), "a-cf");
});
