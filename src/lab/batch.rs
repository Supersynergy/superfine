//! Amortize process startup without changing the order of the argument stream.
//! Commands are trusted, explicit argv prefixes. Never interpolate through a shell.
use super::{capture, integer, text, words, LIMIT};
use anyhow::{ensure, Context, Result};
use clap::ArgMatches;
use std::io::{self, Read, Write};
use std::process::{Command, Stdio};

fn invoke(prefix: &[String], items: &[&str], verify: bool, output: &mut Vec<u8>) -> Result<()> {
    if !verify {
        let status = Command::new(&prefix[0])
            .args(&prefix[1..])
            .args(items)
            .stdin(Stdio::null())
            .status()
            .context("could not launch batch")?;
        ensure!(status.success(), "batch failed: {status}");
        return Ok(());
    }
    let mut argv = prefix.to_vec();
    let mut reference = Vec::new();
    for &item in items {
        argv.push(item.into());
        let bytes = capture(&argv)?;
        argv.pop();
        ensure!(
            (output.len() + reference.len() + bytes.len()) as u64 <= LIMIT,
            "verified output exceeds 8 MiB"
        );
        reference.extend(bytes);
    }
    argv.extend(items.iter().map(|s| s.to_string()));
    let actual = capture(&argv)?;
    ensure!(
        reference == actual,
        "batch output differs from single-item output"
    );
    output.extend(actual);
    Ok(())
}

pub(super) fn run(args: &ArgMatches) -> Result<()> {
    let path = text(args, "input");
    let prefix = words(text(args, "prefix"))?;
    let size = integer(args, "size");
    let verify = args.get_flag("verify");
    let delimiter = if args.get_flag("null") { '\0' } else { '\n' };
    let data = if path == "-" {
        let mut buf = String::new();
        io::stdin()
            .lock()
            .take(LIMIT + 1)
            .read_to_string(&mut buf)?;
        ensure!(buf.len() as u64 <= LIMIT, "input exceeds 8 MiB");
        buf
    } else {
        super::read_file(path)?
    };
    let inputs = || {
        data.split_terminator(delimiter)
            .map(|s| {
                if delimiter == '\n' {
                    s.strip_suffix('\r').unwrap_or(s)
                } else {
                    s
                }
            })
            .filter(|s| !s.is_empty())
    };
    let limit = if cfg!(windows) { 12 * 1024 } else { 64 * 1024 };
    let base = prefix.iter().map(|s| s.len() + 1).sum::<usize>();
    let accepts_options = prefix.last().is_some_and(|s| s == "--");
    // Reject malformed arguments before launching any process.
    for item in inputs() {
        ensure!(
            !item.contains('\0') && item.len() + 1 + base <= limit,
            "invalid or oversized argument"
        );
        ensure!(
            !item.starts_with('-') || accepts_options,
            "option-like input; use a command ending in -- if it supports that terminator"
        );
    }
    let mut verified = vec![];
    let mut group = Vec::with_capacity(size);
    let mut bytes = base;
    for item in inputs() {
        if group.len() == size || bytes + item.len() + 1 > limit {
            invoke(&prefix, &group, verify, &mut verified)?;
            group.clear();
            bytes = base;
        }
        group.push(item);
        bytes += item.len() + 1;
    }
    if !group.is_empty() {
        invoke(&prefix, &group, verify, &mut verified)?;
    }
    if verify {
        io::stdout().lock().write_all(&verified)?;
    }
    Ok(())
}
