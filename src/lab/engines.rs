//! Optional Python optimizers, each in its own environment. Superfine itself stays
//! free of Python; nothing is downloaded unless `init` is called.
use super::text;
use anyhow::{bail, ensure, Context, Result};
use clap::ArgMatches;
use serde_json::{json, Value};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Engine {
    name: &'static str,
    aliases: &'static [&'static str],
    about: &'static str,
    packages: &'static [&'static str],
    module: &'static str,
    default: bool,
}

const ENGINES: [Engine; 4] = [
    Engine {
        name: "rustuna",
        aliases: &["optuna"],
        about: "finds settings that work together; used by 'search --engine rustuna' and the optuna alias",
        packages: &["rustuna==0.3.1"],
        module: "rustuna",
        default: true,
    },
    Engine {
        name: "gepa",
        aliases: &[],
        about: "rewrites prompts from failure texts; calls a model",
        packages: &["gepa==0.1.4"],
        module: "gepa",
        default: true,
    },
    Engine {
        name: "dspy",
        aliases: &[],
        about: "optimizes prompts, examples and weights of DSPy programs; calls a model",
        packages: &["dspy==3.5.1"],
        module: "dspy",
        default: false,
    },
    Engine {
        name: "opik",
        aliases: &[],
        about: "HRPO, MetaPrompt, evolutionary and more; calls a model, needs an Opik server",
        packages: &["opik-optimizer==3.2.0"],
        module: "opik_optimizer",
        default: false,
    },
];

// Transitive versions are fixed by date, so every user gets the same set.
const NOT_NEWER_THAN: &str = "2026-12-20T00:00:00Z";
const PYTHON: &str = "3.13";
const RECEIPT: &str = "superfine.json";
const OPTUNA_SHIM: &str = include_str!("optuna_shim.py");

fn optuna_shim_hash() -> String {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in OPTUNA_SHIM.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

const QUIET: [(&str, &str); 5] = [
    ("OPIK_ANALYTICS_ENABLE", "false"),
    ("OPIK_SENTRY_ENABLE", "false"),
    ("OPIK_USAGE_REPORT_ENABLED", "false"),
    ("LITELLM_LOCAL_MODEL_COST_MAP", "True"),
    ("HF_HUB_DISABLE_TELEMETRY", "1"),
];

fn home() -> Result<PathBuf> {
    let var = |name: &str| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if let Some(dir) = var("SUPERFINE_ENGINES") {
        return Ok(dir);
    }
    let data = if cfg!(windows) {
        var("LOCALAPPDATA")
    } else {
        var("XDG_DATA_HOME").or_else(|| var("HOME").map(|h| h.join(".local/share")))
    };
    Ok(data
        .context("no home directory; set SUPERFINE_ENGINES")?
        .join("superfine/engines"))
}

fn find(name: &str) -> Result<&'static Engine> {
    ENGINES
        .iter()
        .find(|e| e.name == name || e.aliases.contains(&name))
        .with_context(|| {
            let known: Vec<_> = ENGINES
                .iter()
                .flat_map(|e| std::iter::once(e.name).chain(e.aliases.iter().copied()))
                .collect();
            format!("unknown engine '{name}'; known: {}", known.join(", "))
        })
}

fn bin(dir: &Path) -> PathBuf {
    dir.join(if cfg!(windows) { "Scripts" } else { "bin" })
}

fn python(dir: &Path) -> PathBuf {
    bin(dir).join(if cfg!(windows) {
        "python.exe"
    } else {
        "python"
    })
}

fn receipt(e: &Engine) -> Value {
    let mut receipt =
        json!({"packages":e.packages,"not_newer_than":NOT_NEWER_THAN,"python":PYTHON});
    if e.name == "rustuna" {
        receipt["optuna_shim"] = json!(optuna_shim_hash());
    }
    receipt
}

