import test, { assert } from "./support/test.mjs";
import { buildMemoryIndex, documentIndex, indexRequestText, matchingTopicTerms, shortText, validDate } from "../src/shared/memory-index.ts";

const EVIDENCE = "historical record; inspect the document before relying on it";
const SKILL = "<skill><name>foo</name><path>/p</path></skill>";

// buildMemoryIndex の戻り値の既定値。テストごとに違う項目だけを重ねる。
const built = (overrides = {}) => ({ version: 1, title: "保存された記録", description: "", sections: [], recallable: false, sourceKind: "conversation", ...overrides });
// documentIndex の戻り値の既定値（未定義の項目も含む）。
const entry = (overrides = {}) => ({
  id: "", containerTag: undefined, topics: [], provenance: undefined,
  version: 1, title: "保存された記録", description: "", sections: [], recallable: false, sourceKind: "historical-document",
  createdAt: undefined, updatedAt: undefined, sourceUpdatedAt: undefined,
  sessionId: undefined, turn: undefined, part: undefined, parts: undefined,
  consolidation: false, sourceMemoryIds: [], consolidationCreatedAt: undefined, evidence: EVIDENCE, ...overrides,
});
const savedDocument = (memoryIndex, extra = {}) => ({ id: "d", metadata: { memoryIndex: { version: 1, title: "T", ...memoryIndex } }, ...extra });
const descriptionOf = (request) => buildMemoryIndex({ request }).description;
const degradedTitle = (description) => documentIndex(savedDocument({ description, sourceKind: "conversation" })).description;
const provenanceOf = (document) => documentIndex(document).provenance;

// ---- indexRequestText ----

test("indexRequestText: a plain request", () => {
  assert.equal(indexRequestText("Please fix the build"), "Please fix the build");
});

test("indexRequestText: a nullish request", () => {
  assert.equal(indexRequestText(undefined), "");
});

test("indexRequestText: a question reply becomes the chosen answer first", () => {
  const text = '<send_user_message_question_reply>[{"question":"Which?","answer":"Yes"}]</send_user_message_question_reply>';
  assert.equal(indexRequestText(text), "回答: Yes（質問: Which?）");
});

test("indexRequestText: several replies are joined and whitespace is collapsed", () => {
  const text = '<send_user_message_question_reply>[{"question":" A \\n b ","answer":" 1  2 "},{"question":"C","answer":""}]</send_user_message_question_reply>';
  assert.equal(indexRequestText(text), "回答: 1 2（質問: A b） / 回答: （質問: C）");
});

test("indexRequestText: a question reply that is not JSON is kept", () => {
  const text = "<send_user_message_question_reply>not json</send_user_message_question_reply>";
  assert.equal(indexRequestText(text), text);
});

test("indexRequestText: a question reply that is not an array is kept", () => {
  const text = '<send_user_message_question_reply>{"question":"Q","answer":"A"}</send_user_message_question_reply>';
  assert.equal(indexRequestText(text), text);
});

test("indexRequestText: an empty reply array is kept", () => {
  const text = "<send_user_message_question_reply>[]</send_user_message_question_reply>";
  assert.equal(indexRequestText(text), text);
});

test("indexRequestText: a reply with a blank question is kept", () => {
  const text = '<send_user_message_question_reply>[{"question":"  ","answer":"A"}]</send_user_message_question_reply>';
  assert.equal(indexRequestText(text), text);
});

test("indexRequestText: a reply whose answer is not a string is kept", () => {
  const text = '<send_user_message_question_reply>[{"question":"Q","answer":1}]</send_user_message_question_reply>';
  assert.equal(indexRequestText(text), text);
});

test("indexRequestText: a null entry among the replies keeps the whole wrapper", () => {
  const text = '<send_user_message_question_reply>[{"question":"Q","answer":"A"},null]</send_user_message_question_reply>';
  assert.equal(indexRequestText(text), text);
});

test("indexRequestText: ambient browser state is projected away", () => {
  const text = 'a <in-app-browser-context source="ambient-ui-state">x</in-app-browser-context> b';
  assert.equal(indexRequestText(text), "a  b");
});

// 先に別の投影で外側の開始タグが整うブロックは、indexRequestText の2段目だけが除く（デッドコードではない）。
test("indexRequestText: ambient browser state exposed only after a skill block is projected away", () => {
  const text = 'a <in-app-browser-context <skill x><name>n</name><path>p</path>z</skill> source="ambient-ui-state">x</in-app-browser-context> b';
  assert.equal(indexRequestText(text), "a \n b");
});

