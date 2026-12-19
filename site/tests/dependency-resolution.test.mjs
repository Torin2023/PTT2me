import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

// Temporary candidate check. Only the package metadata is copied into the
// scratch directory. No install scripts or project commands are run there.
test("candidate build tools resolve together and preserve the Terser fix", async () => {
  const cwd = await mkdtemp(join(tmpdir(), "ptt2me-resolution-"));
  try {
    const manifest = JSON.parse(await readFile("package.json", "utf8"));
    const query = (spec) => JSON.parse(execFileSync("npm", ["view", spec, "dependencies", "--json"], { cwd, encoding: "utf8" }));
    const plugin = "1.72.3";
    const deps = query("@cloudflare/vite-plugin@" + plugin);
    console.log("plugin-pins", JSON.stringify(deps));
    const wrangler = deps.wrangler.replace(/^[~^]/, "");
    const miniflare = (deps.miniflare ?? query("wrangler@" + wrangler).miniflare).replace(/^[~^]/, "");
    Object.assign(manifest.devDependencies, {
      "@cloudflare/vite-plugin": plugin,
      wrangler,
      miniflare,
    });
    const original = await readFile("package-lock.json", "utf8");
    const before = JSON.parse(original).packages;
    await writeFile(join(cwd, "package.json"), JSON.stringify(manifest, null, 2) + "\n");
    await writeFile(join(cwd, "package-lock.json"), original);
    const flags = ["--ignore-scripts", "--no-audit", "--no-fund"];
    execFileSync("npm", ["install", "--package-lock-only", ...flags], { cwd });
    try {
      execFileSync("npm", ["audit", "fix", "--package-lock-only", "--ignore-scripts", "--no-fund"], { cwd });
    } catch (error) {
      console.log("remaining after audit fix", error.stdout.toString().slice(-2500));
    }
    execFileSync("npm", ["ci", "--dry-run", ...flags], { cwd });
    const lock = await readFile(join(cwd, "package-lock.json"), "utf8");
    const after = JSON.parse(lock).packages;
    for (const name of new Set([...Object.keys(before), ...Object.keys(after)])) {
      if (JSON.stringify(before[name]) !== JSON.stringify(after[name])) {
        console.log("npm-change", JSON.stringify([name, after[name] ?? null]));
      }
    }
    console.log("npm-order", JSON.stringify(Object.keys(after).filter(name => !(name in before))
      .map(name => [name, Object.keys(after)[Object.keys(after).indexOf(name) - 1]])));
    console.log("npm-sha256", createHash("sha256").update(lock).digest("hex"));
    assert.equal(after["node_modules/terser"].version, "5.51.4");
    assert.equal(after["node_modules/next"].version, manifest.dependencies.next);
    for (const key of ["eslint-config-next", "@vitejs/plugin-rsc", "vinext", "vite"]) {
      assert.equal(after["node_modules/" + key].version, manifest.devDependencies[key]);
    }
  } finally {
    await rm(cwd, { recursive: true, force: true });
  }
});
