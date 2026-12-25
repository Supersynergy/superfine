//! Where does a real process spend its time? Timestamps for spawn, first output,
//! named marks and exit, each with the CPU time used up to that point.
use super::{
    direct, emit, integer,
    race::order,
    required_number,
    stats::{describe, median, verdict},
    watch::{self, Event, Tree},
    words,
};
use anyhow::{bail, ensure, Context, Result};
use clap::ArgMatches;
use serde::Serialize;
use serde_json::{json, Value};
use std::fmt::Write as _;
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

const POLL: Duration = Duration::from_millis(1);
const BUILT_IN: [&str; 5] = ["spawned", "first_output", "first_text", "settled", "exit"];

#[derive(Debug, Clone)]
enum Trigger {
    Text(Vec<u8>),
    File(PathBuf),
}

#[derive(Debug, Clone)]
struct Mark {
    name: String,
    trigger: Trigger,
    required: bool,
}

pub(super) struct Probe {
    marks: Arc<Vec<Mark>>,
    until: Option<String>,
    tty: bool,
    idle: Option<Duration>,
    timeout: Duration,
    tree: bool,
    pub dir: Option<PathBuf>,
    prepare: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct Point {
    pub phase: String,
    pub ms: f64,
    pub cpu_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub io_read_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub io_write_bytes: Option<u64>,
}

#[derive(Debug, Serialize)]
pub(super) struct Trace {
    pub points: Vec<Point>,
    pub cpu_ms: Option<f64>,
    pub rss_bytes: Option<u64>,
    /// Main process: ready to run, waiting for a CPU.
    pub queued_ms: Option<f64>,
    pub stopped: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tree: Vec<Event>,
}

impl Trace {
    pub fn at(&self, phase: &str) -> Option<&Point> {
        self.points.iter().find(|p| p.phase == phase)
    }
}

// Event names emitted by the agents' own JSON streams. A task may need no tool,
// so these marks are optional.
fn agent_marks(agent: &str) -> &'static [(&'static str, &'static str)] {
    match agent {
        "claude" => &[
            ("ready", r#""subtype":"init""#),
            ("request", r#""status":"requesting""#),
            ("first_token", r#""type":"message_start""#),
            ("first_action", r#""type":"tool_use""#),
            ("answer", r#""type":"text_delta""#),
            ("result", r#""type":"result""#),
        ],
        "codex" => &[
            ("ready", r#""type":"thread.started""#),
            ("request", r#""type":"turn.started""#),
            ("first_action", r#""type":"command_execution""#),
            ("answer", r#""type":"agent_message""#),
            ("result", r#""type":"turn.completed""#),
        ],
        _ => &[],
    }
}

fn pair(raw: &str) -> Result<(String, String)> {
    let (name, value) = raw
        .split_once('=')
        .with_context(|| format!("expected NAME=VALUE, got '{raw}'"))?;
    ensure!(
        !name.is_empty()
            && !value.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'),
        "expected NAME=VALUE with a plain name, got '{raw}'"
    );
    Ok((name.into(), value.into()))
}

impl Probe {
    pub fn from_args(args: &ArgMatches) -> Result<Self> {
        let dir = args.get_one::<String>("dir").map(PathBuf::from);
        let mut marks = Vec::new();
        for (name, value) in args
            .get_one::<String>("agent")
            .map_or(&[][..], |a| agent_marks(a))
        {
            marks.push(Mark {
                name: (*name).into(),
                trigger: Trigger::Text(value.as_bytes().to_vec()),
                required: false,
            });
        }
        for raw in args.get_many::<String>("mark").into_iter().flatten() {
            let (name, value) = pair(raw)?;
            marks.push(Mark {
                name,
                trigger: Trigger::Text(value.into_bytes()),
                required: true,
            });
        }
        for raw in args.get_many::<String>("mark-file").into_iter().flatten() {
            let (name, value) = pair(raw)?;
            let path = dir.clone().unwrap_or_default().join(value);
            marks.push(Mark {
                name,
                trigger: Trigger::File(path),
                required: true,
            });
        }
        for (i, m) in marks.iter().enumerate() {
            ensure!(
                !BUILT_IN.contains(&m.name.as_str())
                    && marks[..i].iter().all(|other| other.name != m.name),
                "mark name '{}' is already taken",
                m.name
            );
        }
        let tty = args.get_flag("tty");
        ensure!(
            cfg!(unix) || !tty,
            "--tty is only supported on Unix-like systems"
        );
        let idle = args
            .get_one::<u64>("idle-ms")
            .map(|v| Duration::from_millis(*v));
        let until = args.get_one::<String>("until").cloned();
        if let Some(name) = &until {
            ensure!(
                name == "first_output"
                    || (tty && name == "first_text")
                    || marks.iter().any(|m| m.name == *name),
                "--until '{name}' is neither first_output nor a declared mark"
            );
        }
        Ok(Self {
            marks: Arc::new(marks),
            until,
            tty,
            idle,
            timeout: Duration::from_millis(integer(args, "timeout-ms") as u64),
            tree: false,
            dir,
            prepare: args
                .get_one::<String>("prepare")
                .map(|p| words(p))
                .transpose()?,
        })
    }

    pub fn knows(&self, phase: &str) -> bool {
        match phase {
            "spawned" | "first_output" => true,
            "first_text" => self.tty,
            "settled" => self.idle.is_some(),
            "exit" => self.until.is_none() && self.idle.is_none(),
            _ => self.marks.iter().any(|m| m.name == phase),
        }
    }
}

enum Signal {
    Output(Instant),
    Until,
    Eof,
    #[cfg_attr(not(unix), allow(dead_code))]
    Exit(f64),
}

#[derive(Default)]
struct Seen {
    points: Vec<Point>,
    last_output: Option<f64>,
}

struct Shared {
    start: Instant,
    root: i32,
    marks: Arc<Vec<Mark>>,
    until: Option<String>,
    track_idle: bool,
    seen: Mutex<Seen>,
}

impl Shared {
    fn now(&self) -> f64 {
        self.start.elapsed().as_secs_f64() * 1000.
    }

    /// Record names once; the first occurrence wins.
    fn hit(&self, names: &[&str], ms: f64, tx: &Sender<Signal>) {
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        let new: Vec<_> = names
            .iter()
            .filter(|n| seen.points.iter().all(|p| p.phase != **n))
            .collect();
        if new.is_empty() {
            return;
        }
        let (cpu_ms, io) = watch::usage(self.root);
        for name in new {
            seen.points.push(Point {
                phase: (*name).into(),
                ms,
                cpu_ms,
                io_read_bytes: io.map(|(r, _)| r),
                io_write_bytes: io.map(|(_, w)| w),
            });
            if self.until.as_deref() == Some(*name) {
                let _ = tx.send(Signal::Until);
            }
        }
    }
}

/// Tells visible characters from terminal control sequences.
#[derive(Default, Clone, Copy, PartialEq)]
enum Escape {
    #[default]
    None,
    Start,
    Control,
    Text,
    TextEnd,
    Skip,
}

impl Escape {
    fn visible(&mut self, b: u8) -> bool {
        let (next, visible) = match (*self, b) {
            (Self::None, 0x1b) => (Self::Start, false),
            (Self::None, _) => (Self::None, b > b' ' && b != 0x7f),
            (Self::Start, b'[') => (Self::Control, false),
            (Self::Start, b']' | b'P' | b'_' | b'^' | b'X') => (Self::Text, false),
            (Self::Start, b'(' | b')' | b'#') => (Self::Skip, false),
            (Self::Control, 0x40..=0x7e) => (Self::None, false),
            (Self::Control, _) => (Self::Control, false),
            (Self::Text, 0x07) => (Self::None, false),
            (Self::Text, 0x1b) => (Self::TextEnd, false),
            (Self::Text, _) => (Self::Text, false),
            (Self::Start | Self::TextEnd | Self::Skip, _) => (Self::None, false),
        };
        *self = next;
        visible
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    let Some(&first) = needle.first() else {
        return true;
    };
    let Some(last_start) = haystack.len().checked_sub(needle.len()) else {
        return false;
    };
    let mut offset = 0;
    while offset <= last_start {
        let Some(rel) = haystack[offset..=last_start]
            .iter()
            .position(|&b| b == first)
        else {
            return false;
        };
        let at = offset + rel;
        if haystack[at..at + needle.len()] == *needle {
            return true;
        }
        offset = at + 1;
    }
    false
}

// Full-screen programs ask the terminal for its state and may wait for the reply.
const QUERIES: [(&[u8], &[u8]); 6] = [
    (b"\x1b[6n", b"\x1b[1;1R"),
    (b"\x1b[c", b"\x1b[?62;22c"),
    (b"\x1b[0c", b"\x1b[?62;22c"),
    (b"\x1b[?u", b"\x1b[?0u"),
    (b"\x1b]10;?", b"\x1b]10;rgb:ffff/ffff/ffff\x1b\\"),
    (b"\x1b]11;?", b"\x1b]11;rgb:0000/0000/0000\x1b\\"),
];

fn scan(mut input: impl Read, shared: &Shared, mut terminal: Option<File>, tx: &Sender<Signal>) {
    let text_marks: Vec<(usize, &[u8], &str)> = shared
        .marks
        .iter()
        .enumerate()
        .filter_map(|(i, m)| match &m.trigger {
            Trigger::Text(t) => Some((i, t.as_slice(), m.name.as_str())),
            Trigger::File(_) => None,
        })
        .collect();
    let keep = text_marks
        .iter()
        .map(|(_, t, _)| t.len().saturating_sub(1))
        .max()
        .unwrap_or(0);
    let mut marks_done = vec![false; text_marks.len()];
    let mut remaining_marks = text_marks.len();
    let mut buf = vec![0u8; 65536];
    let mut overlap: Vec<u8> = Vec::with_capacity(keep);
    let mut bridge: Vec<u8> = Vec::with_capacity(keep * 2);
    let mut names: Vec<&str> = Vec::new();
    let mut escape = Escape::default();
    let mut first_output_seen = false;
    let mut text_seen = terminal.is_none();
    loop {
        let n = match input.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let at = Instant::now();
        let ms = (at - shared.start).as_secs_f64() * 1000.;
        let chunk = &buf[..n];
        names.clear();
        if !first_output_seen {
            first_output_seen = true;
            names.push("first_output");
        }
        if !text_seen && chunk.iter().any(|b| escape.visible(*b)) {
            text_seen = true;
            names.push("first_text");
        }
        if remaining_marks > 0 {
            let check_bridge = !overlap.is_empty() && keep > 0;
            if check_bridge {
                bridge.clear();
                bridge.extend_from_slice(&overlap);
                bridge.extend_from_slice(&chunk[..chunk.len().min(keep)]);
            }
            for (slot, (_, needle, name)) in text_marks.iter().enumerate() {
                if !marks_done[slot]
                    && ((check_bridge && contains(&bridge, needle)) || contains(chunk, needle))
                {
                    marks_done[slot] = true;
                    remaining_marks -= 1;
                    names.push(name);
                }
            }
            if remaining_marks > 0 && keep > 0 {
                if chunk.len() >= keep {
                    overlap.clear();
                    overlap.extend_from_slice(&chunk[chunk.len() - keep..]);
                } else {
                    let drop_n = (overlap.len() + chunk.len()).saturating_sub(keep);
                    if drop_n > 0 {
                        overlap.drain(..drop_n);
                    }
                    overlap.extend_from_slice(chunk);
                }
            } else {
                overlap.clear();
                bridge.clear();
            }
        }
        if !names.is_empty() {
            shared.hit(&names, ms, tx);
        }
        if shared.track_idle {
            let mut seen = shared.seen.lock().unwrap_or_else(|e| e.into_inner());
            seen.last_output = Some(seen.last_output.map_or(ms, |old| old.max(ms)));
        }
        if let Some(t) = &mut terminal {
            for (query, reply) in QUERIES {
                if contains(chunk, query) {
                    let _ = t.write_all(reply);
                }
            }
        }
        if shared.track_idle {
            let _ = tx.send(Signal::Output(at));
        }
    }
    let _ = tx.send(Signal::Eof);
}

fn stamp(path: &PathBuf) -> Option<(SystemTime, u64)> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}

#[cfg(unix)]
pub(super) mod group {
    //! The child leads its own process group, so a stop also reaches its helpers.
    //! Ctrl-C must then be passed on by hand, or an agent would keep running.
    use std::fs::File;
    use std::io;
    use std::os::fd::FromRawFd;
    use std::os::unix::process::CommandExt;
    use std::process::Command;
    use std::ptr::null_mut;
    use std::sync::atomic::{AtomicI32, Ordering};
    use std::sync::Once;

    /// One slot per child that runs at the same time.
    static CURRENT: [AtomicI32; 16] = [const { AtomicI32::new(0) }; 16];

    extern "C" fn forward(signal: libc::c_int) {
        // SAFETY: kill, signal and raise are async-signal-safe.
        unsafe {
            for slot in &CURRENT {
                let pid = slot.load(Ordering::SeqCst);
                if pid > 0 {
                    libc::kill(-pid, libc::SIGTERM);
                }
            }
            libc::signal(signal, libc::SIG_DFL);
            libc::raise(signal);
        }
    }

    pub fn track(pid: i32) {
        static INSTALL: Once = Once::new();
        INSTALL.call_once(|| {
            for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
                // SAFETY: forward only calls async-signal-safe functions.
                unsafe {
                    libc::signal(
                        signal,
                        forward as extern "C" fn(libc::c_int) as libc::sighandler_t,
                    );
                }
            }
        });
        swap(0, pid);
    }

    pub fn release(pid: i32) {
        swap(pid, 0);
    }

    fn swap(from: i32, to: i32) {
        let free = |slot: &&AtomicI32| {
            slot.compare_exchange(from, to, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        };
        CURRENT.iter().find(free);
    }

    pub fn kill(pid: i32, signal: libc::c_int) {
        // SAFETY: the unreaped child still owns this group id.
        unsafe {
            libc::kill(-pid, signal);
        }
    }

    pub fn attach_terminal(cmd: &mut Command) -> io::Result<File> {
        let (mut main, mut side) = (0, 0);
        let mut size = libc::winsize {
            ws_row: 40,
            ws_col: 120,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: all pointers reference live storage; the descriptors are owned below.
        let (main, side) = unsafe {
            if libc::openpty(
                &mut main,
                &mut side,
                null_mut(),
                null_mut(),
                std::ptr::addr_of_mut!(size),
            ) != 0
            {
                return Err(io::Error::last_os_error());
            }
            for fd in [main, side] {
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
            (File::from_raw_fd(main), File::from_raw_fd(side))
        };
        cmd.stdin(side.try_clone()?)
            .stdout(side.try_clone()?)
            .stderr(side);
        // SAFETY: setsid and ioctl are async-signal-safe and touch only the child.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        if std::env::var_os("TERM").is_none_or(|t| t == "dumb") {
            cmd.env("TERM", "xterm-256color");
        }
        Ok(main)
    }

    /// Block until exit without reaping, so wait4 can still report usage.
    pub fn wait_exit(pid: u32) {
        // SAFETY: info is writable storage; WNOWAIT leaves the child waitable.
        unsafe {
            let mut info = std::mem::zeroed();
            while libc::waitid(
                libc::P_PID,
                pid as _,
                &mut info,
                libc::WEXITED | libc::WNOWAIT,
            ) != 0
                && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted
            {}
        }
    }
}

fn stop(child: &mut Child, rx: &mpsc::Receiver<Signal>) {
    #[cfg(unix)]
    {
        let pid = child.id() as i32;
        let wait = |limit: Duration| {
            let end = Instant::now() + limit;
            loop {
                match rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
                    Ok(Signal::Exit(_)) => return true,
                    Ok(_) => {}
                    Err(_) => return false,
                }
            }
        };
        group::kill(pid, libc::SIGTERM);
        let exited = wait(Duration::from_secs(2));
        // Also ends helpers that ignored SIGTERM. The leader is not reaped yet.
        group::kill(pid, libc::SIGKILL);
        if !exited {
            wait(Duration::from_secs(10));
        }
    }
    #[cfg(not(unix))]
    {
        let _ = rx;
        let _ = child.kill();
    }
}

fn start(cmd: &mut Command, tty: bool) -> Result<(Child, Option<File>)> {
    #[cfg(unix)]
    let terminal = if tty {
        Some(group::attach_terminal(cmd).context("could not open a pseudo terminal")?)
    } else {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
        None
    };
    #[cfg(not(unix))]
    let terminal = None;
    if !tty {
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    }
    let child = cmd.spawn()?;
    Ok((child, terminal))
}

pub(super) fn observe(argv: &[String], probe: &Probe) -> Result<Trace> {
    let command = |argv: &[String]| {
        let mut cmd = direct(argv);
        if let Some(dir) = &probe.dir {
            cmd.current_dir(dir);
        }
        cmd
    };
    if let Some(prepare) = &probe.prepare {
        let status = command(prepare)
            .status()
            .with_context(|| format!("could not run --prepare {}", prepare[0]))?;
        ensure!(status.success(), "--prepare failed: {status}");
    }
    let files: Vec<_> = probe
        .marks
        .iter()
        .filter_map(|m| match &m.trigger {
            Trigger::File(path) => Some((m.name.clone(), path.clone(), stamp(path))),
            Trigger::Text(_) => None,
        })
        .collect();
    let mut cmd = command(argv);
    let begin = Instant::now();
    let (mut child, terminal) =
        start(&mut cmd, probe.tty).with_context(|| format!("could not run {}", argv[0]))?;
    let spawned = begin.elapsed().as_secs_f64() * 1000.;
    // Drops our copies of the terminal; otherwise its end is never reported.
    drop(cmd);
    let root = child.id() as i32;
    #[cfg(unix)]
    group::track(root);
    let shared = Arc::new(Shared {
        start: begin,
        root,
        marks: probe.marks.clone(),
        until: probe.until.clone(),
        track_idle: probe.idle.is_some(),
        seen: Mutex::new(Seen::default()),
    });
    let (tx, rx) = mpsc::channel();
    let mut readers = 0;
    let mut read = |input: Box<dyn Read + Send>, terminal: Option<File>| {
        let (shared, tx) = (shared.clone(), tx.clone());
        readers += 1;
        thread::spawn(move || scan(input, &shared, terminal, &tx));
    };
    if let Some(t) = terminal {
        read(Box::new(t.try_clone()?), Some(t));
    }
    if let Some(out) = child.stdout.take() {
        read(Box::new(out), None);
    }
    if let Some(err) = child.stderr.take() {
        read(Box::new(err), None);
    }
    #[cfg(unix)]
    {
        let (shared, tx, pid) = (shared.clone(), tx.clone(), child.id());
        thread::spawn(move || {
            group::wait_exit(pid);
            let _ = tx.send(Signal::Exit(shared.now()));
        });
    }
    let done = Arc::new(AtomicBool::new(false));
    let poller = (probe.tree || !files.is_empty()).then(|| {
        let (shared, tx, done, tree) = (shared.clone(), tx.clone(), done.clone(), probe.tree);
        thread::spawn(move || {
            let mut family = Tree::default();
            loop {
                let last = done.load(Ordering::SeqCst);
                if tree {
                    family.look(shared.root, shared.now());
                }
                for (name, path, before) in &files {
                    let now = stamp(path);
                    if now.is_some() && now != *before {
                        shared.hit(&[name], shared.now(), &tx);
                    }
                }
                if last {
                    return family.events;
                }
                thread::sleep(POLL);
            }
        })
    });

    let deadline = begin + probe.timeout;
    let (mut exit, mut ended, mut quiet_since) = (None, 0, None::<Instant>);
    let mut drain = None::<Instant>;
    let mut stopped = false;
    let mut timed_out = false;
    loop {
        let now = Instant::now();
        let idle_at = probe
            .idle
            .zip(quiet_since)
            .filter(|_| exit.is_none())
            .map(|(idle, last)| last + idle);
        let next = drain.or(idle_at).map_or(deadline, |t| t.min(deadline));
        #[cfg(not(unix))]
        let next = if exit.is_none() {
            if child.try_wait()?.is_some() {
                exit = Some(shared.now());
                drain = Some(now + Duration::from_millis(250));
                continue;
            }
            next.min(now + POLL)
        } else {
            next
        };
        match rx.recv_timeout(next.saturating_duration_since(now)) {
            Ok(Signal::Output(at)) => quiet_since = Some(at),
            Ok(Signal::Until) => {
                stopped = true;
                break;
            }
            Ok(Signal::Eof) => ended += 1,
            Ok(Signal::Exit(ms)) => {
                exit = Some(ms);
                // A helper left behind can hold the pipe open forever.
                drain = Some(Instant::now() + Duration::from_millis(250));
            }
            Err(RecvTimeoutError::Timeout) if exit.is_some() => break,
            Err(_) => {
                let now = Instant::now();
                if idle_at.is_some_and(|t| now >= t) {
                    stopped = true;
                    break;
                }
                if now >= deadline {
                    timed_out = true;
                    break;
                }
            }
        }
        if exit.is_some() && ended == readers {
            break;
        }
    }
    if stopped || timed_out {
        stop(&mut child, &rx);
    }
    done.store(true, Ordering::SeqCst);
    let tree = poller
        .map(|p| p.join().unwrap_or_default())
        .unwrap_or_default();
    #[cfg(unix)]
    group::release(root);
    // Read disk I/O before reaping; proc_pid_rusage cannot inspect a reaped PID.
    let exit_io = watch::io_bytes(root);
    let queued_ms = watch::queued_ms(root);
    let (cpu_ms, rss_bytes, status) = crate::timer::reap(child)?;

    let mut seen = shared.seen.lock().unwrap_or_else(|e| e.into_inner());
    let mut points = vec![Point {
        phase: "spawned".into(),
        ms: spawned,
        cpu_ms: cpu_ms.map(|_| 0.),
        io_read_bytes: None,
        io_write_bytes: None,
    }];
    points.append(&mut seen.points);
    if probe.idle.is_some() {
        if let Some(ms) = seen.last_output {
            points.push(Point {
                phase: "settled".into(),
                ms,
                cpu_ms: None,
                io_read_bytes: None,
                io_write_bytes: None,
            });
        }
    }
    let reached = || {
        points
            .iter()
            .map(|p| p.phase.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    if timed_out {
        bail!(
            "{} timed out after {} ms; reached: {}",
            argv[0],
            probe.timeout.as_millis(),
            reached()
        );
    }
    if !stopped {
        ensure!(
            status.success(),
            "{} failed: {status}; reached: {}",
            argv[0],
            reached()
        );
        if let Some(ms) = exit {
            points.push(Point {
                phase: "exit".into(),
                ms,
                cpu_ms,
                io_read_bytes: exit_io.map(|(r, _)| r),
                io_write_bytes: exit_io.map(|(_, w)| w),
            });
        }
    }
    Ok(Trace {
        points,
        cpu_ms,
        rss_bytes,
        queued_ms,
        stopped,
        tree,
    })
}

pub(super) fn load() -> Option<(f64, usize)> {
    #[cfg(unix)]
    {
        let mut v = [0f64; 1];
        // SAFETY: the buffer holds the one requested sample.
        let n = unsafe { libc::getloadavg(v.as_mut_ptr(), 1) };
        let cpus = thread::available_parallelism().map_or(1, |n| n.get());
        (n == 1).then_some((v[0], cpus))
    }
    #[cfg(not(unix))]
    None
}

pub(super) fn load_note(load: Option<(f64, usize)>) -> String {
    match load {
        Some((l, cpus)) if l > cpus as f64 => format!(
            "\nBusy host: load {l:.0} on {cpus} CPUs. Wall times are inflated; trust CPU ms and paired changes.\n"
        ),
        _ => String::new(),
    }
}

fn middle(mut v: Vec<f64>) -> Option<f64> {
    v.sort_unstable_by(f64::total_cmp);
    (!v.is_empty()).then(|| median(&v))
}

fn kind(busy: f64) -> &'static str {
    if busy >= 0.7 {
        "computing"
    } else if busy < 0.3 {
        "waiting"
    } else {
        "mixed"
    }
}

/// Phases in the order of their median time, spawn first.
fn timeline(traces: &[Trace]) -> Vec<String> {
    let mut names: Vec<(String, f64)> = Vec::new();
    for p in traces.iter().flat_map(|t| &t.points) {
        if names.iter().all(|(n, _)| *n != p.phase) {
            let times = traces.iter().filter_map(|t| t.at(&p.phase)).map(|p| p.ms);
            names.push((p.phase.clone(), middle(times.collect()).unwrap_or(0.)));
        }
    }
    names.sort_by(|a, b| a.1.total_cmp(&b.1));
    names.into_iter().map(|(n, _)| n).collect()
}

pub(super) fn run(args: &ArgMatches) -> Result<()> {
    let commands = args
        .get_many::<String>("commands")
        .context("expected at least one command")?
        .collect::<Vec<_>>();
    let argv = commands
        .iter()
        .map(|c| words(c))
        .collect::<Result<Vec<_>>>()?;
    let mut probe = Probe::from_args(args)?;
    probe.tree = args.get_flag("tree");
    ensure!(
        !probe.tree || cfg!(any(target_os = "macos", target_os = "linux")),
        "--tree is only supported on macOS and Linux"
    );
    let n = argv.len();
    let runs = integer(args, "runs");
    let warmup = integer(args, "warmup");
    let noise = required_number(args, "noise-pct", 100.)?;
    let before = load();
    for round in 0..warmup {
        for i in order(n, round) {
            observe(&argv[i], &probe).with_context(|| format!("command {}, warmup", i + 1))?;
        }
    }
    let mut series: Vec<Vec<Trace>> = (0..n).map(|_| Vec::with_capacity(runs)).collect();
    for round in 0..runs {
        for i in order(n, round) {
            series[i].push(
                observe(&argv[i], &probe)
                    .with_context(|| format!("command {}, round {}", i + 1, round + 1))?,
            );
        }
    }
    let lines: Vec<_> = series.iter().map(|s| timeline(s)).collect();
    let widest = lines.iter().map(Vec::len).max().unwrap_or(1);
    let alpha = 0.05 / ((2 * n - 1) * widest) as f64;
    let mut message = format!(
        "{runs} rounds  ·  balanced order  ·  {warmup} warmup\n{}",
        load_note(before)
    );
    let mut rows = Vec::<Value>::new();
    let mut missing = Vec::new();
    for (i, traces) in series.iter().enumerate() {
        writeln!(message, "\n#{} {}", i + 1, commands[i])?;
        writeln!(
            message,
            "    at ms       p95   step ms    CPU ms  busy   phase{}",
            if i > 0 { "   vs #1" } else { "" }
        )?;
        let mut phases = Vec::<Value>::new();
        let mut largest = (0f64, String::new(), None::<f64>);
        for (k, name) in lines[i].iter().enumerate() {
            let hits: Vec<_> = traces.iter().filter_map(|t| t.at(name)).collect();
            let seen = hits.len();
            let at = describe(hits.iter().map(|p| p.ms).collect(), alpha);
            let cpu = middle(hits.iter().filter_map(|p| p.cpu_ms).collect());
            let previous = k.checked_sub(1).map(|k| &lines[i][k]);
            let steps: Vec<_> = traces
                .iter()
                .filter_map(|t| {
                    let now = t.at(name)?;
                    let old = previous.and_then(|p| t.at(p));
                    // The first step is the operating system creating the process.
                    let used = now
                        .cpu_ms
                        .zip(old.and_then(|o| o.cpu_ms))
                        .map(|(a, b)| a - b);
                    Some((now.ms - old.map_or(0., |o| o.ms), used))
                })
                .collect();
            let step = middle(steps.iter().map(|s| s.0).collect()).unwrap_or(0.);
            let step_cpu = middle(steps.iter().filter_map(|s| s.1).collect());
            let busy = step_cpu.filter(|_| step > 0.).map(|c| (c / step).max(0.));
            if step > largest.0 {
                largest = (step, name.clone(), busy);
            }
            let other: Option<Vec<_>> = (i > 0)
                .then(|| {
                    traces
                        .iter()
                        .zip(&series[0])
                        .map(|(b, a)| {
                            let (b, a) = (b.at(name)?.ms, a.at(name)?.ms);
                            (a > 0.).then_some(100. * (b / a - 1.))
                        })
                        .collect()
                })
                .flatten();
            let versus = other.map(|v| {
                let d = describe(v, alpha);
                let decision = verdict(d.median_ci, noise);
                (d, decision)
            });
            let show =
                |v: Option<f64>| v.map_or_else(|| format!("{:>9}", "–"), |v| format!("{v:>9.1}"));
            write!(
                message,
                "{:>9.1} {:>9.1} {step:>9.1} {} {:>4}   {name}",
                at.median,
                at.p95,
                show(cpu),
                busy.map_or_else(|| "–".into(), |b| format!("{:.0}%", b * 100.)),
            )?;
            if seen < runs {
                write!(message, " ({seen}/{runs} runs)")?;
            }
            if let Some((d, decision)) = &versus {
                write!(message, "   {:+.1}% {decision}", d.median)?;
            }
            writeln!(message)?;
            phases.push(json!({"phase":name,"seen":seen,"at_ms":at,"step_ms":step,
                "cpu_ms":cpu,"step_cpu_ms":step_cpu,"busy":busy,"kind":busy.map(kind),
                "vs_first":versus.map(|(d, v)| json!({"change_pct":d,"verdict":v}))}));
        }
        for m in probe.marks.iter() {
            let seen = traces.iter().filter(|t| t.at(&m.name).is_some()).count();
            if seen == 0 {
                writeln!(message, "{:>50}   {} (never seen)", "–", m.name)?;
            }
            if m.required && seen < runs {
                missing.push(format!("#{} {} {seen}/{runs}", i + 1, m.name));
            }
        }
        let total = middle(
            traces
                .iter()
                .filter_map(|t| t.points.iter().map(|p| p.ms).reduce(f64::max))
                .collect(),
        )
        .unwrap_or(0.);
        if total > 0. {
            writeln!(
                message,
                "          longest step: until {} ({:.0}% of the run{})",
                largest.1,
                100. * largest.0 / total,
                largest
                    .2
                    .map_or_else(String::new, |b| format!(", {}", kind(b)))
            )?;
        }
        let queued = middle(traces.iter().filter_map(|t| t.queued_ms).collect());
        if let Some(q) = queued.filter(|q| *q >= 1.) {
            writeln!(
                message,
                "          main process queued for a CPU: {q:.1} ms"
            )?;
        }
        if let Some(tree) = traces.first().map(|t| &t.tree).filter(|t| !t.is_empty()) {
            writeln!(message, "          processes in round 1:")?;
            for e in tree.iter().take(40) {
                let arrow = e
                    .replaced
                    .as_ref()
                    .map_or_else(String::new, |old| format!("{old} → "));
                writeln!(
                    message,
                    "{:>9.1}   {}{arrow}{}",
                    e.ms,
                    "  ".repeat(e.depth),
                    e.name
                )?;
            }
            if tree.len() > 40 {
                writeln!(message, "            … {} more", tree.len() - 40)?;
            }
        }
        rows.push(
            json!({"command":commands[i],"phases":phases,"longest_step":largest.1,"queued_ms":queued,
            "peak_rss_bytes":traces.iter().filter_map(|t| t.rss_bytes).max(),"samples":traces}),
        );
    }
    let host = json!({
        "cpu_model": watch::cpu_model(),
        "cpus": before.map(|(_, c)| c),
        "one_minute": before.map(|(l, _)| l),
    });
    emit(
        args,
        "phases",
        json!({"rounds":runs,"warmup":warmup,"noise_pct":noise,"alpha_per_interval":alpha,
        "load":before.map(|(l, cpus)| json!({"one_minute":l,"cpus":cpus})),"host":host,"tty":probe.tty,
        "until":probe.until,"commands":rows,
        "platform":[std::env::consts::OS,std::env::consts::ARCH]}),
        message.trim_end(),
    )?;
    ensure!(missing.is_empty(), "mark not seen: {}", missing.join("; "));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_sequences_are_not_visible_text() {
        let first = |s: &[u8]| {
            let mut e = Escape::default();
            s.iter().position(|b| e.visible(*b))
        };
        assert_eq!(first(b"\x1b[?1049h\x1b[2J \r\n"), None);
        assert_eq!(first(b"\x1b]0;title\x07\x1b]11;?\x1b\\\x1b(B"), None);
        assert_eq!(first(b"\x1b[31mhi"), Some(5));
    }

    #[test]
    fn a_mark_split_across_reads_is_found() {
        struct Parts(Vec<&'static [u8]>);
        impl Read for Parts {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.0.is_empty() {
                    return Ok(0);
                }
                let part = self.0.remove(0);
                buf[..part.len()].copy_from_slice(part);
                Ok(part.len())
            }
        }
        let shared = Shared {
            start: Instant::now(),
            root: std::process::id() as i32,
            marks: Arc::new(vec![Mark {
                name: "ready".into(),
                trigger: Trigger::Text(b"server ready".to_vec()),
                required: true,
            }]),
            until: None,
            track_idle: false,
            seen: Mutex::new(Seen::default()),
        };
        let (tx, _rx) = mpsc::channel();
        scan(
            Parts(vec![b"boot ser", b"ver re", b"ady now"]),
            &shared,
            None,
            &tx,
        );
        let seen = shared.seen.into_inner().unwrap();
        let names: Vec<_> = seen.points.iter().map(|p| p.phase.as_str()).collect();
        assert_eq!(names, ["first_output", "ready"]);
    }
}