// ---- matchingTopicTerms ----

test("matchingTopicTerms: no terms", () => {
  assert.deepEqual(matchingTopicTerms("React Router", []), []);
});

test("matchingTopicTerms: a whole word in a different case", () => {
  assert.deepEqual(matchingTopicTerms("Learning React today", ["REACT"]), ["REACT"]);
});

test("matchingTopicTerms: a term that is only the start of a longer word", () => {
  assert.deepEqual(matchingTopicTerms("reactive streams", ["react"]), []);
});

test("matchingTopicTerms: a term that is only the end of a longer word", () => {
  assert.deepEqual(matchingTopicTerms("typescript", ["script"]), []);
});

test("matchingTopicTerms: a later whole-word occurrence after a fragment", () => {
  assert.deepEqual(matchingTopicTerms("xreact react", ["react"]), ["react"]);
});

test("matchingTopicTerms: a versionless .NET matches .NET8", () => {
  assert.deepEqual(matchingTopicTerms(".NET8 migration", [".net"]), [".net"]);
});

test("matchingTopicTerms: a term that ends in a digit rejects a longer number", () => {
  assert.deepEqual(matchingTopicTerms("net80", ["net8"]), []);
});

test("matchingTopicTerms: a term that ends in a digit accepts a following space", () => {
  assert.deepEqual(matchingTopicTerms("net8 core", ["net8"]), ["net8"]);
});

test("matchingTopicTerms: a term that ends in a letter rejects a following letter", () => {
  assert.deepEqual(matchingTopicTerms("netx", ["net"]), []);
});

test("matchingTopicTerms: separators compare equal to spaces", () => {
  assert.deepEqual(matchingTopicTerms("my-project_x", ["my.project"]), ["my.project"]);
});

test("matchingTopicTerms: full-width letters are normalized", () => {
  assert.deepEqual(matchingTopicTerms("ＲＥＡＣＴ", ["react"]), ["react"]);
});

test("matchingTopicTerms: a Japanese term matches inside a word", () => {
  assert.deepEqual(matchingTopicTerms("日本語の記憶検索", ["記憶"]), ["記憶"]);
});

test("matchingTopicTerms: a mixed-script term uses a plain substring match", () => {
  assert.deepEqual(matchingTopicTerms("xreact入門y", ["react入門"]), ["react入門"]);
});

test("matchingTopicTerms: an empty term matches everything", () => {
  assert.deepEqual(matchingTopicTerms("anything", [""]), [""]);
});

test("matchingTopicTerms: matching terms keep their order and non-matches are dropped", () => {
  assert.deepEqual(matchingTopicTerms("alpha beta gamma", ["gamma", "delta", "alpha"]), ["gamma", "alpha"]);
});

// ---- shortText ----

test("shortText: a non-string value", () => {
  assert.equal(shortText(12), "");
});

test("shortText: whitespace is collapsed and tags are removed", () => {
  assert.equal(shortText("  a \n <b>bold</b>   c "), "a bold c");
});

test("shortText: text exactly at the limit", () => {
  assert.equal(shortText("abcde", 5), "abcde");
});

test("shortText: text one over the limit", () => {
  assert.equal(shortText("abcdef", 5), "abcd…");
});

test("shortText: trailing spaces before the ellipsis are trimmed", () => {
  assert.equal(shortText("abc def ghi", 5), "abc…");
});

test("shortText: a surrogate pair is not split", () => {
  assert.equal(shortText("a\u{1F600}b", 3), "a…");
});

test("shortText: the default limit is 160", () => {
  assert.equal(shortText("x".repeat(161)), `${"x".repeat(159)}…`);
});

// ---- validDate ----

test("validDate: an ISO timestamp", () => {
  assert.equal(validDate("2026-01-02T03:04:05Z"), "2026-01-02T03:04:05Z");
});

test("validDate: a date without a time", () => {
  assert.equal(validDate("2026-01-02"), undefined);
});

test("validDate: a timestamp with an impossible month", () => {
  assert.equal(validDate("2026-13-02T00:00:00Z"), undefined);
});

test("validDate: a non-string value", () => {
  assert.equal(validDate(1767225600000), undefined);
});

// ---- buildMemoryIndex ----

test("buildMemoryIndex: no input", () => {
  assert.deepEqual(buildMemoryIndex(), built());
});

test("buildMemoryIndex: a title and a request", () => {
  assert.deepEqual(buildMemoryIndex({ title: "Fix login", request: "Please fix the login bug" }), built({ title: "Fix login", description: "Please fix the login bug", recallable: true }));
});

