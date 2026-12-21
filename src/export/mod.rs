use std::fs::{File, OpenOptions};
use std::io::{self, Write};

mod asciidoc;
mod csv;
mod json;
mod markdown;
mod markup;
mod orgmode;
#[cfg(test)]
mod tests;

use self::asciidoc::AsciidocExporter;
use self::csv::CsvExporter;
use self::json::JsonExporter;
use self::markdown::MarkdownExporter;
use self::orgmode::OrgmodeExporter;

use crate::benchmark::benchmark_result::BenchmarkResult;
use crate::metric::MetricSelection;
use crate::output::console_writeln;

use anyhow::{Context, Result};
use clap::ArgMatches;

/// The desired form of exporter to use for a given file.
#[derive(Clone)]
pub enum ExportType {
    /// Asciidoc Table
    Asciidoc,

    /// CSV (comma separated values) format
    Csv,

    /// JSON format
    Json,

    /// Markdown table
    Markdown,

    /// Emacs org-mode tables
    Orgmode,
}

/// Interface for different exporters.
trait Exporter {
    /// Export the given entries using a nonempty list of selected metrics, primary first.
    fn serialize(
        &self,
        results: &[BenchmarkResult],
        metrics: &[MetricSelection],
    ) -> Result<Vec<u8>>;
}

pub enum ExportTarget {
    File(String),
    Stdout,
}

struct ExporterWithTarget {
    exporter: Box<dyn Exporter>,
    target: ExportTarget,
}

/// Handles the management of multiple file exporters.
pub struct ExportManager {
    exporters: Vec<ExporterWithTarget>,
    json_file: Option<json::Snapshot<File>>,
    json_lines: Option<(JsonExporter, io::BufWriter<File>)>,
    metrics: Vec<MetricSelection>,
}

impl ExportManager {
    /// Build the ExportManager that will export the results specified
    /// in the given ArgMatches
    pub fn from_cli_arguments(matches: &ArgMatches, metrics: &[MetricSelection]) -> Result<Self> {
        validate_targets(matches)?;
        let mut export_manager = Self {
            exporters: vec![],
            json_lines: None,
            json_file: None,
            metrics: metrics.to_vec(),
        };
        {
            let mut add_exporter = |flag, exporttype| -> Result<()> {
                if let Some(filename) = matches.get_one::<String>(flag) {
                    export_manager.add_exporter(exporttype, filename)?;
                }
                Ok(())
            };
            add_exporter("export-asciidoc", ExportType::Asciidoc)?;
            add_exporter("export-json", ExportType::Json)?;
            add_exporter("export-csv", ExportType::Csv)?;
            add_exporter("export-markdown", ExportType::Markdown)?;
            add_exporter("export-orgmode", ExportType::Orgmode)?;
        }
        if let Some(path) = matches.get_one::<String>("export-json-lines") {
            let file = File::create(path)
                .with_context(|| format!("Could not create JSON Lines file '{path}'"))?;
            export_manager.json_lines = Some((JsonExporter::default(), io::BufWriter::new(file)));
        }
        Ok(export_manager)
    }

    /// Add an additional exporter to the ExportManager
    pub fn add_exporter(&mut self, export_type: ExportType, filename: &str) -> Result<()> {
        if matches!(export_type, ExportType::Json)
            && filename != "-"
            && std::fs::metadata(filename).map_or_else(
                |e| e.kind() == std::io::ErrorKind::NotFound,
                |m| m.is_file(),
            )
        {
            let file = File::create(filename)
                .with_context(|| format!("Could not create export file '{filename}'"))?;
            self.json_file = Some(json::Snapshot::new(file));
            return Ok(());
        }
        let exporter: Box<dyn Exporter> = match export_type {
            ExportType::Asciidoc => Box::<AsciidocExporter>::default(),
            ExportType::Csv => Box::<CsvExporter>::default(),
            ExportType::Json => Box::<JsonExporter>::default(),
            ExportType::Markdown => Box::<MarkdownExporter>::default(),
            ExportType::Orgmode => Box::<OrgmodeExporter>::default(),
        };

        self.exporters.push(ExporterWithTarget {
            exporter,
            target: if filename == "-" {
                ExportTarget::Stdout
            } else {
                let _ = File::create(filename)
                    .with_context(|| format!("Could not create export file '{filename}'"))?;
                ExportTarget::File(filename.to_string())
            },
        });

        Ok(())
    }