fn state(e: &Engine, root: &Path) -> &'static str {
    let dir = root.join(e.name);
    match std::fs::read_to_string(dir.join(RECEIPT))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
    {
        Some(v) if v == receipt(e) && python(&dir).exists() => "ready",
        Some(_) => "outdated",
        None if dir.exists() => "incomplete",
        None => "missing",
    }
}

pub(super) fn ready_python(name: &str) -> Result<PathBuf> {
    let e = find(name)?;
    let root = home()?;
    let state = state(e, &root);
    ensure!(
        state == "ready",
        "engine '{name}' is {state}; run: superfine init {}",
        e.name
    );
    Ok(python(&root.join(e.name)))
}

fn on_path(tool: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| {
        std::env::split_paths(&p).any(|d| {
            d.join(format!("{tool}{}", std::env::consts::EXE_SUFFIX))
                .is_file()
        })
    })
}

fn steps(e: &Engine, dir: &Path) -> Vec<Vec<OsString>> {
    let words = |v: &[&str]| v.iter().map(OsString::from).collect::<Vec<_>>();
    let mut venv = words(&["uv", "venv", "--quiet", "--clear", "--python", PYTHON]);
    venv.push(dir.into());
    let mut install = words(&[
        "uv",
        "pip",
        "install",
        "--quiet",
        "--exclude-newer",
        NOT_NEWER_THAN,
        "--python",
    ]);
    install.push(python(dir).into());
    install.extend(words(e.packages));
    let mut import: Vec<OsString> = vec![python(dir).into()];
    import.extend(words(&["-c", &format!("import {}", e.module)]));
    vec![venv, install, import]
}

fn write_optuna_shim(dir: &Path) -> Result<()> {
    let output = quiet(&mut Command::new(python(dir)))
        .args([
            "-I",
            "-c",
            "import sysconfig; print(sysconfig.get_paths()['purelib'])",
        ])
        .output()
        .context("could not inspect the Rustuna environment")?;
    ensure!(
        output.status.success(),
        "could not inspect the Rustuna environment ({})",
        output.status
    );
    let purelib = String::from_utf8(output.stdout).context("Python reported invalid UTF-8")?;
    let package = PathBuf::from(purelib.trim()).join("optuna");
    std::fs::create_dir_all(&package)
        .with_context(|| format!("could not create {}", package.display()))?;
    let init_file = package.join("__init__.py");
    if let Ok(existing) = std::fs::read_to_string(&init_file) {
        ensure!(
            existing == OPTUNA_SHIM || existing.contains("Optuna-compatible facade backed by Rustuna"),
            "{} belongs to another Optuna installation; remove the rustuna engine directory and run init again",
            init_file.display()
        );
    }
    std::fs::write(&init_file, OPTUNA_SHIM)
        .context("could not write the Optuna compatibility shim")?;
    Ok(())
}

fn quiet(cmd: &mut Command) -> &mut Command {
    cmd.envs(QUIET)
        .env_remove("PYTHONHOME")
        .env_remove("PYTHONPATH")
}