test("buildMemoryIndex: a title of a single letter is replaced by the request", () => {
  assert.equal(buildMemoryIndex({ title: "s", request: "Real request" }).title, "Real request");
});

test("buildMemoryIndex: the generic Codex task title is replaced by the request", () => {
  assert.equal(buildMemoryIndex({ title: "codex task", request: "Real request" }).title, "Real request");
});

test("buildMemoryIndex: a hexadecimal Memory title is replaced by the request", () => {
  assert.equal(buildMemoryIndex({ title: "Memory 0a1b2c", request: "Real request" }).title, "Real request");
});

test("buildMemoryIndex: a Memory title that is not hexadecimal is kept", () => {
  assert.equal(buildMemoryIndex({ title: "Memory xyz", request: "Real request" }).title, "Memory xyz");
});

test("buildMemoryIndex: a title is projected and stripped of tags", () => {
  assert.equal(buildMemoryIndex({ title: "[$foo](/a/SKILL.md) <b>Deploy</b>", request: "r" }).title, "Deploy");
});

test("buildMemoryIndex: a response alone supplies the title and description but is not recallable", () => {
  assert.deepEqual(buildMemoryIndex({ response: "First line of the answer" }), built({ title: "First line of the answer", description: "First line of the answer" }));
});

test("buildMemoryIndex: only the text after the last current-request marker is used", () => {
  const request = "### Current user request\nold\n### Current user request\nDo the thing";
  assert.equal(descriptionOf(request), "Do the thing");
});

test("buildMemoryIndex: a heading line is skipped", () => {
  assert.equal(descriptionOf("# Title\nreal"), "real");
});

test("buildMemoryIndex: a fenced code block is skipped", () => {
  assert.equal(descriptionOf("```\ncode\n```\nreal"), "real");
});

test("buildMemoryIndex: a thread link line is skipped", () => {
  assert.equal(descriptionOf("[Thread](thread://abc)\nreal"), "real");
});

test("buildMemoryIndex: a Codex link line is skipped", () => {
  assert.equal(descriptionOf("[Thread](codex://abc)\nreal"), "real");
});

test("buildMemoryIndex: a metadata line is skipped", () => {
  assert.equal(descriptionOf("Session: 3\nreal"), "real");
});

test("buildMemoryIndex: a rollout path line is skipped", () => {
  assert.equal(descriptionOf("rollout_summaries/x.md\nreal"), "real");
});

test("buildMemoryIndex: a section label line is skipped", () => {
  assert.equal(descriptionOf("User request\nreal"), "real");
});

test("buildMemoryIndex: a bare version line is skipped", () => {
  assert.equal(descriptionOf("v12\nreal"), "real");
});

test("buildMemoryIndex: a line that starts with a tag is skipped", () => {
  assert.equal(descriptionOf("<tag>\nreal"), "real");
});

test("buildMemoryIndex: a Codex marker line is skipped", () => {
  assert.equal(descriptionOf(":codex-x\nreal"), "real");
});

test("buildMemoryIndex: a double-colon line is skipped", () => {
  assert.equal(descriptionOf("::x\nreal"), "real");
});

test("buildMemoryIndex: a bullet marker is removed", () => {
  assert.equal(descriptionOf("- item"), "item");
});

test("buildMemoryIndex: a numbered marker with a parenthesis is removed", () => {
  assert.equal(descriptionOf("2) item"), "item");
});

test("buildMemoryIndex: a quote marker is removed", () => {
  assert.equal(descriptionOf("> item"), "item");
});

test("buildMemoryIndex: a markdown link keeps only its text", () => {
  assert.equal(descriptionOf("see [docs](http://x/y) now"), "see docs now");
});

test("buildMemoryIndex: emphasis and code marks are removed", () => {
  assert.equal(descriptionOf("use *bold* and `code`"), "use bold and code");
});

test("buildMemoryIndex: a description label is removed", () => {
  assert.equal(descriptionOf("Description: the body"), "the body");
});

test("buildMemoryIndex: a bullet with nothing after it is dropped", () => {
  assert.equal(descriptionOf("-  \nreal"), "real");
});

test("buildMemoryIndex: a lone greeting line is skipped", () => {
  assert.equal(descriptionOf("ゆーくん、\nreal"), "real");
});

test("buildMemoryIndex: a lone thanks line is skipped", () => {
  assert.equal(descriptionOf("ありがとう。\nreal"), "real");
});

test("buildMemoryIndex: a lone acknowledgement line is skipped", () => {
  assert.equal(descriptionOf("了解です\nreal"), "real");
});

