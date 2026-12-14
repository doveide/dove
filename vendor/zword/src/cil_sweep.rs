//! Bounded, resumable pseudocode sweeps of the managed PE MethodDef table.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::cil_pseudocode_store::{
    CilPseudocodeArtifact, Profile, build_pseudocode_batch_with_snapshot,
    sweep_inventory_with_snapshot,
};
use crate::store::{is_redirect, object_directory, validate_binary_id};
use crate::sweep::{SweepResultStatus, SweepStatus, publish_json, read_json_for_store};
use crate::sweep_results::{
    self, BatchRecord, Isolated, checked_directory, claim_batch, is_transient, isolate_batch,
    open_checked_lock, transient_member,
};

pub const MAX_SWEEP_SLICE_METHODS: usize = sweep_results::MAX_BATCH_ROWS;
pub const MAX_SWEEP_PAGE_ENTRIES: usize = 128;
const MAX_SWEEP_METHODS: usize = 1_000_000;
const MAX_PLAN_BYTES: u64 = 4096;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    binary_id: String,
    profile: String,
    method_count: usize,
}

impl Plan {
    fn id(&self) -> Result<String> {
        Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(self)?)))
    }

    fn validate(&self) -> Result<Profile> {
        ensure!(
            self.method_count <= MAX_SWEEP_METHODS,
            "CIL sweep requires a bounded inventory of at most {MAX_SWEEP_METHODS} MethodDefs"
        );
        Profile::from_name(&self.profile)
    }
}

#[derive(Debug, Serialize)]
pub struct Progress {
    pub binary_id: String,
    pub sweep_id: String,
    pub status: SweepStatus,
    pub method_count: usize,
    pub pending: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub processed_this_call: Option<usize>,
    pub complete: usize,
    pub partial: usize,
    pub unsupported: usize,
    pub failed: usize,
}

