//! Read-only inspection of a process and its descendants. Executable names only:
//! command lines can hold secrets.
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub(super) struct Event {
    pub ms: f64,
    pub depth: usize,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replaced: Option<String>,
}

const MAX_PROCESSES: usize = 4096;

/// The root and every living descendant as (pid, depth), parents first.
pub(super) fn family(root: i32) -> Vec<(i32, usize)> {
    let mut all = vec![(root, 0)];
    let mut seen_large = std::collections::HashSet::new();
    let mut next = 0;
    while next < all.len() && all.len() < MAX_PROCESSES {
        let (pid, depth) = all[next];
        next += 1;
        for child in sys::children(pid) {
            let duplicate = if all.len() < 32 {
                all.iter().any(|(known, _)| *known == child)
            } else {
                if seen_large.is_empty() {
                    seen_large.extend(all.iter().map(|(known, _)| *known));
                }
                !seen_large.insert(child)
            };
            if !duplicate {
                all.push((child, depth + 1));
            }
        }
    }
    all
}

/// CPU time and disk I/O bytes accumulated so far by the process tree in a single pass.
pub(super) fn usage(root: i32) -> (Option<f64>, Option<(u64, u64)>) {
    let (mut cpu, mut io) = sys::usage(root);
    if cpu.is_none() && io.is_none() {
        return (None, None);
    }
    for (pid, _) in family(root).into_iter().skip(1) {
        let (child_cpu, child_io) = sys::usage(pid);
        if let Some(c) = child_cpu {
            cpu = Some(cpu.unwrap_or(0.) + c);
        }
        if let Some((cr, cw)) = child_io {
            let (r, w) = io.unwrap_or((0, 0));
            io = Some((r + cr, w + cw));
        }
    }
    (cpu, io)
}

/// Disk I/O bytes accumulated so far by the process tree (macOS only via rusage_info_v2).
pub(super) fn io_bytes(root: i32) -> Option<(u64, u64)> {
    let mut io = sys::usage(root).1?;
    for (pid, _) in family(root).into_iter().skip(1) {
        if let Some((cr, cw)) = sys::usage(pid).1 {
            io.0 += cr;
            io.1 += cw;
        }
    }
    Some(io)
}

/// Time the main process was ready to run but had no CPU. Read before reaping.
pub(super) fn queued_ms(pid: i32) -> Option<f64> {
    sys::queued_ms(pid)
}

/// Host CPU model string when exposed by the OS without external processes.
pub(super) fn cpu_model() -> Option<String> {
    sys::cpu_model()
}

/// Notes new processes and replaced executables between two looks.
#[derive(Default)]
pub(super) struct Tree {
    known: Vec<(i32, String)>,
    pub events: Vec<Event>,
}