pub(super) fn init(args: &ArgMatches) -> Result<()> {
    let root = home()?;
    let asked: Vec<_> = args
        .get_many::<String>("engines")
        .into_iter()
        .flatten()
        .map(String::as_str)
        .collect();
    let chosen: Vec<&Engine> = if asked == ["all"] {
        ENGINES.iter().collect()
    } else if asked.is_empty() {
        ENGINES.iter().filter(|e| e.default).collect()
    } else {
        asked.iter().map(|n| find(n)).collect::<Result<_>>()?
    };
    let check = args.get_flag("check");
    if !check {
        ensure!(
            on_path("uv"),
            "init needs uv in PATH; see https://docs.astral.sh/uv/getting-started/installation/"
        );
        for e in &chosen {
            let dir = root.join(e.name);
            if state(e, &root) == "ready" {
                eprintln!("{}: already installed", e.name);
                continue;
            }
            let steps = steps(e, &dir);
            if args.get_flag("dry-run") {
                for step in &steps {
                    let line: Vec<_> = step.iter().map(|s| s.to_string_lossy()).collect();
                    println!("{}", shell_words::join(line));
                }
                continue;
            }
            ensure!(
                !dir.exists() || dir.join("pyvenv.cfg").exists() || dir.join(RECEIPT).exists(),
                "{} exists and is not a Superfine environment",
                dir.display()
            );
            std::fs::create_dir_all(&root)?;
            eprintln!("{}: installing {}", e.name, e.packages.join(", "));
            // Without a receipt an interrupted install is never taken for a finished one.
            match std::fs::remove_file(dir.join(RECEIPT)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
            for step in &steps {
                let status = quiet(Command::new(&step[0]).args(&step[1..]))
                    // Some packages print a banner on import; stdout belongs to the report.
                    .stdout(std::process::Stdio::null())
                    .status()
                    .with_context(|| format!("could not run {}", step[0].to_string_lossy()))?;
                ensure!(status.success(), "{}: setup failed ({status})", e.name);
            }
            if e.name == "rustuna" {
                write_optuna_shim(&dir)?;
            }
            std::fs::write(dir.join(RECEIPT), receipt(e).to_string())?;
        }
        if args.get_flag("dry-run") {
            return Ok(());
        }
    }
    let engines: Vec<_> = ENGINES
        .iter()
        .map(|e| json!({"name":e.name,"state":state(e, &root),"packages":e.packages}))
        .collect();
    let tools: Vec<_> = [
        ("uv", "installs engines"),
        ("curl", "superfine http"),
        ("git", "race --git"),
        ("claude", "phases --agent claude"),
        ("codex", "phases --agent codex"),
    ]
    .iter()
    .map(|(name, used)| json!({"name":name,"found":on_path(name),"used_by":used}))
    .collect();
    if args.get_flag("json") {
        println!(
            "{}",
            json!({"schema":"superfine/3","kind":"init","version":env!("CARGO_PKG_VERSION"),
            "data":{"directory":root,"engines":engines,"tools":tools}})
        );
        return Ok(());
    }
    println!("Engines in {}\n", root.display());
    for e in &ENGINES {
        println!("  {:<11}{:<9}{}", state(e, &root), e.name, e.about);
    }
    println!("\nTools\n");
    for t in &tools {
        println!(
            "  {:<11}{:<9}{}",
            if t["found"] == true {
                "found"
            } else {
                "missing"
            },
            t["name"].as_str().unwrap_or_default(),
            t["used_by"].as_str().unwrap_or_default()
        );
    }
    Ok(())
}

pub(super) fn with(args: &ArgMatches) -> Result<()> {
    let name = text(args, "engine");
    let python = ready_python(name)?;
    let bin = python.parent().context("invalid environment")?;
    let argv: Vec<_> = args
        .get_many::<OsString>("command")
        .context("expected a command")?
        .collect();
    let mut path = vec![bin.to_path_buf()];
    path.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    // Resolve here: the platform may look the program up in our own PATH.
    let local = bin.join(argv[0]);
    let program = if local.is_file() {
        local.into_os_string()
    } else {
        argv[0].clone()
    };
    let mut cmd = Command::new(program);
    quiet(&mut cmd)
        .args(&argv[1..])
        .env("PATH", std::env::join_paths(path)?)
        .env("VIRTUAL_ENV", bin.parent().unwrap_or(bin));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let error = cmd.exec();
        bail!("could not run {}: {error}", argv[0].to_string_lossy());
    }
    #[cfg(not(unix))]
    {
        let status = cmd
            .status()
            .with_context(|| format!("could not run {}", argv[0].to_string_lossy()))?;
        if !status.success() {
            bail!("{} failed: {status}", argv[0].to_string_lossy());
        }
        Ok(())
    }
}
