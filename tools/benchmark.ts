// Run from the repository root. No network, external services or JS packages.
// Each sample includes process creation; only measured values go into the report.
import { spawnSync } from "bun";
import { strict as assert } from "node:assert";
import { mkdtempSync, readFileSync, writeFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const sf=process.env.SUPERFINE ?? "target/release/superfine";
const previous=process.env.BASELINE ?? "hyperfine";
const rev="c5161524980522320c7d3425e714cc0965a869a5";
const work=mkdtempSync(join(tmpdir(),"superfine-public-"));
const quote=(s:string)=>"'" + s.replaceAll("'","'\\''") + "'";
const file=(name:string,lines:string[])=>{
  const path=join(work,name);
  writeFileSync(path,lines.join("\n")+"\n",{flag:"wx"});
  return path;
};
function run(cmd:string[]) {
  const started=performance.now();
  const result=spawnSync(cmd,{stdout:"pipe",stderr:"pipe",stdin:"ignore",timeout:60000});
  const ms=performance.now()-started;
  assert.equal(result.exitCode,0,result.stderr.toString().slice(0,320));
  return {ms,out:result.stdout.toString().trim()};
}
const median=(xs:number[])=>{
  const v=xs.toSorted((a,b)=>a-b);
  return (v[Math.floor(v.length/2)]+v[Math.floor((v.length-1)/2)])/2;
};
type Sample={ms:number,cpu_ms:number,rss_bytes:number|null};
type Arm={samples:Sample[],vs_first?:{verdict:string,change_pct:{median:number,median_ci:[number,number]}}};
function profile(name:string,prefix:string,items:string[]) {
  assert.equal(items.length,12);
  const input=file(name+".txt",items);
  const args=(count:number)=>[sf,"batch","--size",String(count),"--input",input,prefix];
  const before=run(args(1)).out;
  const after=run([...args(12),"--verify"]).out;
  assert(before.length && before===after);
  const cmd=(n:number)=>args(n).map(quote).join(" ");
  const {out}=run([sf,"race","--json","--check","-r","12","-w","1",cmd(1),cmd(12)]);
  const data=JSON.parse(out).data;
  assert.equal(data.checked_stdout,true);
  const rows=data.commands as Arm[];
  assert(rows.every(row=>row.samples.length===12));
  assert.equal(rows.length,2);
  assert(rows[1].vs_first);
  const wall=rows.map(row=>median(row.samples.map(s=>s.ms)));
  const cpu=rows.map(row=>median(row.samples.map(s=>s.cpu_ms)));
  const effect=rows[1].vs_first.change_pct;
  console.error(name,wall.map(t=>t.toFixed(2)),effect.median.toFixed(1),rows[1].vs_first.verdict);
  return {name,count:items.length,wall_ms:wall,cpu_ms:cpu,paired_pct:effect.median,
    interval:effect.median_ci,verdict:rows[1].vs_first.verdict,samples:rows.map(r=>r.samples)};
}

function snapshot(binary:string) {
  const path=join(work,"snapshot.json");
  const {ms}=run([binary,"--style=none","-N","-r","1","-P","n","0","127","--export-json",path,
    "git rev-parse --verify "+rev+"~{n}"]);
  const doc=JSON.parse(readFileSync(path,"utf8"));
  assert.equal(doc.schema_version,2);
  assert.equal(doc.results.length,128);
  for(let i=0;i<128;i++) {
    const row=doc.results[i];
    assert.equal(row.command,"git rev-parse --verify "+rev+"~"+i);
    assert.equal(row.measurements.length,1);
    assert.equal(row.measurements[0].exit_code,0);
    assert.equal(row.summary.time_wall_clock.median,row.measurements[0].time_wall_clock.value);
  }
  return ms;
}

try {
  const version=(name:string)=>run([name,"--version"]).out.split("\n")[0];
  const versions={before:version(previous),after:version(sf),git:version("git"),rg:version("rg"),jq:version("jq")};
  assert(versions.before.startsWith("hyperfine 2.") && versions.after.startsWith("superfine 3."));
  const refs=run(["git","rev-list","--max-count=12",rev]).out.split("\n");
  const sources=["src/benchmark/benchmark_result.rs","src/benchmark/executor.rs","src/benchmark/mod.rs","src/benchmark/scheduler.rs",
    "src/command.rs","src/export/mod.rs","src/export/json.rs","src/main.rs","src/metric.rs","src/options.rs","src/cli.rs","src/timer/mod.rs"];
  const logs=join(work,"reports.jsonl");
  run([sf,"--style=none","-N","-r","1","-L","ref",refs.join(","),"--export-json-lines",logs,"git rev-parse --verify {ref}"]);
  const files=readFileSync(logs,"utf8").trim().split("\n").map((s,i)=>file("report-"+i+".json",[s]));
  const tasks=[
    profile("Git","git show --no-patch --format=%H --no-walk=unsorted",refs),
    profile("ripgrep","rg --no-config -j 1 --color never --with-filename --count ^ --",sources),
    profile("jq","jq -r .results[].command",files)
  ];
  snapshot(previous);snapshot(sf);
  const pairs:number[][]=[];
  for(let i=0;i<6;i++) {
    const order=i%2===0 ? [previous,sf] : [sf,previous];
    const pair=order.map(snapshot);
    pairs.push(i%2===0 ? pair : pair.reverse());
  }
  const export_ms=[0,1].map(i=>median(pairs.map(p=>p[i])));
  console.error("JSON snapshot",export_ms.map(t=>t.toFixed(2)));
  console.log(JSON.stringify({os:process.platform,arch:process.arch,versions,tasks,export_ms,pairs},null,2));
} finally {
  rmSync(work,{force:true,recursive:true});
}