test("buildMemoryIndex: a greeting that carries more text is kept", () => {
  assert.equal(descriptionOf("ありがとう、助かった"), "ありがとう、助かった");
});

test("buildMemoryIndex: a short follow-up with a detailed response becomes a continuation", () => {
  assert.deepEqual(buildMemoryIndex({ title: "Task", request: "はい", response: "## Result\nDone" }),
    built({ title: "Task", description: "Taskの継続結果・詳細", sections: ["Result"], recallable: true }));
});

test("buildMemoryIndex: a continuation without a title uses a generic label", () => {
  assert.equal(buildMemoryIndex({ request: "OK!", response: "## Result\nDone" }).description, "作業の継続結果・詳細");
});

test("buildMemoryIndex: a polite acknowledgement counts as a short follow-up", () => {
  assert.equal(buildMemoryIndex({ request: "了解しました。", response: "## Result\nDone" }).description, "作業の継続結果・詳細");
});

test("buildMemoryIndex: a short follow-up with a short response is not recallable", () => {
  assert.deepEqual(buildMemoryIndex({ request: "はい", response: "ok" }), built({ title: "はい", description: "はい" }));
});

test("buildMemoryIndex: a response of 160 characters is detailed", () => {
  assert.equal(buildMemoryIndex({ request: "はい", response: "a".repeat(160) }).recallable, true);
});

test("buildMemoryIndex: a response of 159 characters is not detailed", () => {
  assert.equal(buildMemoryIndex({ request: "はい", response: "a".repeat(159) }).recallable, false);
});

test("buildMemoryIndex: headings up to level four become sections", () => {
  assert.deepEqual(buildMemoryIndex({ request: "r", response: "# One\n## Two\n### Three\n#### Four" }).sections, ["One", "Two", "Three", "Four"]);
});

test("buildMemoryIndex: a level-five heading is not a section", () => {
  assert.deepEqual(buildMemoryIndex({ request: "r", response: "##### Five" }).sections, []);
});

test("buildMemoryIndex: duplicate headings collapse and only four sections are kept", () => {
  assert.deepEqual(buildMemoryIndex({ request: "r", response: "# A\n# A\n# B\n# C\n# D\n# E" }).sections, ["A", "B", "C", "D"]);
});

test("buildMemoryIndex: a long heading is shortened to 60 characters", () => {
  assert.deepEqual(buildMemoryIndex({ request: "r", response: `# ${"x".repeat(70)}` }).sections, [`${"x".repeat(59)}…`]);
});

test("buildMemoryIndex: a heading that is empty after cleanup is dropped", () => {
  assert.deepEqual(buildMemoryIndex({ request: "r", response: "# \n# Kept" }).sections, ["Kept"]);
});

test("buildMemoryIndex: a heading link keeps its text", () => {
  assert.deepEqual(buildMemoryIndex({ request: "r", response: "# [Doc](u) x" }).sections, ["Doc x"]);
});

test("buildMemoryIndex: a bare skill invocation with a detailed response is recallable", () => {
  assert.deepEqual(buildMemoryIndex({ request: `${SKILL}\n$foo`, response: "## Plan\nDo it" }),
    built({ title: "Do it", description: "Do it", sections: ["Plan"], recallable: true }));
});

test("buildMemoryIndex: a bare skill invocation with a short response is not recallable", () => {
  assert.equal(buildMemoryIndex({ request: `${SKILL}\n$foo`, response: "short" }).recallable, false);
});

test("buildMemoryIndex: a long title is shortened to 100 characters", () => {
  assert.equal(buildMemoryIndex({ title: "t".repeat(150), request: "r" }).title, `${"t".repeat(99)}…`);
});

test("buildMemoryIndex: a long request is shortened to 180 characters", () => {
  assert.equal(buildMemoryIndex({ request: "d".repeat(200) }).description, `${"d".repeat(179)}…`);
});

test("buildMemoryIndex: a question reply request is recallable", () => {
  const request = '<send_user_message_question_reply>[{"question":"Q?","answer":"Yes"}]</send_user_message_question_reply>';
  assert.deepEqual(buildMemoryIndex({ request }), built({ title: "回答: Yes（質問: Q?）", description: "回答: Yes（質問: Q?）", recallable: true }));
});

test("buildMemoryIndex: a valid source timestamp and a custom source kind", () => {
  assert.deepEqual(buildMemoryIndex({ request: "r", sourceUpdatedAt: "2026-01-02T03:04:05Z", sourceKind: "organization" }),
    built({ title: "r", description: "r", recallable: true, sourceKind: "organization", sourceUpdatedAt: "2026-01-02T03:04:05Z" }));
});

