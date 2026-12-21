// Isolate snapshot cost from process launches with the existing deterministic
// timing executor. Also run a real, short command to measure end-to-end effects.
import { spawnSync } from "bun";
import { strict as assert } from "node:assert";
import { mkdtempSync, readFileSync, rmSync, statSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { isDeepStrictEqual } from "node:util";

const before=process.env.BASELINE ?? "hyperfine";
const after=process.env.SUPERFINE ?? "target/release/superfine";
const dir=mkdtempSync(join(tmpdir(),"superfine-snapshot-"));
const path=join(dir,"out.json");
const median=(xs:number[])=>{
  const v=xs.toSorted((a,b)=>a-b);
  return (v[2]+v[3])/2;
};
function trial(command:string,fixture:boolean) {
  const cmd=[command,"--style=none",...(fixture?["--debug-mode"]:["-N"]),"-r","2","-P","n","1","512","--export-json",path,
             fixture?"sleep {n}":"/usr/bin/true {n}"];
  const start=performance.now();
  const child=spawnSync(cmd,{stdout:"ignore",stderr:"pipe",timeout:60000});
  const ms=performance.now()-start;
  assert.equal(child.exitCode,0,child.stderr.toString().slice(0,200));
  const size=statSync(path).size;
  const v=JSON.parse(readFileSync(path,"utf8"));
  assert.equal(v.results.length,512);
  for(const [index,row] of v.results.entries()){
    assert.equal(row.command,(fixture?"sleep ":"/usr/bin/true ")+(index+1));
    assert.equal(row.measurements.length,2);
    for(const m of row.measurements)assert.equal(m.exit_code,0);
    assert.equal(row.summary.time_wall_clock.count,2);
    if(fixture) assert.equal(row.summary.time_wall_clock.median,index+1);
  }
  return {ms,size,results:v.results};
}

try {
  const trials=[];
  for(const fixture of [true,false]){
    const pairs:number[][]=[];
    const warm=trial(before,fixture);
    const check=trial(after,fixture);
    if(fixture)assert(isDeepStrictEqual(warm.results,check.results));
    for(let i=0;i<6;i++) {
      const pair=(i%2===0 ? [before,after] : [after,before]).map(binary=>trial(binary,fixture));
      if(fixture)assert(isDeepStrictEqual(pair[0].results,pair[1].results));
      pairs.push((i%2===0 ? pair : pair.reverse()).map(v=>v.ms));
    }
    const summary=[0,1].map(side=>median(pairs.map(p=>p[side])));
    console.error(fixture?"deterministic":"real",summary);
    trials.push({mode:fixture?"deterministic":"real",variants:512,runs:2,pairs,median_ms:summary});
  }
  console.log(JSON.stringify(trials,null,2));
} finally {rmSync(dir,{recursive:true,force:true});}
