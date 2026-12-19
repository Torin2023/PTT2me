import { spawnSync } from "node:child_process";
import assert from "node:assert/strict";
import test from "node:test";

test("inspect remaining advisories for build dependencies", () => {
  const result = spawnSync("npm", ["audit", "--json", "--ignore-scripts"], {encoding: "utf8"});
  const report = JSON.parse(result.stdout);
  assert.ok(report.metadata, report.error?.summary);
  for (const [name, item] of Object.entries(report.vulnerabilities)) {
    console.log("advisory", JSON.stringify([name, item.severity, item.range, item.fixAvailable, item.via.map(v => typeof v === "string" ? v : v.url)]));
  }
  console.log("audit-count", JSON.stringify(report.metadata.vulnerabilities));
});