test("buildMemoryIndex: an invalid source timestamp is left out", () => {
  assert.equal(Object.hasOwn(buildMemoryIndex({ request: "r", sourceUpdatedAt: "yesterday" }), "sourceUpdatedAt"), false);
});

// ---- documentIndex: saved index ----

test("documentIndex: a saved index is rebuilt with its saved sections", () => {
  const document = savedDocument({ title: "Fix login", description: "Please fix the login bug", sourceKind: "conversation", recallable: true, sections: ["A", "B"] });
  assert.deepEqual(documentIndex(document), entry({ id: "d", title: "Fix login", description: "Please fix the login bug", sections: ["A", "B"], recallable: true, sourceKind: "conversation" }));
});

test("documentIndex: a saved index of another version is ignored", () => {
  const document = { id: "d", metadata: { memoryIndex: { version: 2, title: "T", description: "saved" } } };
  assert.deepEqual(documentIndex(document), entry({ id: "d" }));
});

test("documentIndex: saved sections that are not an array are ignored", () => {
  assert.deepEqual(documentIndex(savedDocument({ description: "d", sections: "A" })).sections, []);
});

test("documentIndex: saved sections keep only the first four strings", () => {
  const sections = ["a", 1, "b", "c", "d", "e"];
  assert.deepEqual(documentIndex(savedDocument({ description: "d", sections })).sections, ["a", "b", "c", "d"]);
});

test("documentIndex: a saved section is shortened to 60 characters", () => {
  assert.deepEqual(documentIndex(savedDocument({ description: "d", sections: ["x".repeat(70)] })).sections, [`${"x".repeat(59)}…`]);
});

test("documentIndex: a saved recallable false wins", () => {
  assert.equal(documentIndex(savedDocument({ description: "Real", recallable: false })).recallable, false);
});

test("documentIndex: a saved recallable true with no description wins", () => {
  assert.equal(documentIndex(savedDocument({ description: "", recallable: true })).recallable, true);
});

test("documentIndex: a saved recallable true from an organization wins over a short follow-up", () => {
  assert.equal(documentIndex(savedDocument({ description: "はい", sourceKind: "organization", recallable: true })).recallable, true);
});

test("documentIndex: a saved recallable true from a conversation does not override a short follow-up", () => {
  assert.equal(documentIndex(savedDocument({ description: "はい", sourceKind: "conversation", recallable: true })).recallable, false);
});

test("documentIndex: a saved source timestamp is kept", () => {
  assert.equal(documentIndex(savedDocument({ description: "d", sourceUpdatedAt: "2026-01-02T03:04:05Z" })).sourceUpdatedAt, "2026-01-02T03:04:05Z");
});

test("documentIndex: a degraded skill description is replaced by the saved title", () => {
  assert.equal(degradedTitle("<skill>x"), "T");
});

test("documentIndex: a degraded name description is replaced by the saved title", () => {
  assert.equal(degradedTitle("<name>x"), "T");
});

test("documentIndex: a degraded path description is replaced by the saved title", () => {
  assert.equal(degradedTitle("<path>x"), "T");
});

test("documentIndex: a degraded open-page description is replaced by the saved title", () => {
  assert.equal(degradedTitle("<external_codex_apps_open_page u>"), "T");
});

test("documentIndex: a degraded ambient-state description is replaced by the saved title", () => {
  assert.equal(degradedTitle("This block is automatically supplied ambient UI state"), "T");
});

test("documentIndex: a description that embeds ambient browser state is replaced by the saved title", () => {
  assert.equal(degradedTitle('text <in-app-browser-context source="ambient-ui-state"> more'), "T");
});

test("documentIndex: a degraded question-reply description is replaced by the saved title", () => {
  assert.equal(degradedTitle("<send_user_message_question_reply>x"), "T");
});

test("documentIndex: a degraded raw question payload description is replaced by the saved title", () => {
  assert.equal(degradedTitle('[ {"questionItemId": 1, "tool": "request_user_input_async"} ]'), "T");
});

test("documentIndex: a raw payload without the tool name is not degraded", () => {
  assert.equal(degradedTitle('[ {"questionItemId": 1} ]'), '[ {"questionItemId": 1} ]');
});

test("documentIndex: a degraded description is recovered from the stored request", () => {
  const document = savedDocument({ description: "<skill>x", sourceKind: "conversation" }, { content: "### User request\nReal request\n### Final assistant response\nAnswer" });
  assert.deepEqual(documentIndex(document), entry({ id: "d", title: "T", description: "Real request", recallable: true, sourceKind: "conversation" }));
});