impl Tree {
    pub fn look(&mut self, root: i32, ms: f64) {
        for (pid, depth) in family(root) {
            let Some(name) = sys::name(pid) else {
                continue;
            };
            let replaced = match self.known.iter_mut().find(|(p, _)| *p == pid) {
                Some((_, old)) if *old == name => continue,
                Some((_, old)) => Some(std::mem::replace(old, name.clone())),
                None => {
                    self.known.push((pid, name.clone()));
                    None
                }
            };
            self.events.push(Event {
                ms,
                depth,
                name,
                replaced,
            });
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn basename(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_owned()
}

#[cfg(target_os = "macos")]
mod sys {
    use std::mem::{size_of_val, MaybeUninit};
    use std::sync::OnceLock;

    pub fn children(pid: i32) -> Vec<i32> {
        let mut buf = [0i32; 1024];
        // SAFETY: the buffer is writable for the passed size.
        let found = unsafe {
            libc::proc_listchildpids(pid, buf.as_mut_ptr().cast(), size_of_val(&buf) as i32)
        };
        if found <= 0 {
            return vec![];
        }
        // The return unit differs between libproc calls; unused slots stay zero.
        buf.iter().copied().take_while(|p| *p > 0).collect()
    }

    pub fn name(pid: i32) -> Option<String> {
        let mut buf = [0u8; 4096];
        // SAFETY: the buffer is writable for the passed size.
        let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
        (n > 0).then(|| super::basename(&String::from_utf8_lossy(&buf[..n as usize])))
    }

    #[allow(deprecated)] // libc points to another crate for these two fields.
    fn tick_ms() -> f64 {
        static TICK: OnceLock<f64> = OnceLock::new();
        *TICK.get_or_init(|| {
            let mut base = libc::mach_timebase_info { numer: 1, denom: 1 };
            // SAFETY: base is valid writable storage.
            unsafe {
                libc::mach_timebase_info(&mut base);
            }
            base.numer as f64 / base.denom.max(1) as f64 / 1e6
        })
    }

    pub fn usage(pid: i32) -> (Option<f64>, Option<(u64, u64)>) {
        let mut info = MaybeUninit::<libc::rusage_info_v2>::zeroed();
        // SAFETY: the buffer has the layout requested by RUSAGE_INFO_V2.
        let result =
            unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V2, info.as_mut_ptr().cast()) };
        if result != 0 {
            return (None, None);
        }
        // SAFETY: zeroed storage, filled by the successful call.
        let u = unsafe { info.assume_init() };
        let ticks =
            u.ri_user_time + u.ri_system_time + u.ri_child_user_time + u.ri_child_system_time;
        (
            Some(ticks as f64 * tick_ms()),
            Some((u.ri_diskio_bytesread, u.ri_diskio_byteswritten)),
        )
    }

    pub fn queued_ms(pid: i32) -> Option<f64> {
        let mut info = MaybeUninit::<libc::rusage_info_v4>::zeroed();
        // SAFETY: the buffer has the layout requested by RUSAGE_INFO_V4.
        let result =
            unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, info.as_mut_ptr().cast()) };
        if result != 0 {
            return None;
        }
        // SAFETY: zeroed storage, filled by the successful call.
        let u = unsafe { info.assume_init() };
        // Runnable time includes the time spent running.
        let waited = u
            .ri_runnable_time
            .saturating_sub(u.ri_user_time + u.ri_system_time);
        Some(waited as f64 * tick_ms())
    }

    pub fn cpu_model() -> Option<String> {
        let name = b"machdep.cpu.brand_string\0";
        let mut len = 0usize;
        // SAFETY: null output buffer queries required length only.
        if unsafe {
            libc::sysctlbyname(
                name.as_ptr().cast(),
                std::ptr::null_mut(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        } != 0
            || len == 0
            || len > 512
        {
            return None;
        }
        let mut buf = vec![0u8; len];
        // SAFETY: buf holds len writable bytes.
        if unsafe {
            libc::sysctlbyname(
                name.as_ptr().cast(),
                buf.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        } != 0
        {
            return None;
        }
        let s = String::from_utf8_lossy(&buf[..len]);
        let trimmed = s.trim_end_matches('\0').trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    }
}

#[cfg(target_os = "linux")]
mod sys {
    use std::fs;

    pub fn children(pid: i32) -> Vec<i32> {
        let Ok(tasks) = fs::read_dir(format!("/proc/{pid}/task")) else {
            return vec![];
        };
        tasks
            .flatten()
            .filter_map(|t| fs::read_to_string(t.path().join("children")).ok())
            .flat_map(|s| {
                s.split_whitespace()
                    .filter_map(|p| p.parse().ok())
                    .collect::<Vec<i32>>()
            })
            .collect()
    }

    pub fn name(pid: i32) -> Option<String> {
        fs::read_link(format!("/proc/{pid}/exe"))
            .ok()
            .map(|p| super::basename(&p.to_string_lossy()))
            .or_else(|| {
                fs::read_to_string(format!("/proc/{pid}/comm"))
                    .ok()
                    .map(|s| s.trim().to_owned())
            })
    }

    pub fn usage(pid: i32) -> (Option<f64>, Option<(u64, u64)>) {
        (cpu_ms(pid), io_bytes(pid))
    }

    fn cpu_ms(pid: i32) -> Option<f64> {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // The second field may contain spaces and parentheses.
        let rest = &stat[stat.rfind(')')? + 1..];
        let ticks: u64 = rest
            .split_whitespace()
            .skip(11)
            .take(4)
            .filter_map(|v| v.parse::<u64>().ok())
            .sum();
        // SAFETY: sysconf has no preconditions.
        let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        (hz > 0).then_some(ticks as f64 * 1000. / hz as f64)
    }

    fn io_bytes(pid: i32) -> Option<(u64, u64)> {
        let raw = fs::read_to_string(format!("/proc/{pid}/io")).ok()?;
        let mut r = None;
        let mut w = None;
        for line in raw.lines() {
            if let Some(v) = line.strip_prefix("read_bytes: ") {
                r = v.trim().parse().ok();
            } else if let Some(v) = line.strip_prefix("write_bytes: ") {
                w = v.trim().parse().ok();
            }
        }
        r.zip(w)
    }

    pub fn queued_ms(pid: i32) -> Option<f64> {
        let raw = fs::read_to_string(format!("/proc/{pid}/schedstat")).ok()?;
        let ns: u64 = raw.split_whitespace().nth(1)?.parse().ok()?;
        Some(ns as f64 / 1e6)
    }

    pub fn cpu_model() -> Option<String> {
        let raw = fs::read_to_string("/proc/cpuinfo").ok()?;
        raw.lines().find_map(|line| {
            let (k, v) = line.split_once(':')?;
            matches!(k.trim(), "model name" | "Hardware" | "Processor")
                .then(|| v.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod sys {
    pub fn children(_: i32) -> Vec<i32> {
        vec![]
    }
    pub fn name(_: i32) -> Option<String> {
        None
    }
    pub fn usage(_: i32) -> (Option<f64>, Option<(u64, u64)>) {
        (None, None)
    }
    pub fn queued_ms(_: i32) -> Option<f64> {
        None
    }
    pub fn cpu_model() -> Option<String> {
        None
    }
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests {
    use super::*;

    #[test]
    fn sees_a_child_and_agrees_with_getrusage() {
        let me = std::process::id() as i32;
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .unwrap();
        let family = family(me);
        assert!(family.contains(&(child.id() as i32, 1)), "{:?}", family);
        child.kill().unwrap();
        child.wait().unwrap();

        let end = std::time::Instant::now() + std::time::Duration::from_millis(120);
        while std::time::Instant::now() < end {
            std::hint::black_box(0u64);
        }
        // SAFETY: usage is writable storage of the requested type.
        let expected = unsafe {
            let mut u = std::mem::zeroed::<libc::rusage>();
            libc::getrusage(libc::RUSAGE_SELF, &mut u);
            (u.ru_utime.tv_sec + u.ru_stime.tv_sec) as f64 * 1000.
                + (u.ru_utime.tv_usec + u.ru_stime.tv_usec) as f64 / 1000.
        };
        let own = sys::usage(me).0.unwrap();
        // Catches a wrong clock unit (a factor of 41 on Apple Silicon).
        assert!(
            own > expected * 0.5 - 20. && own < expected * 2. + 100.,
            "{} vs {}",
            own,
            expected
        );
    }
}
