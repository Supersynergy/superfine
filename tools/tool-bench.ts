// tool-bench: manifest-driven, multi-language tool benchmarks over superfine.
//
// Reads a JSON manifest of benchmark groups and drives `superfine race`
// (command groups) or `superfine http` (endpoint groups). Every command is
// preflighted against a verify predicate before it is measured, so a tool
// that stops answering is reported instead of silently timed.
//
// Usage:
//   bun tools/tool-bench.ts [--manifest MANIFEST.json] [--self-test]
//
// A manifest has shape:
//   { "api": 1,
//     "groups": [
//       { "name": "my-group", "type": "race", "runs": 5, "warmup": 1,
//         "verify": { "contains": "expected text" },   // or "regex"
//         "commands": [
//           { "id": "a", "label": "Tool A", "language": "python",
//             "cmd": "python3 bench.py" },
//           ...
//         ] },
//       { "name": "endpoints", "type": "http", "runs": 6, "warmup": 1,
//         "urls": ["http://127.0.0.1:8800/", "https://example.com"] }
//     ] }
//
// A command may be any executable in any language; it is wrapped in
// `sh -c '...'` for superfine so pipes and quoted arguments survive.
import { spawnSync } from "bun";
import { strict as assert } from "node:assert";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";

const ROOT = process.cwd();
const sf =
  process.env.SUPERFINE ??
  (existsSync(join(ROOT, "target/release/superfine"))
    ? join(ROOT, "target/release/superfine")
    : "superfine");

const quote = (s: string): string => "'" + s.replaceAll("'", "'\\''") + "'";

function run(argv: string[], timeoutMs = 180000) {
  const r = spawnSync(argv, { maxBuffer: 64 * 1024 * 1024, timeout: timeoutMs });
  if (r.error) throw r.error;
  const out = Buffer.isBuffer(r.stdout) ? r.stdout.toString() : (r.stdout ?? "");
  const err = Buffer.isBuffer(r.stderr) ? r.stderr.toString() : (r.stderr ?? "");
  return { exit: r.exitCode ?? -1, out, err };
}

function matchVerify(stdout: string, verify: { contains?: string; regex?: string }) {
  if (verify.contains != null) return stdout.includes(verify.contains);
  if (verify.regex != null) return new RegExp(verify.regex).test(stdout);
  return true;
}

interface RaceCmd { id: string; label: string; language: string; cmd: string }
interface RaceGroup {
  name: string; type: "race"; runs: number; warmup: number;
  verify: { contains?: string; regex?: string }; commands: RaceCmd[];
}
interface HttpGroup { name: string; type: "http"; runs: number; warmup: number; urls: string[] }
type Group = RaceGroup | HttpGroup;
interface Manifest { api: number; groups: Group[] }

function median(xs: number[]): number {
  const v = [...xs].sort((a, b) => a - b);
  const n = v.length;
  return n ? (v[Math.floor((n - 1) / 2)] + v[Math.floor(n / 2)]) / 2 : NaN;
}

function raceGroup(g: RaceGroup) {
  for (const c of g.commands) {
    const pre = run(["sh", "-c", c.cmd]);
    assert.equal(pre.exit, 0, `${c.id} exited ${pre.exit}: ${pre.err.slice(0, 300)}`);
    assert(matchVerify(pre.out, g.verify), `${c.id} failed verify: ${pre.out.slice(0, 300)}`);
  }
  const args = [sf, "race", "--json", "-r", String(g.runs), "-w", String(g.warmup)];
  for (const c of g.commands) args.push(`sh -c ${quote(c.cmd)}`);
  const raw = run(args);
  assert.equal(raw.exit, 0, "race failed: " + raw.err.slice(0, 500));
  const data = JSON.parse(raw.out).data;
  assert.equal(data.commands.length, g.commands.length);
  return data.commands.map((row: any, i: number) => ({
    tool: g.commands[i].label,
    language: g.commands[i].language,
    median_ms: row.wall_ms.median,
    p95_ms: row.wall_ms.p95,
    rss_bytes: row.peak_rss_bytes,
    verdict: row.vs_first?.verdict ?? "reference",
    change_pct: row.vs_first?.change_pct?.median ?? 0,
  }));
}

function httpGroup(g: HttpGroup) {
  // A single URL produces a different report shape without `results`.
  assert(g.urls.length >= 2, `${g.name}: an http group needs at least two URLs`);
  const args = [sf, "http", "--json", "-r", String(g.runs), "--warmup", String(g.warmup), ...g.urls];
  const raw = run(args, 300000);
  assert.equal(raw.exit, 0, "http failed: " + raw.err.slice(0, 500));
  const data = JSON.parse(raw.out).data;
  return data.results.map((row: any, i: number) => ({
    tool: g.urls[i],
    language: "http",
    median_ms: row.latency_ms.median,
    p95_ms: row.latency_ms.p95,
    rss_bytes: 0,
    verdict: row.vs_first?.verdict ?? "reference",
    change_pct: row.vs_first?.change_pct?.median ?? 0,
  }));
}

function runGroups(groups: Group[]) {
  const report: any[] = [];
  for (const g of groups) {
    const rows = g.type === "race" ? raceGroup(g) : httpGroup(g);
    report.push({ name: g.name, type: g.type, rows });
  }
  return report;
}

function printMarkdown(report: any[]) {
  for (const g of report) {
    console.log(`\n## ${g.name} (${g.type})`);
    console.log("| tool | language | median | p95 | RSS | verdict | Δ vs ref |");
    console.log("|---|---|---|---|---|---|---|");
    for (const r of g.rows) {
      console.log(
        `| ${r.tool} | ${r.language} | ${r.median_ms.toFixed(2)} ms | ${r.p95_ms.toFixed(2)} ms | ` +
        `${r.rss_bytes ? (r.rss_bytes / 1048576).toFixed(1) + " MiB" : "–"} | ${r.verdict} | ` +
        `${r.change_pct.toFixed(1)}% |`,
      );
    }
  }
}

function selfTest() {
  const g: RaceGroup = {
    name: "self-test", type: "race", runs: 3, warmup: 0,
    verify: { contains: "hi" },
    commands: [
      { id: "a", label: "printf hi", language: "shell", cmd: "printf hi" },
      { id: "b", label: "printf hi (sh)", language: "shell", cmd: "printf hi" },
    ],
  };
  const report = runGroups([g]);
  assert.equal(report[0].rows.length, 2);
  printMarkdown(report);
  console.log("\nself-test OK");
}

function main() {
  if (process.argv.includes("--self-test")) return selfTest();
  const idx = process.argv.indexOf("--manifest");
  const manifestPath = idx >= 0 ? process.argv[idx + 1] : join(ROOT, "docs/benchmarks/tool-bench/manifest.json");
  const manifest = JSON.parse(readFileSync(manifestPath, "utf8")) as Manifest;
  assert.equal(manifest.api, 1);
  const version = run([sf, "--version"]).out.trim();
  const report = {
    cmd: "tool-bench",
    superfine: version,
    platform: process.platform + "/" + process.arch,
    started_at: new Date().toISOString(),
    groups: runGroups(manifest.groups),
  };
  const outPath = join(dirname(manifestPath), "report.json");
  writeFileSync(outPath, JSON.stringify(report, null, 2) + "\n");
  printMarkdown(report.groups);
  console.log(`\nreport -> ${outPath}`);
}

main();
