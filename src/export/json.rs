use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::to_vec_pretty;

use super::Exporter;
use crate::benchmark::benchmark_result::BenchmarkResult;
use crate::metric::{Metric, MetricSelection, Stats};

use anyhow::Result;

mod metadata;
use metadata::Metadata;

const JSON_SCHEMA_VERSION: u32 = 2;

#[derive(Serialize)]
struct HyperfineSummary<'a> {
    schema_version: u32,
    metadata: &'a Metadata,
    primary_metric: &'static str,
    results: Vec<JsonBenchmarkResult<'a>>,
}

#[derive(Serialize)]
struct JsonBenchmarkResult<'a> {
    #[serde(flatten)]
    result: &'a BenchmarkResult,
    summary: BTreeMap<&'static str, StatisticalSummary>,
}

#[derive(Serialize)]
struct StatisticalSummary {
    #[serde(skip_serializing_if = "Option::is_none")]
    unit: Option<&'static str>,
    count: usize,
    mean: f64,
    stddev: Option<f64>,
    median: f64,
    min: f64,
    max: f64,
}

impl StatisticalSummary {
    fn new(metric: Metric, stats: Stats) -> Self {
        Self {
            unit: match metric.base_unit().symbol {
                "s" => Some("second"),
                "B" => Some("byte"),
                _ => None,
            },
            count: stats.count,
            mean: stats.mean,
            stddev: stats.stddev,
            median: stats.median,
            min: stats.min,
            max: stats.max,
        }
    }
}

#[derive(Default)]
pub struct JsonExporter {
    metadata: Metadata,
}

impl JsonExporter {
    fn summary<'a>(
        &'a self,
        results: &'a [BenchmarkResult],
        metrics: &[MetricSelection],
    ) -> HyperfineSummary<'a> {
        HyperfineSummary {
            schema_version: JSON_SCHEMA_VERSION,
            metadata: &self.metadata,
            primary_metric: metrics[0].metric.name(),
            results: results
                .iter()
                .map(|result| JsonBenchmarkResult {
                    result,
                    summary: Metric::ALL
                        .iter()
                        .copied()
                        .filter_map(|metric| {
                            metric.summarize(&result.measurements).map(|stats| {
                                (metric.name(), StatisticalSummary::new(metric, stats))
                            })
                        })
                        .collect(),
                })
                .collect(),
        }
    }

    pub(super) fn write_line(
        &self,
        writer: &mut impl std::io::Write,
        result: &BenchmarkResult,
        metrics: &[MetricSelection],
    ) -> Result<()> {
        serde_json::to_writer(
            &mut *writer,
            &self.summary(std::slice::from_ref(result), metrics),
        )?;
        writer.write_all(b"\n")?;
        writer.flush()?;
        Ok(())
    }
}

impl Exporter for JsonExporter {
    fn serialize(
        &self,
        results: &[BenchmarkResult],
        metrics: &[MetricSelection],
    ) -> Result<Vec<u8>> {
        let mut output = to_vec_pretty(&self.summary(results, metrics))?;
        output.push(b'\n');
        Ok(output)
    }
}
/// A regular JSON file is a valid snapshot after *each* completed benchmark.
/// Replace only the closing delimiters. A new measurement is formatted before
/// the last good prefix is touched, never by serializing its predecessors.
pub(super) struct Snapshot<W> {
    exporter: JsonExporter,
    writer: W,
    end: u64,
}

impl<W: std::io::Write + std::io::Seek> Snapshot<W> {
    pub(super) fn new(writer: W) -> Self {
        Self {
            exporter: JsonExporter::default(),
            writer,
            end: 0,
        }
    }

    pub(super) fn append(
        &mut self,
        result: &BenchmarkResult,
        metrics: &[MetricSelection],
    ) -> Result<()> {
        const CLOSE: &[u8] = b"\n  ]\n}\n";
        let mut bytes = Vec::new();
        if self.end == 0 {
            // Derive the envelope (including metadata) from the same serializer
            // as stdout. The single-record test guards the formatting contract.
            let empty = to_vec_pretty(&self.exporter.summary(&[], metrics))?;
            let prefix = empty
                .strip_suffix(b"]\n}")
                .ok_or_else(|| anyhow::anyhow!("unexpected JSON envelope"))?;
            bytes.extend_from_slice(prefix);
        } else {
            bytes.push(b',');
        }
        let row = self.exporter.summary(std::slice::from_ref(result), metrics);
        let pretty = to_vec_pretty(&row.results[0])?;
        for line in pretty.split(|&c| c == b'\n') {
            bytes.extend_from_slice(b"\n    ");
            bytes.extend_from_slice(line);
        }
        if self.end != 0 {
            self.writer.seek(std::io::SeekFrom::Start(self.end))?;
        }
        bytes.extend_from_slice(CLOSE);
        self.writer.write_all(&bytes)?;
        self.end += (bytes.len() - CLOSE.len()) as u64;
        Ok(())
    }
}

#[cfg(test)]
mod snapshot_tests {
    use super::*;
    use std::io::{Cursor, Seek, SeekFrom, Write};

    #[derive(Default)]
    struct Observed {
        output: Cursor<Vec<u8>>,
        written: usize,
    }
    impl Write for Observed {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            let n = self.output.write(buf)?;
            self.written += n;
            Ok(n)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl Seek for Observed {
        fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
            self.output.seek(pos)
        }
    }

    #[test]
    fn every_prefix_is_byte_identical_and_writes_only_one_record() -> Result<()> {
        let mut stream = Snapshot::new(Observed::default());
        let metrics = [MetricSelection::default()];
        let mut rows = vec![];
        for i in 0..24 {
            rows.push(BenchmarkResult {
                command: format!("cmd {i} \\\"\n  ]\n}} é"),
                measurements: crate::benchmark::measurement::Measurements::new(vec![
                    Default::default(),
                ]),
                ..Default::default()
            });
            stream.append(rows.last().unwrap(), &metrics)?;
            let full = stream.exporter.serialize(&rows, &metrics)?;
            assert_eq!(stream.writer.output.get_ref(), &full);
            assert!(stream.writer.written <= full.len() + 8 * i);
        }
        Ok(())
    }
}
