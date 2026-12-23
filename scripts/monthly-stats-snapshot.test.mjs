import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

const script = readFileSync(new URL("./monthly-stats-snapshot.sh", import.meta.url), "utf8");
const queries = [...script.matchAll(/\$\(query "([^"]+)"/g)].map((match) => match[1]);

test("installations are counted on the ping alone", () => {
  // Every other anonymous event changes its distinct_id each day: one person
  // over twenty days would read as twenty installations.
  const counting = queries.filter((sql) => /DISTINCT distinct_id/.test(sql));
  assert.equal(counting.length, 4, "installs, daily average, countries, versions");
  for (const sql of counting) assert.match(sql, /WHERE event = 'ping' AND \$\{WINDOW\}/, sql);
});

test("the event total still counts every event", () => {
  assert.ok(queries.includes("SELECT count() FROM events WHERE ${WINDOW}"));
});

test("the documentation gives the number of queries", () => {
  const words = ["zero", "one", "two", "three", "four", "five", "six", "seven"];
  const page = readFileSync(new URL("../docs/analytics.md", import.meta.url), "utf8");
  assert.ok(page.includes(`the ${words[queries.length]} queries it runs`), `${queries.length} queries`);
});