    pub fn needs_snapshot(&self) -> bool {
        !self.exporters.is_empty()
    }

    pub fn write_record(&mut self, result: &BenchmarkResult) -> Result<()> {
        if let Some(snapshot) = &mut self.json_file {
            snapshot
                .append(result, &self.metrics)
                .context("Failed to update JSON snapshot")?;
        }
        if let Some((exporter, writer)) = &mut self.json_lines {
            exporter
                .write_line(writer, result, &self.metrics)
                .context("Failed to write JSON Lines record")?;
        }
        Ok(())
    }

    /// Write the given results to all Exporters. The 'intermediate' flag specifies
    /// whether this is being called while still performing benchmarks, or if this
    /// is the final call after all benchmarks have been finished. In the former case,
    /// results are written to all file targets (to always have them up to date, even
    /// if a benchmark fails). In the latter case, we only print to stdout targets (in
    /// order not to clutter the output of hyperfine with intermediate results).
    pub fn write_results(&self, results: &[BenchmarkResult], intermediate: bool) -> Result<()> {
        for e in &self.exporters {
            let content = || e.exporter.serialize(results, &self.metrics);

            match e.target {
                ExportTarget::File(ref filename) => {
                    if intermediate {
                        write_to_file(filename, &content()?)?
                    }
                }
                ExportTarget::Stdout => {
                    if !intermediate {
                        let mut stdout = io::stdout().lock();
                        console_writeln!(stdout)?;
                        console_writeln!(stdout, "{}", String::from_utf8(content()?).unwrap())?;
                    }
                }
            }
        }
        Ok(())
    }
}

/// Write the given content to a file with the specified name
fn write_to_file(filename: &str, content: &[u8]) -> Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        // Avoid leaving trailing bytes when the new export is shorter.
        .truncate(true)
        .open(filename)?;
    file.write_all(content)
        .with_context(|| format!("Failed to export results to '{filename}'"))
}
// Check aliases before creating *any* files. Canonicalizing the parent also
// covers a target that does not yet exist. On Unix check hard links by inode.
fn validate_targets(matches: &ArgMatches) -> Result<()> {
    use std::path::Path;
    let mut paths = Vec::new();
    for flag in [
        "export-json",
        "export-json-lines",
        "export-csv",
        "export-asciidoc",
        "export-markdown",
        "export-orgmode",
    ] {
        let Some(value) = matches.get_one::<String>(flag) else {
            continue;
        };
        if value == "-" {
            continue;
        }
        let path = Path::new(value);
        let canonical = match path.canonicalize() {
            Ok(p) => p,
            Err(e) if e.kind() == io::ErrorKind::NotFound && !path.is_symlink() => {
                let parent = path
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("."));
                parent
                    .canonicalize()?
                    .join(path.file_name().context("missing export file name")?)
            }
            Err(e) => return Err(e.into()),
        };
        let identity = file_identity(&canonical);
        for (prev, name, id) in &paths {
            let aliases = &canonical == name || (identity.is_some() && &identity == id);
            #[cfg(any(windows, target_os = "macos"))]
            let aliases = aliases
                || canonical
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&std::path::PathBuf::as_path(name).to_string_lossy());
            anyhow::ensure!(
                !aliases,
                "--{prev} and --{flag} must use different output files"
            );
        }
        paths.push((flag, canonical, identity));
    }
    Ok(())
}

#[cfg(unix)]
fn file_identity(path: &std::path::Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    path.metadata().ok().map(|m| (m.dev(), m.ino()))
}

#[cfg(windows)]
fn file_identity(path: &std::path::Path) -> Option<(u64, u64)> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    let file = OpenOptions::new()
        .access_mode(0)
        .read(true)
        .open(path)
        .ok()?;
    let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
    // SAFETY: the file outlives the call; success initializes the output record.
    let info = unsafe {
        if GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) == 0 {
            return None;
        }
        info.assume_init()
    };
    Some((
        u64::from(info.dwVolumeSerialNumber),
        u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow),
    ))
}

#[cfg(not(any(windows, unix)))]
fn file_identity(_: &std::path::Path) -> Option<(u64, u64)> {
    None
}
