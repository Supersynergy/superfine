//! Runs one agent on one task: a fresh copy of the task folder, the agent's
//! command, then an independent check. Nothing here compares anything.
use super::{
    agent_tune::{Observation, RunId},
    import::{fingerprint, split_of},
    usage, LIMIT,
};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Config {
    pub name: String,
    pub argv: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Prompt or settings files this setup depends on. A change is a new setup.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<PathBuf>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Task {
    pub id: String,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub split: String,
    pub dir: Option<PathBuf>,
    pub check: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Grid {
    pub argv: Vec<String>,
    pub vary: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub files: Vec<PathBuf>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Plan {
    pub baseline: String,
    pub configs: Vec<Config>,
    pub grid: Option<Grid>,
    pub tasks: Vec<Task>,
    /// Command that suggests new setups from training failures.
    pub propose: Option<Vec<String>>,
}

pub(super) const MAX_CONFIGS: usize = 64;

impl Plan {
    pub fn load(path: &str, holdout_pct: u64) -> Result<(Self, PathBuf)> {
        let raw = super::read_file(path)?;
        let mut plan: Self = serde_json::from_str(&raw).context("invalid tournament plan")?;
        let home = fs::canonicalize(path)?
            .parent()
            .context("the plan has no folder")?
            .to_path_buf();
        if let Some(grid) = plan.grid.take() {
            plan.configs.extend(expand(&grid)?);
        }
        let mut names = BTreeSet::new();
        for c in &plan.configs {
            validate(c)?;
            ensure!(names.insert(&c.name), "config '{}' is given twice", c.name);
        }
        ensure!(
            (1..=1000).contains(&plan.tasks.len()),
            "expected 1 to 1000 tasks"
        );
        let given = plan.tasks.iter().filter(|t| !t.split.is_empty()).count();
        ensure!(
            given == 0 || given == plan.tasks.len(),
            "give every task a split or none"
        );
        let mut ids = BTreeSet::new();
        for t in &mut plan.tasks {
            ensure!(
                !t.id.trim().is_empty() && ids.insert(t.id.clone()),
                "every task needs its own id"
            );
            ensure!(
                t.check.first().is_some_and(|c| !c.is_empty()),
                "task '{}' needs a check command",
                t.id
            );
            if given == 0 {
                t.split = split_of(&t.id, holdout_pct).into();
            }
            ensure!(
                matches!(t.split.as_str(), "train" | "holdout"),
                "split must be 'train' or 'holdout', got '{}'",
                t.split
            );
        }
        for split in ["train", "holdout"] {
            ensure!(
                plan.tasks.iter().any(|t| t.split == split),
                "no {split} task; add tasks or set split yourself"
            );
        }
        Ok((plan, home))
    }
}

pub(super) fn validate(c: &Config) -> Result<()> {
    ensure!(!c.name.trim().is_empty(), "empty config name");
    ensure!(
        c.argv.first().is_some_and(|a| !a.is_empty()),
        "config '{}' needs a command",
        c.name
    );
    Ok(())
}

fn expand(grid: &Grid) -> Result<Vec<Config>> {
    ensure!(
        !grid.vary.is_empty(),
        "grid needs at least one list in vary"
    );
    let mut all = vec![BTreeMap::new()];
    for (key, values) in &grid.vary {
        let slot = format!("{{{key}}}");
        ensure!(
            !values.is_empty() && grid.argv.iter().any(|a| a.contains(&slot)),
            "grid does not use {slot}, or it has no values"
        );
        ensure!(
            all.len() * values.len() <= MAX_CONFIGS,
            "the grid exceeds {MAX_CONFIGS} setups"
        );
        all = all
            .iter()
            .flat_map(|chosen| {
                values.iter().map(move |v| {
                    let mut next: BTreeMap<&str, &str> = chosen.clone();
                    next.insert(key, v);
                    next
                })
            })
            .collect();
    }
    Ok(all
        .into_iter()
        .map(|chosen| Config {
            name: chosen
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(" "),
            // Task slots stay in place; they are filled per run.
            argv: grid.argv.iter().map(|a| fill(a, &chosen)).collect(),
            model: grid.model.clone(),
            env: grid.env.clone(),
            files: grid.files.clone(),
        })
        .collect())
}

/// One pass, so a prompt that contains `{task}` stays as it is.
fn fill(template: &str, slots: &BTreeMap<&str, &str>) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(at) = rest.find('{') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let hit = slots.iter().find_map(|(name, value)| {
            let tail = rest[1..].strip_prefix(name)?.strip_prefix('}')?;
            Some((value, tail))
        });
        match hit {
            Some((value, tail)) => {
                out.push_str(value);
                rest = tail;
            }
            None => {
                out.push('{');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn walk(
    root: &Path,
    at: &Path,
    visit: &mut impl FnMut(&Path, &fs::Metadata) -> Result<()>,
) -> Result<()> {
    let mut entries = fs::read_dir(at)
        .with_context(|| format!("cannot read {}", at.display()))?
        .map(|e| Ok(e?.path()))
        .collect::<Result<Vec<_>>>()?;
    entries.sort();
    for path in entries {
        let meta = fs::symlink_metadata(&path)?;
        visit(path.strip_prefix(root)?, &meta)?;
        if meta.is_dir() {
            walk(root, &path, visit)?;
        }
    }
    Ok(())
}

pub(super) fn config_hash(c: &Config, home: &Path) -> Result<String> {
    let mut parts = vec![serde_json::to_vec(&(&c.argv, &c.env, &c.model))?];
    for f in &c.files {
        let path = home.join(f);
        parts.push(fs::read(&path).with_context(|| format!("cannot read {}", path.display()))?);
    }
    let refs: Vec<&[u8]> = parts.iter().map(Vec::as_slice).collect();
    Ok(format!("{:016x}", fingerprint(&refs)))
}

pub(super) fn task_hash(t: &Task, home: &Path) -> Result<String> {
    let mut parts = vec![serde_json::to_vec(&(&t.prompt, &t.check))?];
    if let Some(dir) = &t.dir {
        let root = home.join(dir);
        walk(&root, &root, &mut |rel, meta| {
            parts.push(rel.to_string_lossy().into_owned().into_bytes());
            if meta.is_file() {
                parts.push(fs::read(root.join(rel))?);
            }
            Ok(())
        })?;
    }
    let refs: Vec<&[u8]> = parts.iter().map(Vec::as_slice).collect();
    Ok(format!("{:016x}", fingerprint(&refs)))
}

/// Removed on drop, also when a run fails.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = format!(
            "superfine-{}-{}-{:08x}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
            rand::random::<u32>()
        );
        let path = std::env::temp_dir().join(name);
        fs::create_dir(&path).with_context(|| format!("cannot create {}", path.display()))?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    walk(from, from, &mut |rel, meta| {
        let target = to.join(rel);
        let source = from.join(rel);
        if meta.is_dir() {
            fs::create_dir(&target)?;
        } else if meta.is_file() {
            fs::copy(&source, &target)?;
        } else if meta.file_type().is_symlink() {
            #[cfg(unix)]
            std::os::unix::fs::symlink(fs::read_link(&source)?, &target)?;
            #[cfg(not(unix))]
            bail!(
                "symbolic links are not supported here: {}",
                source.display()
            );
        }
        Ok(())
    })
    .with_context(|| format!("cannot copy {}", from.display()))
}

struct Finished {
    status: Option<ExitStatus>,
    ms: f64,
    stdout: String,
    stderr: String,
}

/// The end of a log. Agents report their usage last.
fn tail(path: &Path, limit: u64) -> Result<String> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(limit)))?;
    let mut buf = Vec::new();
    f.take(limit).read_to_end(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Output goes to files: a helper that keeps a pipe open cannot block the run.
fn execute(mut cmd: Command, name: &str, logs: &Path, timeout: Duration) -> Result<Finished> {
    let (out, err) = (
        logs.join(format!("{name}.out")),
        logs.join(format!("{name}.err")),
    );
    cmd.stdin(Stdio::null())
        .stdout(File::create(&out)?)
        .stderr(File::create(&err)?);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let program = cmd.get_program().to_string_lossy().into_owned();
    let begin = Instant::now();
    let mut child = cmd
        .spawn()
        .with_context(|| format!("could not run {program}"))?;
    #[cfg(unix)]
    let pid = child.id() as i32;
    #[cfg(unix)]
    super::phases::group::track(pid);
    let mut pause = Duration::from_micros(200);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if begin.elapsed() >= timeout {
            #[cfg(unix)]
            super::phases::group::kill(pid, libc::SIGKILL);
            #[cfg(not(unix))]
            child.kill()?;
            child.wait()?;
            break None;
        }
        std::thread::sleep(pause);
        // Precise for short commands, idle for agents that run for minutes.
        pause = (pause * 2)
            .min(begin.elapsed() / 100)
            .clamp(Duration::from_micros(200), Duration::from_millis(50));
    };
    let ms = begin.elapsed().as_secs_f64() * 1000.;
    #[cfg(unix)]
    super::phases::group::release(pid);
    Ok(Finished {
        status,
        ms,
        stdout: tail(&out, LIMIT)?,
        stderr: tail(&err, 65536)?,
    })
}

pub(super) struct Setup<'a> {
    pub config: &'a Config,
    pub hash: String,
}