#[derive(Debug, Serialize)]
pub struct Page {
    pub binary_id: String,
    pub sweep_id: String,
    pub offset: usize,
    pub entries: Vec<Entry>,
    pub next_offset: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct Entry {
    pub token: u32,
    pub result: Option<MethodResult>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MethodStatus {
    Complete,
    Partial,
    Unsupported,
    Failed,
    Absent,
}

impl MethodStatus {
    fn from_artifact(status: &str) -> Result<Self> {
        match status {
            "complete" => Ok(Self::Complete),
            "partial" => Ok(Self::Partial),
            "unsupported" => Ok(Self::Unsupported),
            "failed" => Ok(Self::Failed),
            "absent" => Ok(Self::Absent),
            _ => bail!("invalid CIL pseudocode artifact status"),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MethodResult {
    pub status: MethodStatus,
    pub artifact_id: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredResult {
    sweep_id: String,
    token: u32,
    result: MethodResult,
}

impl BatchRecord for StoredResult {
    fn status(&self) -> SweepResultStatus {
        match self.result.status {
            MethodStatus::Complete => SweepResultStatus::Complete,
            MethodStatus::Partial => SweepResultStatus::Partial,
            // Absent bodies retain their own status in the row. Batch filenames
            // and progress counts classify them as unsupported.
            MethodStatus::Unsupported | MethodStatus::Absent => SweepResultStatus::Unsupported,
            MethodStatus::Failed => SweepResultStatus::Failed,
        }
    }
}

/// Prepare a plan for a caller-verified snapshot of a managed PE.
pub fn prepare_with_snapshot(root: &Path, binary_id: &str, path: &Path) -> Result<Progress> {
    validate_binary_id(binary_id)?;
    let plan = Plan {
        binary_id: binary_id.to_owned(),
        profile: Profile::CURRENT.name().to_owned(),
        method_count: sweep_inventory_with_snapshot(root, binary_id, path)?,
    };
    plan.validate()?;
    let sweep_id = plan.id()?;
    let directory = sweep_directory(root, binary_id, &sweep_id, true)?;
    checked_directory(&directory, "claims", true)?;
    checked_directory(&directory, "results", true)?;
    let manifest = directory.join("plan.json");
    if !manifest.try_exists()? {
        let prepare = open_checked_lock(&directory.join("prepare.lock"))?;
        prepare.lock()?;
        if !manifest.try_exists()? {
            publish_json(&manifest, &plan, MAX_PLAN_BYTES)?;
        }
    }
    Runner::open(root, binary_id, &sweep_id)?.progress()
}

/// Keep a validated immutable plan while independent workers share disk results.
pub struct Runner {
    root: PathBuf,
    plan: Plan,
    profile: Profile,
    sweep_id: String,
    directory: PathBuf,
}

impl Runner {
    pub fn open(root: &Path, binary_id: &str, sweep_id: &str) -> Result<Self> {
        let directory = sweep_directory(root, binary_id, sweep_id, false)?;
        let manifest = directory.join("plan.json");
        let metadata = fs::symlink_metadata(&manifest)?;
        ensure!(
            !is_redirect(&metadata) && metadata.is_file(),
            "invalid CIL sweep plan file"
        );
        let plan: Plan = read_json_for_store(root, &manifest, MAX_PLAN_BYTES)?;
        let profile = plan.validate()?;
        ensure!(
            plan.id()? == sweep_id && plan.binary_id == binary_id,
            "CIL sweep plan digest or binary ID mismatch"
        );
        Ok(Self {
            root: root.to_owned(),
            plan,
            profile,
            sweep_id: sweep_id.to_owned(),
            directory,
        })
    }

    pub fn progress(&self) -> Result<Progress> {
        let results = checked_directory(&self.directory, "results", false)?;
        Ok(self.summarize(&self.statuses(&results)?, None))
    }

    /// Resolve the verified snapshot only after acquiring claims for pending rows.
    ///
    /// A MethodDef whose build panics is recorded as failed with a
    /// `panic: ` diagnostic and the rest of the slice is published. A
    /// transient store or I/O error records no row until
    /// `MAX_TRANSIENT_ATTEMPTS` attempts, counted in the claim file, have
    /// ended that way; the row then fails with a `retries_exhausted: `
    /// diagnostic. `processed_this_call` counts published rows.
    pub fn run_with_snapshot(
        &self,
        max_methods: usize,
        open: impl FnOnce() -> Result<PathBuf>,
    ) -> Result<Progress> {
        ensure!(
            (1..=MAX_SWEEP_SLICE_METHODS).contains(&max_methods),
            "CIL sweep slice budget must be 1..={MAX_SWEEP_SLICE_METHODS}"
        );
        let results = checked_directory(&self.directory, "results", true)?;
        let claims_dir = checked_directory(&self.directory, "claims", true)?;
        let claims = claim_batch(&claims_dir, 0, max_methods, || self.statuses(&results))?;
        let mut processed = claims.len();
        if processed != 0 {
            let path = open()?;
            let tokens: Vec<_> = claims
                .iter()
                .map(|(index, _)| method_token(*index))
                .collect();
            // A panic in one MethodDef becomes that row's failure only.
            let artifacts = isolate_batch(&tokens, |tokens| {
                build_pseudocode_batch_with_snapshot(
                    &self.root,
                    &self.plan.binary_id,
                    tokens,
                    &path,
                    self.profile,
                )
            })?;
            let failed = |diagnostic| MethodResult {
                status: MethodStatus::Failed,
                artifact_id: None,
                error: Some(diagnostic),
            };
            let mut rows = Vec::with_capacity(processed);
            for (((index, claim), token), artifact) in claims.iter().zip(tokens).zip(artifacts) {
                let result = match artifact {
                    Isolated::Panicked(diagnostic) => failed(diagnostic),
                    // A store or I/O error may not repeat. Leave the row
                    // pending until its bounded attempts are used.
                    Isolated::Built(Err(error)) if is_transient(&error) => {
                        match transient_member(claim, &error) {
                            Some(diagnostic) => failed(diagnostic),
                            None => continue,
                        }
                    }
                    Isolated::Built(artifact) => self.method_result(token, artifact)?,
                };
                rows.push((
                    *index,
                    StoredResult {
                        sweep_id: self.sweep_id.clone(),
                        token,
                        result,
                    },
                ));
            }
            processed = rows.len();
            if processed != 0 {
                sweep_results::publish_batch(&results, &rows)?;
            }
        }
        drop(claims);
        Ok(self.summarize(&self.statuses(&results)?, Some(processed)))
    }

    fn method_result(
        &self,
        token: u32,
        artifact: Result<CilPseudocodeArtifact>,
    ) -> Result<MethodResult> {
        let artifact = match artifact {
            Ok(artifact) => artifact,
            Err(error) => {
                return Ok(MethodResult {
                    status: MethodStatus::Failed,
                    artifact_id: None,
                    error: Some(bounded_message(&format!("{error:#}"))),
                });
            }
        };
        ensure!(
            artifact.metadata.binary_id == self.plan.binary_id
                && artifact.metadata.token == token
                && artifact.metadata.schema_version == self.profile.schema_version(),
            "unexpected CIL pseudocode artifact for MethodDef {token:#010x}"
        );
        validate_binary_id(&artifact.artifact_id)?;
        Ok(MethodResult {
            status: MethodStatus::from_artifact(&artifact.metadata.status)?,
            artifact_id: Some(artifact.artifact_id),
            error: artifact
                .metadata
                .diagnostics
                .first()
                .map(|d| bounded_message(d)),
        })
    }

    fn statuses(&self, results: &Path) -> Result<Vec<Option<SweepResultStatus>>> {
        sweep_results::scan_batch_statuses_for_store(&self.root, results, self.plan.method_count, 0)
    }

    fn summarize(
        &self,
        statuses: &[Option<SweepResultStatus>],
        processed_this_call: Option<usize>,
    ) -> Progress {
        let method_count = self.plan.method_count;
        let mut progress = Progress {
            binary_id: self.plan.binary_id.clone(),
            sweep_id: self.sweep_id.clone(),
            status: SweepStatus::Pending,
            method_count,
            pending: 0,
            processed_this_call,
            complete: 0,
            partial: 0,
            unsupported: 0,
            failed: 0,
        };
        for status in statuses {
            match status {
                None => progress.pending += 1,
                Some(SweepResultStatus::Complete) => progress.complete += 1,
                Some(SweepResultStatus::Partial) => progress.partial += 1,
                Some(SweepResultStatus::Unsupported) => progress.unsupported += 1,
                Some(SweepResultStatus::Failed) => progress.failed += 1,
            }
        }
        progress.status = match progress.pending {
            0 if progress.complete == method_count => SweepStatus::Complete,
            0 if progress.unsupported == method_count => SweepStatus::Unsupported,
            0 if progress.failed == method_count => SweepStatus::Failed,
            0 => SweepStatus::Partial,
            pending if pending == method_count => SweepStatus::Pending,
            _ => SweepStatus::InProgress,
        };
        progress
    }
}

pub(crate) fn read_integrity(
    root: &Path,
    binary_id: &str,
    sweep_id: &str,
    offset: usize,
    limit: usize,
) -> Result<sweep_results::IntegrityPage> {
    let runner = Runner::open(root, binary_id, sweep_id)?;

    let first_body = 0;
    let results = checked_directory(&runner.directory, "results", false)?;
    let index = sweep_results::scan_batches_for_store(
        root,
        &results,
        runner.plan.method_count,
        first_body,
    )?;
    index.integrity_page(
        &results,
        binary_id,
        sweep_id,
        first_body,
        offset,
        limit,
        |row, saved: &StoredResult| validate_result_row(sweep_id, method_token(row), saved),
    )
}

fn validate_result_row(sweep_id: &str, token: u32, row: &StoredResult) -> Result<()> {
    ensure!(
        row.sweep_id == sweep_id && row.token == token,
        "CIL sweep result MethodDef or plan mismatch"
    );
    if let Some(artifact_id) = &row.result.artifact_id {
        validate_binary_id(artifact_id)?;
    } else {
        ensure!(
            row.result.status == MethodStatus::Failed && row.result.error.is_some(),
            "CIL sweep MethodDef result lacks an artifact ID or failure diagnostic"
        );
    }
    Ok(())
}

pub fn read_page(
    root: &Path,
    binary_id: &str,
    sweep_id: &str,
    offset: usize,
    limit: usize,
) -> Result<Page> {
    ensure!(
        (1..=MAX_SWEEP_PAGE_ENTRIES).contains(&limit),
        "CIL sweep page limit must be 1..={MAX_SWEEP_PAGE_ENTRIES}"
    );
    let runner = Runner::open(root, binary_id, sweep_id)?;
    let method_count = runner.plan.method_count;
    ensure!(
        offset <= method_count,
        "CIL sweep offset exceeds MethodDef count"
    );
    let end = (offset + limit).min(method_count);
    let mut entries: Vec<_> = (offset..end)
        .map(|index| Entry {
            token: method_token(index),
            result: None,
        })
        .collect();
    let results = checked_directory(&runner.directory, "results", false)?;
    let index = sweep_results::scan_batches_for_store(root, &results, method_count, 0)?;
    index.visit_records(&results, offset..end, |index, row: StoredResult| {
        let entry = &mut entries[index - offset];
        validate_result_row(sweep_id, entry.token, &row)?;
        entry.result = Some(row.result);
        Ok(())
    })?;
    Ok(Page {
        binary_id: binary_id.to_owned(),
        sweep_id: sweep_id.to_owned(),
        offset,
        entries,
        next_offset: (end < method_count).then_some(end),
    })
}

fn method_token(index: usize) -> u32 {
    0x0600_0001 + index as u32
}

fn sweep_directory(root: &Path, binary_id: &str, sweep_id: &str, create: bool) -> Result<PathBuf> {
    validate_binary_id(binary_id)?;
    validate_binary_id(sweep_id).context("invalid CIL sweep ID")?;
    let object = object_directory(root, binary_id, false)?;
    let sweeps = checked_directory(&object, "cil-sweeps", create)?;
    checked_directory(&sweeps, sweep_id, create)
}

fn bounded_message(message: &str) -> String {
    message.chars().take(512).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        cil_pseudocode_store,
        store::{Materialization, default_max_input_bytes, snapshot_input},
    };

    struct TestRoot {
        path: PathBuf,
        cleanup: bool,
    }

    impl TestRoot {
        fn new() -> Self {
            #[cfg(windows)]
            {
                static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                let sequence = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let path = PathBuf::from(std::env::var_os("LOCALAPPDATA").expect("LOCALAPPDATA"))
                    .join(format!("zword-cil-sweep-{}-{sequence}", std::process::id()));
                Self {
                    path,
                    cleanup: true,
                }
            }
            #[cfg(not(windows))]
            {
                Self {
                    path: std::env::temp_dir(),
                    cleanup: false,
                }
            }
        }
    }

    impl Drop for TestRoot {
        fn drop(&mut self) {
            if self.cleanup {
                let _ = fs::remove_dir_all(&self.path);
            }
        }
    }

    fn test_materialization() -> Result<(TestRoot, Materialization)> {
        let root = TestRoot::new();
        let materialization = Materialization::new(&root.path)?;
        Ok((root, materialization))
    }

    #[cfg(windows)]
    #[test]
    fn local_plan_with_public_file_acl_is_refused() -> Result<()> {
        let (_test_root, scratch) = test_materialization()?;
        let root = scratch.directory();
        let binary_id = "a".repeat(64);
        object_directory(root, &binary_id, true)?;
        ensure!(
            crate::store::trust::origin(root) == crate::store::trust::Origin::Local,
            "test store was not local"
        );
        let plan = Plan {
            binary_id: binary_id.clone(),
            profile: Profile::CURRENT.name().to_owned(),
            method_count: 0,
        };
        let sweep_id = plan.id()?;
        let directory = sweep_directory(root, &binary_id, &sweep_id, true)?;
        let manifest = directory.join("plan.json");
        publish_json(&manifest, &plan, MAX_PLAN_BYTES)?;
        Runner::open(root, &binary_id, &sweep_id)?;
        let changed = std::process::Command::new("icacls")
            .arg(&manifest)
            .arg("/grant")
            .arg("*S-1-1-0:(M)")
            .output()?;
        ensure!(changed.status.success(), "icacls could not change plan ACL");
        let refused = Runner::open(root, &binary_id, &sweep_id)
            .err()
            .context("a public Local CIL plan was admitted")?;
        ensure!(
            refused
                .downcast_ref::<crate::store::trust::UnsafeLocalCache>()
                .is_some(),
            "unexpected Local plan refusal: {refused:#}"
        );
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn public_nonempty_result_directory_refuses_cil_publication() -> Result<()> {
        let (_test_root, scratch) = test_materialization()?;
        let root = scratch.directory();
        let binary_id = "e".repeat(64);
        object_directory(root, &binary_id, true)?;
        let plan = Plan {
            binary_id: binary_id.clone(),
            profile: Profile::CURRENT.name().to_owned(),
            method_count: 0,
        };
        let sweep_id = plan.id()?;
        let directory = sweep_directory(root, &binary_id, &sweep_id, true)?;
        checked_directory(&directory, "claims", true)?;
        let results = checked_directory(&directory, "results", true)?;
        publish_json(&directory.join("plan.json"), &plan, MAX_PLAN_BYTES)?;
        let runner = Runner::open(root, &binary_id, &sweep_id)?;
        fs::write(results.join("existing"), b"occupied")?;
        let changed = std::process::Command::new("icacls")
            .arg(&results)
            .arg("/grant")
            .arg("*S-1-1-0:(OI)(CI)(R)")
            .output()?;
        ensure!(
            changed.status.success(),
            "icacls could not change result ACL"
        );
        let refused = runner
            .run_with_snapshot(1, || panic!("no CIL methods need a source"))
            .err()
            .context("a public result directory admitted a CIL sweep write")?;
        ensure!(
            format!("{refused:#}").contains("confidential directory")
                || format!("{refused:#}").contains("access list"),
            "unexpected result-directory refusal: {refused:#}"
        );
        Ok(())
    }

    /// Build a minimal valid PE32 managed assembly with `method_count` tiny
    /// methods (`ldc.i4.1; ret`) so full parallel sweep, `.cilpack` batching,
    /// offline reads, and integrity checks run without any external fixture.
    fn synthetic_managed_pe(method_count: usize) -> Vec<u8> {
        const TEXT_RVA: u32 = 0x2000;
        const TEXT_OFF: usize = 0x200;
        // Tiny method body at RVA 0x2080: header = (2 << 2) | 2 = 0x0a, ldc.i4.1 (0x17), ret (0x2a).
        const BODY_REL: usize = 0x80;
        const META_REL: usize = 0x100;

        let strings = b"\0Test\0Demo\0Run\0";
        let blobs = [0u8, 3, 0x00, 0x00, 0x08]; // static int32 ()
        // #~ stream: valid tables TypeDef (bit 2) and MethodDef (bit 6).
        let mut tables = Vec::new();
        tables.extend_from_slice(&0u32.to_le_bytes()); // Reserved
        tables.push(2); // MajorVersion
        tables.push(0); // MinorVersion
        tables.push(0); // HeapSizes (all 2-byte indices)
        tables.push(1); // Reserved
        let valid_mask: u64 = (1 << 2) | (1 << 6);
        tables.extend_from_slice(&valid_mask.to_le_bytes());
        tables.extend_from_slice(&0u64.to_le_bytes()); // Sorted
        tables.extend_from_slice(&1u32.to_le_bytes()); // TypeDef rows = 1
        tables.extend_from_slice(&(method_count as u32).to_le_bytes()); // MethodDef rows
        // TypeDef #1 (14 bytes): flags=0, name=6("Demo"), ns=1("Test"), extends=0, field_list=1, method_list=1
        tables.extend_from_slice(&[0, 0, 0, 0, 6, 0, 1, 0, 0, 0, 1, 0, 1, 0]);
        // MethodDef rows (14 bytes each): rva, impl=0, flags=0x10(static), name=11("Run"), sig=1, param=1
        let body_rva = TEXT_RVA + BODY_REL as u32;
        for _ in 0..method_count {
            tables.extend_from_slice(&body_rva.to_le_bytes());
            tables.extend_from_slice(&0u16.to_le_bytes());
            tables.extend_from_slice(&0x0010u16.to_le_bytes());
            tables.extend_from_slice(&11u16.to_le_bytes());
            tables.extend_from_slice(&1u16.to_le_bytes());
            tables.extend_from_slice(&1u16.to_le_bytes());
        }
        while !tables.len().is_multiple_of(4) {
            tables.push(0);
        }
        let mut strings_padded = strings.to_vec();
        while !strings_padded.len().is_multiple_of(4) {
            strings_padded.push(0);
        }
        let mut blobs_padded = blobs.to_vec();
        while !blobs_padded.len().is_multiple_of(4) {
            blobs_padded.push(0);
        }

        // BSJB metadata root
        let version = b"v4.0.30319\0\0"; // 12 bytes
        let mut meta = Vec::new();
        meta.extend_from_slice(&0x424a_5342u32.to_le_bytes()); // BSJB
        meta.extend_from_slice(&1u16.to_le_bytes());
        meta.extend_from_slice(&1u16.to_le_bytes());
        meta.extend_from_slice(&0u32.to_le_bytes());
        meta.extend_from_slice(&(version.len() as u32).to_le_bytes());
        meta.extend_from_slice(version);
        meta.extend_from_slice(&0u16.to_le_bytes()); // Flags
        meta.extend_from_slice(&3u16.to_le_bytes()); // 3 streams: #~, #Strings, #Blob
        let hdr_tables = meta.len();
        meta.extend_from_slice(&[0u8; 8]);
        meta.extend_from_slice(b"#~\0\0");
        let hdr_strings = meta.len();
        meta.extend_from_slice(&[0u8; 8]);
        meta.extend_from_slice(b"#Strings\0\0\0\0");
        let hdr_blobs = meta.len();
        meta.extend_from_slice(&[0u8; 8]);
        meta.extend_from_slice(b"#Blob\0\0\0");

        let off_tables = meta.len() as u32;
        meta.extend_from_slice(&tables);
        let off_strings = meta.len() as u32;
        meta.extend_from_slice(&strings_padded);
        let off_blobs = meta.len() as u32;
        meta.extend_from_slice(&blobs_padded);

        meta[hdr_tables..hdr_tables + 4].copy_from_slice(&off_tables.to_le_bytes());
        meta[hdr_tables + 4..hdr_tables + 8].copy_from_slice(&(tables.len() as u32).to_le_bytes());
        meta[hdr_strings..hdr_strings + 4].copy_from_slice(&off_strings.to_le_bytes());
        meta[hdr_strings + 4..hdr_strings + 8]
            .copy_from_slice(&(strings_padded.len() as u32).to_le_bytes());
        meta[hdr_blobs..hdr_blobs + 4].copy_from_slice(&off_blobs.to_le_bytes());
        meta[hdr_blobs + 4..hdr_blobs + 8]
            .copy_from_slice(&(blobs_padded.len() as u32).to_le_bytes());

        let text_len = (META_REL + meta.len()).next_multiple_of(0x200);
        let mut pe = vec![0u8; TEXT_OFF + text_len];
        // DOS header
        pe[0..2].copy_from_slice(b"MZ");
        pe[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        // PE signature + COFF header at 0x80
        let pe_off = 0x80usize;
        pe[pe_off..pe_off + 4].copy_from_slice(b"PE\0\0");
        pe[pe_off + 4..pe_off + 6].copy_from_slice(&0x014cu16.to_le_bytes()); // i386
        pe[pe_off + 6..pe_off + 8].copy_from_slice(&1u16.to_le_bytes()); // 1 section
        let opt_size = 224u16; // PE32 optional header
        pe[pe_off + 20..pe_off + 22].copy_from_slice(&opt_size.to_le_bytes());
        pe[pe_off + 22..pe_off + 24].copy_from_slice(&0x2102u16.to_le_bytes());
        // PE32 optional header at pe_off + 24
        let opt = pe_off + 24;
        pe[opt..opt + 2].copy_from_slice(&0x010bu16.to_le_bytes()); // PE32
        pe[opt + 56..opt + 60]
            .copy_from_slice(&((TEXT_RVA + text_len as u32) + 0x1000).to_le_bytes());
        pe[opt + 60..opt + 64].copy_from_slice(&(TEXT_OFF as u32).to_le_bytes());
        pe[opt + 92..opt + 96].copy_from_slice(&16u32.to_le_bytes()); // NumberOfRvaAndSizes
        // DataDirectory[14] (COM Descriptor / CLI header) at opt + 96 + 14*8 = opt + 208
        pe[opt + 208..opt + 212].copy_from_slice(&TEXT_RVA.to_le_bytes());
        pe[opt + 212..opt + 216].copy_from_slice(&72u32.to_le_bytes());
        // Section header .text at opt + 224
        let sec = opt + opt_size as usize;
        pe[sec..sec + 5].copy_from_slice(b".text");
        pe[sec + 8..sec + 12].copy_from_slice(&(text_len as u32).to_le_bytes());
        pe[sec + 12..sec + 16].copy_from_slice(&TEXT_RVA.to_le_bytes());
        pe[sec + 16..sec + 20].copy_from_slice(&(text_len as u32).to_le_bytes());
        pe[sec + 20..sec + 24].copy_from_slice(&(TEXT_OFF as u32).to_le_bytes());
        pe[sec + 36..sec + 40].copy_from_slice(&0x6000_0020u32.to_le_bytes());
        // CLI header (72 bytes) at TEXT_OFF
        pe[TEXT_OFF..TEXT_OFF + 4].copy_from_slice(&72u32.to_le_bytes()); // cb
        pe[TEXT_OFF + 4..TEXT_OFF + 6].copy_from_slice(&2u16.to_le_bytes()); // MajorRuntimeVersion
        pe[TEXT_OFF + 6..TEXT_OFF + 8].copy_from_slice(&5u16.to_le_bytes()); // MinorRuntimeVersion
        pe[TEXT_OFF + 8..TEXT_OFF + 12]
            .copy_from_slice(&(TEXT_RVA + META_REL as u32).to_le_bytes());
        pe[TEXT_OFF + 12..TEXT_OFF + 16].copy_from_slice(&(meta.len() as u32).to_le_bytes());
        pe[TEXT_OFF + 16..TEXT_OFF + 20].copy_from_slice(&1u32.to_le_bytes()); // ILONLY
        // Tiny method body at TEXT_OFF + BODY_REL
        pe[TEXT_OFF + BODY_REL..TEXT_OFF + BODY_REL + 3].copy_from_slice(&[0x0a, 0x17, 0x2a]);
        // Metadata root at TEXT_OFF + META_REL
        pe[TEXT_OFF + META_REL..TEXT_OFF + META_REL + meta.len()].copy_from_slice(&meta);
        pe
    }

    #[test]
    fn v3_to_v5_plans_sweep_one_managed_assembly_side_by_side() -> Result<()> {
        let (_test_root, scratch) = test_materialization()?;
        let root = scratch.directory();
        let source = root.join("synthetic-3.dll");
        fs::write(&source, synthetic_managed_pe(3))?;
        let snapshot = snapshot_input(&source, root, default_max_input_bytes())?;
        let binary_id = &snapshot.binary_id;

        // A new plan is v5.
        let prepared = prepare_with_snapshot(root, binary_id, &snapshot.path)?;
        assert_eq!(prepared.method_count, 3);
        let current = Runner::open(root, binary_id, &prepared.sweep_id)?
            .run_with_snapshot(3, || Ok(snapshot.path.clone()))?;
        assert_eq!(
            (current.complete, current.pending, current.failed),
            (3, 0, 0)
        );

        let mut plans = vec![(prepared.sweep_id, 5)];
        for schema in [3, 4] {
            let plan = format!(
                r#"{{"binary_id":"{binary_id}","profile":"cil_pseudocode-v{schema}","method_count":3}}"#
            );
            let id = format!("{:x}", Sha256::digest(plan.as_bytes()));
            let directory = sweep_directory(root, binary_id, &id, true)?;
            checked_directory(&directory, "claims", true)?;
            checked_directory(&directory, "results", true)?;
            fs::write(directory.join("plan.json"), plan)?;
            let old = Runner::open(root, binary_id, &id)?
                .run_with_snapshot(3, || Ok(snapshot.path.clone()))?;
            assert_eq!((old.complete, old.pending, old.failed), (3, 0, 0));
            plans.push((id, schema));
        }

        // All read back after the input is gone, each under its own schema.
        fs::remove_file(&snapshot.path)?;
        for (sweep_id, schema) in plans {
            let page = read_page(root, binary_id, &sweep_id, 0, 3)?;
            assert_eq!(page.entries.len(), 3);
            for entry in page.entries {
                let result = entry.result.context("a swept method has a result")?;
                let artifact_id = result.artifact_id.context("a complete method is stored")?;
                let doc =
                    cil_pseudocode_store::page(root, binary_id, entry.token, &artifact_id, 0, 8)?;
                assert_eq!(doc.artifact.metadata.schema_version, schema);
                assert_eq!(doc.artifact.metadata.status, "complete");
                let texts: Vec<_> = doc.lines.iter().map(|line| line.text.as_str()).collect();
                // No tokens and no exception regions: these profiles print
                // the same rows.
                assert_eq!(
                    texts,
                    ["IL_0000: s0 = cil.ldc.i4.1(1)", "IL_0001: return s0"],
                    "schema {schema}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn legacy_plan_resumes_with_legacy_artifacts() -> Result<()> {
        let (_test_root, scratch) = test_materialization()?;
        let root = scratch.directory();
        let source = root.join("source");
        fs::write(&source, b"not a PE")?;
        let snapshot = snapshot_input(&source, root, default_max_input_bytes())?;
        let binary_id = &snapshot.binary_id;
        let plan = format!(
            r#"{{"binary_id":"{binary_id}","profile":"cil_pseudocode-v1","method_count":2}}"#
        );
        let sweep_id = format!("{:x}", Sha256::digest(plan.as_bytes()));
        let directory = sweep_directory(root, binary_id, &sweep_id, true)?;
        checked_directory(&directory, "claims", true)?;
        checked_directory(&directory, "results", true)?;
        fs::write(directory.join("plan.json"), plan)?;

        let runner = Runner::open(root, binary_id, &sweep_id)?;
        assert_eq!(
            runner
                .run_with_snapshot(1, || Ok(snapshot.path.clone()))?
                .pending,
            1
        );
        let current = cil_pseudocode_store::build_with_snapshot(
            root,
            binary_id,
            method_token(1),
            &snapshot.path,
        )?;
        assert_eq!(current.metadata.schema_version, 5);
        let runner = Runner::open(root, binary_id, &sweep_id)?;
        let progress = runner.run_with_snapshot(1, || Ok(snapshot.path.clone()))?;
        assert_eq!((progress.unsupported, progress.pending), (2, 0));
        fs::remove_file(&snapshot.path)?;

        let page = read_page(root, binary_id, &sweep_id, 0, 2)?;
        for entry in page.entries {
            let result = entry.result.unwrap();
            assert_eq!(result.status, MethodStatus::Unsupported);
            let artifact_id = result.artifact_id.unwrap();
            assert_ne!(artifact_id, current.artifact_id);
            let artifact =
                cil_pseudocode_store::page(root, binary_id, entry.token, &artifact_id, 0, 1)?;
            assert_eq!(artifact.artifact.metadata.schema_version, 1);
        }
        let artifact = cil_pseudocode_store::page(
            root,
            binary_id,
            method_token(1),
            &current.artifact_id,
            0,
            1,
        )?;
        assert_eq!(artifact.artifact.metadata.schema_version, 5);
        Ok(())
    }

    #[test]
    fn retries_uncommitted_claims_and_checks_paged_token_identity() {
        let (_test_root, scratch) = test_materialization().unwrap();
        let root = scratch.directory();
        let binary_id = "0".repeat(64);
        object_directory(root, &binary_id, true).unwrap();
        let plan = Plan {
            binary_id: binary_id.clone(),
            profile: Profile::V1.name().to_owned(),
            method_count: 2,
        };
        let sweep_id = plan.id().unwrap();
        let directory = sweep_directory(root, &binary_id, &sweep_id, true).unwrap();
        let claims = checked_directory(&directory, "claims", true).unwrap();
        let results = checked_directory(&directory, "results", true).unwrap();
        publish_json(&directory.join("plan.json"), &plan, MAX_PLAN_BYTES).unwrap();
        let runner = Runner::open(root, &binary_id, &sweep_id).unwrap();
        assert!(
            runner
                .run_with_snapshot(2, || bail!("snapshot temporarily unavailable"))
                .is_err()
        );
        let locked = claim_batch(&claims, 0, 2, || runner.statuses(&results)).unwrap();
        assert_eq!(locked.len(), 2);
        let skipped = runner
            .run_with_snapshot(2, || panic!("all pending rows are locked"))
            .unwrap();
        assert_eq!(skipped.processed_this_call, Some(0));
        drop(locked);

        let failed = |token| StoredResult {
            sweep_id: sweep_id.clone(),
            token,
            result: MethodResult {
                status: MethodStatus::Failed,
                artifact_id: None,
                error: Some("fixture diagnostic".to_owned()),
            },
        };
        sweep_results::publish_batch(
            &results,
            &[(0, failed(0x0600_0001)), (1, failed(0x0600_0001))],
        )
        .unwrap();
        let progress = runner
            .run_with_snapshot(2, || panic!("all rows are committed"))
            .unwrap();
        assert_eq!((progress.failed, progress.pending), (2, 0));
        assert_eq!(progress.status, SweepStatus::Failed);
        let page = read_page(root, &binary_id, &sweep_id, 0, 1).unwrap();
        assert_eq!(page.entries[0].token, 0x0600_0001);
        assert_eq!(page.next_offset, Some(1));
        let error = read_page(root, &binary_id, &sweep_id, 1, 1).unwrap_err();
        assert!(error.to_string().contains("MethodDef or plan mismatch"));
    }
}
