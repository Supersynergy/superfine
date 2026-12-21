//! One record per completed parameter, bounded memory in both directions.
use super::{
    integer,
    race::{measure, Sample},
    text, words, LIMIT,
};
use anyhow::{ensure, Context, Result};
use clap::ArgMatches;
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};

#[derive(Serialize, Deserialize, PartialEq, Debug)]
#[serde(deny_unknown_fields)]
struct Plan {
    schema: String,
    version: String,
    key: String,
    argv: Vec<String>,
    from: u64,
    to: u64,
    step: u64,
    runs: usize,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    n: u64,
    samples: Vec<Sample>,
}

fn append(file: &mut File, record: &impl Serialize) -> Result<()> {
    let mut line = serde_json::to_vec(record)?;
    ensure!((line.len() as u64) < LIMIT, "record too long");
    line.push(b'\n');
    file.write_all(&line)?;
    // Flush this line, not all preceding results again.
    file.sync_data()?;
    Ok(())
}

fn read_line(reader: &mut impl BufRead, buf: &mut Vec<u8>) -> Result<usize> {
    buf.clear();
    let n = reader.take(LIMIT + 1).read_until(b'\n', buf)?;
    ensure!(n as u64 <= LIMIT, "oversized checkpoint");
    Ok(n)
}

fn recover(file: &mut File, plan: &Plan) -> Result<u64> {
    let mut reader = BufReader::new(&mut *file);
    let mut buf = vec![];
    let n = read_line(&mut reader, &mut buf)?;
    ensure!(
        buf.ends_with(b"\n") && serde_json::from_slice::<Plan>(&buf)? == *plan,
        "sweep plan or source key changed; choose another file"
    );
    let mut offset = n as u64;
    let mut next = plan.from;
    loop {
        let n = read_line(&mut reader, &mut buf)?;
        if n == 0 {
            break;
        }
        if !buf.ends_with(b"\n") {
            // A crash before the commit marker: only this suffix may be replayed.
            ensure!(
                next <= plan.to && buf.starts_with(b"{"),
                "invalid checkpoint suffix"
            );
            reader.get_mut().set_len(offset)?;
            break;
        }
        let row: Record = serde_json::from_slice(&buf).context("corrupt committed sweep record")?;
        ensure!(
            next <= plan.to
                && row.n == next
                && row.samples.len() == plan.runs
                && row.samples.iter().all(|s| s.ms >= 0. && s.cpu_ms >= 0.),
            "invalid sequence or samples at {next}"
        );
        next += plan.step;
        offset += n as u64;
    }
    file.seek(SeekFrom::Start(offset))?;
    Ok(next)
}

pub(super) fn run(args: &ArgMatches) -> Result<()> {
    let plan = Plan {
        schema: "superfine/sweep/3".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        key: text(args, "key").to_owned(),
        argv: words(text(args, "template"))?,
        from: integer(args, "from") as u64,
        to: integer(args, "to") as u64,
        step: integer(args, "step") as u64,
        runs: integer(args, "runs"),
    };
    ensure!(
        plan.from <= plan.to && plan.argv.iter().any(|a| a.contains("{n}")),
        "use an ascending range and include {{n}} in the command"
    );
    let resume = args.get_flag("resume");
    let path = text(args, "out");
    let mut file = OpenOptions::new()
        .create_new(!resume)
        .read(true)
        .write(true)
        .open(path)
        .context("use a new sweep file or --resume with a matching key")?;
    ensure!(
        file.metadata()?.is_file(),
        "checkpoint must be a regular file"
    );
    file.try_lock().context("another writer holds this sweep")?;
    let mut n = if resume {
        recover(&mut file, &plan)?
    } else {
        append(&mut file, &plan)?;
        plan.from
    };
    let skipped = (n - plan.from) / plan.step;
    let mut count = 0u64;
    while n <= plan.to {
        let argv = plan
            .argv
            .iter()
            .map(|s| s.replace("{n}", &n.to_string()))
            .collect::<Vec<_>>();
        let samples = (0..plan.runs)
            .map(|_| measure(&argv, None))
            .collect::<Result<Vec<_>>>()
            .with_context(|| format!("sweep interrupted at {n}; committed prefix is safe"))?;
        append(&mut file, &Record { n, samples })?;
        n += plan.step;
        count += 1;
    }
    writeln!(
        std::io::stdout().lock(),
        "{count} completed, {skipped} reused  →  {path}"
    )?;
    Ok(())
}