pub(super) struct Job<'a> {
    pub setup: &'a Setup<'a>,
    pub task: &'a Task,
    pub task_hash: &'a str,
    pub run: u64,
}

pub(super) struct Outcome {
    pub row: Observation,
    /// The agent did not finish by itself: exit status, timeout or reported error.
    pub broken: Option<String>,
    /// What the check said, for `propose`.
    pub check_tail: String,
}

fn last_chars(s: &str, n: usize) -> String {
    let skip = s.chars().count().saturating_sub(n);
    s.chars().skip(skip).collect::<String>().trim().to_owned()
}

pub(super) fn run(job: &Job, home: &Path, timeout: Duration) -> Result<Outcome> {
    let (config, task) = (job.setup.config, job.task);
    let scratch = Scratch::new()?;
    let (work, logs) = (scratch.0.join("work"), scratch.0.join("logs"));
    fs::create_dir(&work)?;
    fs::create_dir(&logs)?;
    if let Some(dir) = &task.dir {
        copy_tree(&home.join(dir), &work)?;
    }
    let plan_dir = home.to_string_lossy();
    let slots = BTreeMap::from([
        ("prompt", task.prompt.as_str()),
        ("task", task.id.as_str()),
        ("plan", &plan_dir),
    ]);
    let command = |argv: &[String]| {
        let argv: Vec<String> = argv.iter().map(|a| fill(a, &slots)).collect();
        let mut cmd = Command::new(&argv[0]);
        cmd.args(&argv[1..]).current_dir(&work);
        cmd
    };
    let mut agent = command(&config.argv);
    agent.envs(&config.env);
    let done = execute(agent, "agent", &logs, timeout)?;
    let used = usage::parse(&done.stdout);
    let broken = match done.status {
        None => Some(format!("timed out after {} ms", timeout.as_millis())),
        Some(s) if !s.success() => Some(s.to_string()),
        Some(_) if used.broken => Some("the agent reported an error".into()),
        Some(_) => None,
    }
    .map(|why| {
        let log = if done.stderr.trim().is_empty() {
            &done.stdout
        } else {
            &done.stderr
        };
        format!("{why}\n{}", last_chars(log, 600))
    });
    let check = execute(command(&task.check), "check", &logs, timeout)?;
    let passed = check.status.is_some_and(|s| s.success());
    let score = check
        .stdout
        .lines()
        .rev()
        .find_map(|l| l.trim().strip_prefix("SCORE:"))
        .map(|v| {
            let score = v.trim().parse::<f64>().ok();
            score
                .filter(|s| (0.0..=1.0).contains(s))
                .with_context(|| format!("the check of '{}' printed no SCORE in 0..=1", task.id))
        })
        .transpose()?;
    Ok(Outcome {
        row: Observation {
            config: config.name.clone(),
            task_id: task.id.clone(),
            split: task.split.clone(),
            run: Some(RunId::Number(job.run)),
            model: config.model.clone(),
            prompt_hash: Some(job.setup.hash.clone()),
            task_hash: Some(job.task_hash.to_owned()),
            accepted: passed && broken.is_none(),
            score,
            ms: done.ms,
            total_tokens: used.total_tokens,
            cache_write: used.cache_write,
            cache_read: used.cache_read,
            output_tokens: used.output_tokens,
            cost_usd: used.cost_usd,
            tool_calls: used.tool_calls,
            requests: used.requests,
            rss_bytes: None,
        },
        broken,
        check_tail: last_chars(&format!("{}\n{}", check.stdout, check.stderr), 2000),
    })
}