test("documentIndex: a degraded description is recovered from the section that matches the terms", () => {
  const content = "# Alpha\n### User request\nA request\n# Beta\n### User request\nB request";
  assert.equal(documentIndex(savedDocument({ description: "<skill>x" }, { content }), undefined, ["beta"]).description, "B request");
});

test("documentIndex: a degraded description is recovered from the whole text when no heading matches", () => {
  const content = "# Alpha\n### User request\nA request\n# Beta\n### User request\nB request";
  assert.equal(documentIndex(savedDocument({ description: "<skill>x" }, { content }), undefined, ["gamma"]).description, "A request");
});

test("documentIndex: a degraded description is recovered from memory text when content is absent", () => {
  assert.equal(documentIndex(savedDocument({ description: "<skill>x" }, { memory: "### User request\nFrom memory" })).description, "From memory");
});

test("documentIndex: a degraded description is recovered from summary text when content and memory are absent", () => {
  assert.equal(documentIndex(savedDocument({ description: "<skill>x" }, { summary: "### User request\nFrom summary" })).description, "From summary");
});

// ---- documentIndex: unsaved document ----

test("documentIndex: an empty document", () => {
  assert.deepEqual(documentIndex({}), entry());
});

test("documentIndex: a document with a null metadata", () => {
  assert.deepEqual(documentIndex({ metadata: null }), entry());
});

test("documentIndex: a document whose metadata is not an object", () => {
  assert.deepEqual(documentIndex({ metadata: "text" }), entry());
});

test("documentIndex: a request and response in the stored text", () => {
  const content = "# Task title\n### User request\nPlease fix it\n### Final assistant response\n## Result\nDone.";
  assert.deepEqual(documentIndex({ id: "d", content }), entry({ id: "d", title: "Task title", description: "Please fix it", sections: ["Result"], recallable: true }));
});

test("documentIndex: the metadata title wins", () => {
  assert.equal(documentIndex({ metadata: { title: "Meta" }, title: "Doc", content: "# H\nline" }).title, "Meta");
});

test("documentIndex: the document title is used when it is not a Memory placeholder", () => {
  assert.equal(documentIndex({ title: "Doc", content: "# H\nline" }).title, "Doc");
});

test("documentIndex: a Memory placeholder title falls back to the heading", () => {
  assert.equal(documentIndex({ title: "Memory 0a1b", content: "# Heading\nline" }).title, "Heading");
});

test("documentIndex: an imported heading loses its prefix and the request comes from the first line", () => {
  assert.deepEqual(documentIndex({ content: "# Codex saved memory import: Deploy notes\nsome line" }), entry({ title: "Deploy notes", description: "some line", recallable: true }));
});

test("documentIndex: the first non-import heading names the document", () => {
  assert.equal(documentIndex({ content: "# Codex saved memory import: Imported\n## Real heading\nline" }).title, "Real heading");
});

test("documentIndex: a description line is the request when no user-request section exists", () => {
  assert.equal(documentIndex({ content: "# H\ndescription: From the label\nother" }).description, "From the label");
});

test("documentIndex: plain text without a heading or title is not recallable", () => {
  assert.equal(documentIndex({ content: "just text" }).recallable, false);
});

test("documentIndex: plain text with a metadata title is recallable", () => {
  assert.equal(documentIndex({ metadata: { title: "T" }, content: "just text" }).recallable, true);
});

test("documentIndex: plain text under a heading is recallable", () => {
  assert.equal(documentIndex({ content: "# H\njust text" }).recallable, true);
});

test("documentIndex: the memory text is used when content is absent", () => {
  assert.equal(documentIndex({ memory: "# H\njust text" }).description, "just text");
});

test("documentIndex: the summary text is used when content and memory are absent", () => {
  assert.equal(documentIndex({ summary: "# H\njust text" }).description, "just text");
});

test("documentIndex: a conversation type is a conversation source", () => {
  assert.equal(documentIndex({ metadata: { type: "conversation" } }).sourceKind, "conversation");
});

test("documentIndex: terms select the matching section of the stored text", () => {
  const content = "# Alpha\ndescription: first\n# Beta\ndescription: second";
  assert.deepEqual(documentIndex({ content }, undefined, ["beta"]).description, "second");
});

test("documentIndex: no terms keep the whole stored text", () => {
  const content = "# Alpha\ndescription: first\n# Beta\ndescription: second";
  assert.equal(documentIndex({ content }).description, "first");
});

