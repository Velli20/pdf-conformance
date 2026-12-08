//! Cached PDFium read outcomes for a corpus revision, allowing `--read-only` runs to
//! compare Safe-PDF's document-open and page-count behavior without re-running PDFium.

use crate::{
    corpus::{self, CorpusKind},
    fetch,
    model::ReadOutput,
    process, run,
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

/// Default file name written under a corpus checkout.
pub const REFERENCE_READS_FILE: &str = "reference-reads.json";

/// PDFium's document-open outcome for one case.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReferenceReadEntry {
    /// PDFium page count, when PDFium opened the document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pages: Option<usize>,
    /// PDFium open failure message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Cached PDFium read outcomes for one corpus revision and PDFium library.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ReferenceReads {
    /// Corpus name.
    pub corpus: String,
    /// Corpus commit revision, if known.
    pub corpus_revision: Option<String>,
    /// PDFium library identity (`fetch::pdfium_identity` or `"PDFium ..."`).
    pub pdfium: String,
    /// Outcomes keyed by case id.
    pub cases: BTreeMap<String, ReferenceReadEntry>,
}

impl ReferenceReads {
    /// Loads cached reference reads from JSON.
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))
    }

    /// Writes the reference reads as pretty-printed JSON.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut text = serde_json::to_string_pretty(self)?;
        text.push('\n');
        fs::write(path, text)?;
        Ok(())
    }

    /// Fills `read`'s reference fields from the cache when `case_id` is present.
    pub fn apply_to_read(&self, case_id: &str, read: &mut ReadOutput) -> bool {
        let Some(entry) = self.cases.get(case_id) else {
            return false;
        };
        read.reference_pages = entry.pages;
        read.reference_error.clone_from(&entry.error);
        true
    }
}

/// Settings for collecting PDFium read outcomes across a corpus.
pub struct ReferenceReadOptions {
    /// Corpus kind.
    pub kind: CorpusKind,
    /// Corpus checkout.
    pub root: PathBuf,
    /// Substring filter on case ids.
    pub filter: Option<String>,
    /// Exact case ids; empty selects every case.
    pub cases: Vec<String>,
    /// Parallel workers.
    pub jobs: usize,
    /// Worker time and memory limits.
    pub limits: process::Limits,
    /// PDFium shared library.
    pub pdfium: PathBuf,
    /// Output JSON path.
    pub out: PathBuf,
}

/// Collects PDFium's page count and open error for every selected case and saves JSON.
pub fn run(options: &ReferenceReadOptions) -> Result<()> {
    let cases = corpus::select(
        options.kind.cases(&options.root)?,
        options.filter.as_deref(),
        &options.cases,
    )?;
    let total = cases.len();
    let done = AtomicUsize::new(0);
    let entries = run::in_parallel(
        options.jobs,
        &cases,
        |_, case| -> Result<(String, ReferenceReadEntry)> {
            let entry = read_reference_case(case, &options.pdfium, options.limits)?;
            let finished = done.fetch_add(1, Ordering::SeqCst).saturating_add(1);
            if finished.is_multiple_of(250) || finished == total {
                println!("[{finished}/{total}] reference-reads {}", case.id);
            }
            Ok((case.id.clone(), entry))
        },
    )
    .into_iter()
    .collect::<Result<BTreeMap<_, _>>>()?;

    let reads = ReferenceReads {
        corpus: options.kind.as_str().to_owned(),
        corpus_revision: fetch::revision(&options.root),
        pdfium: format!("PDFium {}", fetch::pdfium_identity(&options.pdfium)?),
        cases: entries,
    };
    reads.save(&options.out)?;
    println!(
        "Saved {} reference reads to {}",
        reads.cases.len(),
        options.out.display()
    );
    Ok(())
}

fn read_reference_case(
    case: &crate::model::Case,
    pdfium: &Path,
    limits: process::Limits,
) -> Result<ReferenceReadEntry> {
    if !case.path.is_file() {
        return Ok(ReferenceReadEntry {
            pages: None,
            error: Some(format!("missing PDF {}", case.path.display())),
        });
    }
    let mut command = process::worker_command()?;
    command
        .arg("read")
        .arg("--pdf")
        .arg(&case.path)
        .arg("--skip-safe");
    run::add_pdfium(&mut command, pdfium);
    if let Some(password) = &case.password {
        command.arg("--password").arg(password);
    }
    let (read, evidence) = process::execute::<ReadOutput>(command, limits)?;
    Ok(match read {
        Some(output) => ReferenceReadEntry {
            pages: output.reference_pages,
            error: output.reference_error,
        },
        None => ReferenceReadEntry {
            pages: None,
            error: Some(if evidence.timed_out {
                format!("PDFium timed out after {} ms", evidence.elapsed_ms)
            } else if evidence.memory_exceeded {
                "PDFium memory limit exceeded".to_owned()
            } else {
                format!("PDFium crashed ({})", evidence.exit_status)
            }),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_applies_cached_reference_reads() {
        let dir =
            std::env::temp_dir().join(format!("pdf-conformance-ref-reads-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("reference-reads.json");

        let mut cases = BTreeMap::new();
        cases.insert(
            "ok".to_owned(),
            ReferenceReadEntry {
                pages: Some(5),
                error: None,
            },
        );
        cases.insert(
            "bad".to_owned(),
            ReferenceReadEntry {
                pages: None,
                error: Some("password required".to_owned()),
            },
        );
        let original = ReferenceReads {
            corpus: "pdfium".to_owned(),
            corpus_revision: Some("abc123".to_owned()),
            pdfium: "PDFium libpdfium.so (sha256 deadbeef)".to_owned(),
            cases,
        };
        original.save(&path).unwrap();
        let loaded = ReferenceReads::load(&path).unwrap();
        assert_eq!(loaded.cases, original.cases);

        let mut read = ReadOutput::default();
        assert!(loaded.apply_to_read("ok", &mut read));
        assert_eq!(read.reference_pages, Some(5));
        assert_eq!(read.reference_error, None);

        let mut err_read = ReadOutput::default();
        assert!(loaded.apply_to_read("bad", &mut err_read));
        assert_eq!(err_read.reference_pages, None);
        assert_eq!(
            err_read.reference_error.as_deref(),
            Some("password required")
        );

        assert!(!loaded.apply_to_read("missing", &mut err_read));
        let _ = fs::remove_dir_all(&dir);
    }
}