/// Ask an outside program for new setups. It only ever sees training results.
pub(super) fn propose(
    argv: &[String],
    home: &Path,
    input: &serde_json::Value,
    timeout: Duration,
) -> Result<Vec<Config>> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Answer {
        configs: Vec<Config>,
    }
    let scratch = Scratch::new()?;
    let request = scratch.0.join("request.json");
    fs::write(&request, serde_json::to_vec(input)?)?;
    let plan_dir = home.to_string_lossy();
    let request_path = request.to_string_lossy();
    let slots = BTreeMap::from([("plan", &*plan_dir), ("request", &*request_path)]);
    let argv: Vec<String> = argv.iter().map(|a| fill(a, &slots)).collect();
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]).current_dir(home);
    let done = execute(cmd, "propose", &scratch.0, timeout)?;
    if !done.status.is_some_and(|s| s.success()) {
        bail!("propose failed: {}", last_chars(&done.stderr, 600));
    }
    let answer: Answer = serde_json::from_str(done.stdout.trim())
        .context("propose must print {\"configs\":[...]}")?;
    answer.configs.iter().try_for_each(validate)?;
    Ok(answer.configs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_are_filled_once() {
        let slots = BTreeMap::from([("prompt", "say {task} {"), ("task", "t1")]);
        assert_eq!(
            fill("-p={prompt} {task} {x} {", &slots),
            "-p=say {task} { t1 {x} {"
        );
    }

    #[test]
    fn grids_expand_and_keep_task_slots() {
        let grid: Grid = serde_json::from_str(
            r#"{"argv":["a","{model}","{effort}","{prompt}"],"vary":{"model":["m","n"],"effort":["lo","hi"]}}"#,
        )
        .unwrap();
        let all = expand(&grid).unwrap();
        assert_eq!(all.len(), 4);
        assert_eq!(all[0].name, "effort=lo model=m");
        assert_eq!(all[0].argv, ["a", "m", "lo", "{prompt}"]);
        let unused: Grid = serde_json::from_str(r#"{"argv":["a"],"vary":{"m":["1"]}}"#).unwrap();
        assert!(expand(&unused).is_err());
    }
}