test("documentIndex: a section ends at the next heading of the same or higher level", () => {
  const content = "# Alpha\ndescription: a\n## Beta\ndescription: b\n### Deep\nx\n## Gamma\ndescription: c";
  assert.equal(documentIndex({ content }, undefined, ["beta"]).title, "Beta");
});

test("documentIndex: a section keeps its deeper headings", () => {
  const content = "# Alpha\ndescription: a\n## Beta\ndescription: b\n### Deep\nx\n## Gamma\ndescription: c";
  assert.equal(documentIndex({ content }, undefined, ["beta"]).description, "b");
});

test("documentIndex: the first of equally matching sections wins", () => {
  const content = "# One topic\ndescription: first\n# Two topic\ndescription: second";
  assert.equal(documentIndex({ content }, undefined, ["topic"]).description, "first");
});

test("documentIndex: the section with more matching terms wins", () => {
  const content = "# Alpha\ndescription: first\n# Alpha Beta\ndescription: second";
  assert.equal(documentIndex({ content }, undefined, ["alpha", "beta"]).description, "second");
});

test("documentIndex: an import heading is not matched against the terms", () => {
  const content = "# Codex saved memory import: beta\ndescription: first\n# Other\ndescription: second";
  assert.equal(documentIndex({ content }, undefined, ["beta"]).description, "first");
});

test("documentIndex: terms that match no heading keep the whole stored text", () => {
  const content = "# Alpha\ndescription: first\n# Beta\ndescription: second";
  assert.equal(documentIndex({ content }, undefined, ["gamma"]).description, "first");
});

// ---- documentIndex: source timestamps ----

test("documentIndex: the source timestamp wins over the other metadata dates", () => {
  const metadata = { sourceTimestamp: "2026-01-01T00:00:00Z", sourceUpdatedAt: "2026-02-01T00:00:00Z", completedAt: "2026-03-01T00:00:00Z" };
  assert.equal(documentIndex({ metadata }).sourceUpdatedAt, "2026-01-01T00:00:00Z");
});

test("documentIndex: an invalid source timestamp falls through to the updated date", () => {
  const metadata = { sourceTimestamp: "bad", sourceUpdatedAt: "2026-02-01T00:00:00Z" };
  assert.equal(documentIndex({ metadata }).sourceUpdatedAt, "2026-02-01T00:00:00Z");
});

test("documentIndex: the completion date is used last among the metadata dates", () => {
  assert.equal(documentIndex({ metadata: { completedAt: "2026-03-01T00:00:00Z" } }).sourceUpdatedAt, "2026-03-01T00:00:00Z");
});

test("documentIndex: a single updated_at line in the stored text is the original date", () => {
  assert.equal(documentIndex({ content: "updated_at: 2026-04-01T00:00:00Z\nline" }).sourceUpdatedAt, "2026-04-01T00:00:00Z");
});

test("documentIndex: the same updated_at date repeated is still one date", () => {
  assert.equal(documentIndex({ content: "updated_at: 2026-04-01T00:00:00Z\nline\nupdated_at: 2026-04-01T00:00:00Z" }).sourceUpdatedAt, "2026-04-01T00:00:00Z");
});

test("documentIndex: two different updated_at dates give no original date", () => {
  assert.equal(documentIndex({ content: "updated_at: 2026-04-01T00:00:00Z\nupdated_at: 2026-05-01T00:00:00Z" }).sourceUpdatedAt, undefined);
});

// ---- documentIndex: identity, container, topics ----

test("documentIndex: a numeric id becomes a string", () => {
  assert.equal(documentIndex({ id: 7 }).id, "7");
});

test("documentIndex: the document container wins over the list and the fallback", () => {
  assert.equal(documentIndex({ containerTag: "own", containerTags: ["list"] }, "fallback").containerTag, "own");
});

test("documentIndex: the first listed container wins over the fallback", () => {
  assert.equal(documentIndex({ containerTags: ["list", "second"] }, "fallback").containerTag, "list");
});

test("documentIndex: the fallback container is used last", () => {
  assert.equal(documentIndex({}, "fallback").containerTag, "fallback");
});

test("documentIndex: document topics are trimmed, deduplicated and filtered", () => {
  assert.deepEqual(documentIndex({ topics: [" a ", "a", "", "  ", 5, "b"], topic: "x", metadata: { topics: ["y"] } }).topics, ["a", "b"]);
});

test("documentIndex: a single topic string is used when no topic list exists", () => {
  assert.deepEqual(documentIndex({ topic: " solo ", metadata: { topics: ["y"] } }).topics, ["solo"]);
});

