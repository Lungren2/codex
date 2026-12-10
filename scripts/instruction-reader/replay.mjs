import { execFileSync } from "node:child_process";
import path from "node:path";
import { indexSource, loadCatalog, readRange } from "./reader.mjs";

// Use the parent revision. Reading a newly introduced symbol from the resulting
// patch would give the selector evidence the agent did not have before editing.
const [repo, countText = "20"] = process.argv.slice(2);
const count = Number(countText);
if (!repo || !Number.isSafeInteger(count) || count < 1 || count > 500) {
  throw new Error("Usage: node replay.mjs REPO [1-500 recent non-merge commits]");
}
function git(...args) {
  return execFileSync("git", ["-C", repo, ...args], { encoding: "utf8", maxBuffer: 64 * 1024 * 1024 });
}
const catalog = loadCatalog();
const commits = git("log", "--no-merges", "-n", String(count), "--format=%H %P").trim().split("\n");
const report = { repo: path.resolve(repo), head: git("rev-parse", "HEAD").trim(), commits: commits.length,
  modifiedFileVersions: 0, windows: 0, windowsWithFileMatch: 0, windowsWithLocalMatch: 0,
  fileRuleExposures: 0, localRuleExposures: 0, rules: {}, examples: {} };
const extensions = ["ts", "tsx", "js", "jsx", "mjs", "cjs", "mts", "cts"].map(ext => "*." + ext);
for (const commit of commits) {
  const [sha, parent] = commit.trim().split(" ");
  if (!parent) continue;
  const patch = git("-c", "core.quotePath=false", "diff", "--no-color", "--full-index", "--unified=0",
    "--no-renames", "--diff-filter=M", "--no-ext-diff", "--no-textconv", parent, sha, "--", ...extensions);
  for (const section of patch.split(/^diff --git /m).slice(1)) {
    const file = /^--- a\/(.+?)\t?$/m.exec(section)?.[1];
    const blob = /^index ([a-f0-9]+)\.\./m.exec(section)?.[1];
    if (!file || !blob || /(?:^|\/)(?:vendor|node_modules|_generated|generated|dist|build)\/|\.d\.[cm]?ts$/i.test(file)) continue;
    const hunks = [...section.matchAll(/^@@ -(\d+)(?:,\d+)? \+\d+(?:,\d+)? @@/gm)];
    if (!hunks.length) continue;
    const source = indexSource({ file, text: git("cat-file", "blob", blob), catalog });
    const allRules = new Set();
    for (const site of source.sites) {
      const ids = new Set(site.map(match => match.rule.id));
      for (const { rule } of site) {
        for (let id = rule.specializes; id; id = catalog.get(id).specializes) ids.delete(id);
      }
      for (const id of ids) allRules.add(id);
    }
    report.modifiedFileVersions++;
    for (const hunk of hunks) {
      const line = Math.max(1, Number(hunk[1]));
      const start = Math.max(1, line - 4);
      const end = Math.min(source.lines.length, line + 4);
      const read = readRange(source, start, end, 10);
      report.windows++;
      if (allRules.size) report.windowsWithFileMatch++;
      if (read.instructions.length) report.windowsWithLocalMatch++;
      report.fileRuleExposures += allRules.size;
      report.localRuleExposures += read.instructions.length;
      for (const { id, proof } of read.instructions) {
        report.rules[id] = (report.rules[id] ?? 0) + 1;
        report.examples[id] ??= { parent, file, start, end, proof };
      }
    }
  }
}
console.log(JSON.stringify(report, null, 2));
