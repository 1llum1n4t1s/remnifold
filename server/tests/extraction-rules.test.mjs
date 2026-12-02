import test, { assert } from "./support/test.mjs";
import { EXTRACTION_BACKLOG_MAX_AHEAD_MS, extractionBacklogActive } from "../src/extraction-rules.ts";

const SCHEDULED = Date.parse("2026-03-01T00:00:00.000Z");
const at = (offsetMs) => new Date(SCHEDULED + offsetMs).toISOString();

test("extractionBacklogActive: an unset or blank deadline is off", () => {
  assert.equal(extractionBacklogActive(undefined, SCHEDULED), false);
  assert.equal(extractionBacklogActive("  ", SCHEDULED), false);
});

test("extractionBacklogActive: a scheduled time that is not a finite number is off", () => {
  assert.equal(extractionBacklogActive(at(60_000), Number.NaN), false);
  assert.equal(extractionBacklogActive(at(60_000), Number.POSITIVE_INFINITY), false);
});

test("extractionBacklogActive: a deadline after the scheduled time is on", () => {
  assert.equal(extractionBacklogActive(at(60_000), SCHEDULED), true);
});

test("extractionBacklogActive: the deadline is trimmed before it is read", () => {
  assert.equal(extractionBacklogActive(` ${at(60_000)}\n`, SCHEDULED), true);
});

for (const [name, value] of [
  ["without seconds", "2026-03-01T01:00Z"],
  ["with fractional seconds", "2026-03-01T01:00:00.123456Z"],
]) {
  test(`extractionBacklogActive: a deadline ${name} is accepted`, () => {
    assert.equal(extractionBacklogActive(value, SCHEDULED), true);
  });
}

for (const [name, value] of [
  ["a date only", "2026-03-02"],
  ["a missing Z", "2026-03-01T01:00:00"],
  ["an offset instead of Z", "2026-03-01T10:00:00+09:00"],
  ["a lowercase z", "2026-03-01T01:00:00z"],
  ["text around it", "until 2026-03-01T01:00:00Z"],
]) {
  test(`extractionBacklogActive: ${name} is off`, () => {
    assert.equal(extractionBacklogActive(value, SCHEDULED), false);
  });
}

test("extractionBacklogActive: a deadline equal to or before the scheduled time is off", () => {
  assert.equal(extractionBacklogActive(at(0), SCHEDULED), false);
  assert.equal(extractionBacklogActive(at(-1_000), SCHEDULED), false);
});

test("extractionBacklogActive: a deadline exactly seven days ahead is on", () => {
  assert.equal(extractionBacklogActive(at(EXTRACTION_BACKLOG_MAX_AHEAD_MS), SCHEDULED), true);
});

test("extractionBacklogActive: a deadline one millisecond past seven days ahead is off", () => {
  assert.equal(extractionBacklogActive(at(EXTRACTION_BACKLOG_MAX_AHEAD_MS + 1), SCHEDULED), false);
});