test("documentIndex: metadata topics are used last", () => {
  assert.deepEqual(documentIndex({ metadata: { topics: ["y", "y"] } }).topics, ["y"]);
});

// ---- documentIndex: provenance ----

test("documentIndex: a project name alone", () => {
  assert.deepEqual(provenanceOf({ metadata: { project: " P " } }), { containerTag: undefined, projectId: undefined, project: "P", filepath: undefined });
});

test("documentIndex: a provided project id wins over the metadata project id", () => {
  assert.equal(provenanceOf({ provenance: { projectId: " given " }, metadata: { sm_project_id: "meta" } }).projectId, "given");
});

test("documentIndex: the metadata project id is the fallback", () => {
  assert.equal(provenanceOf({ metadata: { sm_project_id: " meta " } }).projectId, "meta");
});

test("documentIndex: a provided container wins over the document container", () => {
  assert.equal(provenanceOf({ containerTag: "own", provenance: { containerTag: " given " } }).containerTag, "given");
});

test("documentIndex: the document container is the provenance fallback", () => {
  assert.deepEqual(provenanceOf({ containerTag: "own" }), { containerTag: "own", projectId: undefined, project: undefined, filepath: undefined });
});

test("documentIndex: a provided file path wins over the metadata file path", () => {
  assert.equal(provenanceOf({ provenance: { filepath: " given.md " }, metadata: { filepath: "meta.md" } }).filepath, "given.md");
});

test("documentIndex: the metadata file path is the fallback", () => {
  assert.equal(provenanceOf({ metadata: { filepath: " meta.md " } }).filepath, "meta.md");
});

test("documentIndex: blank provenance values are ignored", () => {
  assert.equal(provenanceOf({ provenance: { projectId: " ", containerTag: "", filepath: " " }, metadata: { project: " ", sm_project_id: "", filepath: " " } }), undefined);
});

test("documentIndex: a null provenance is ignored", () => {
  assert.equal(provenanceOf({ provenance: null }), undefined);
});

// ---- documentIndex: consolidation, dates, counters, excerpt ----

test("documentIndex: a consolidation lists its trimmed unique source ids", () => {
  const metadata = { sm_consolidation: true, sourceMemoryIds: [" a ", "a", "", 3, "b"] };
  assert.deepEqual(documentIndex({ metadata }), entry({ consolidation: true, sourceMemoryIds: ["a", "b"] }));
});

test("documentIndex: source ids are ignored when the document is not a consolidation", () => {
  assert.deepEqual(documentIndex({ metadata: { sourceMemoryIds: ["a"] } }).sourceMemoryIds, []);
});

test("documentIndex: a consolidation without a source id list has no sources", () => {
  assert.deepEqual(documentIndex({ metadata: { sm_consolidation: true, sourceMemoryIds: "a" } }).sourceMemoryIds, []);
});

test("documentIndex: valid dates are kept", () => {
  const document = { createdAt: "2026-01-01T00:00:00Z", updatedAt: "2026-01-02T00:00:00Z", metadata: { consolidationCreatedAt: "2026-01-03T00:00:00Z" } };
  assert.deepEqual(documentIndex(document), entry({ createdAt: "2026-01-01T00:00:00Z", updatedAt: "2026-01-02T00:00:00Z", consolidationCreatedAt: "2026-01-03T00:00:00Z" }));
});

test("documentIndex: invalid dates are dropped", () => {
  assert.deepEqual(documentIndex({ createdAt: "x", updatedAt: 5, metadata: { consolidationCreatedAt: "2026-01-03" } }), entry());
});

test("documentIndex: a session id and integer counters are kept", () => {
  assert.deepEqual(documentIndex({ metadata: { sessionId: "s1", turn: 2, part: 0, parts: 3 } }), entry({ sessionId: "s1", turn: 2, part: 0, parts: 3 }));
});

test("documentIndex: a non-string session id and non-integer counters are dropped", () => {
  assert.deepEqual(documentIndex({ metadata: { sessionId: 5, turn: 1.5, part: "1", parts: null } }), entry());
});

test("documentIndex: a search excerpt is shortened to 240 characters", () => {
  assert.deepEqual(documentIndex({ searchExcerpt: "e".repeat(300) }), entry({ searchExcerpt: `${"e".repeat(239)}…` }));
});

test("documentIndex: a blank search excerpt is left out", () => {
  assert.equal(Object.hasOwn(documentIndex({ searchExcerpt: "  " }), "searchExcerpt"), false);
});
