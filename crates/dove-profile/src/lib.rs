//! Profiles for dove, from any language: recording them ([`record`], with
//! the recorders found or installed by [`tools`]), reading what the
//! recorders write into one [`Profile`] model (Firefox processed profiles
//! from samply, pprof, speedscope from py-spy and dotnet-trace), source
//! lines from debug info ([`symbolize`]) and the math the profiler draws
//! ([`analysis`]). No UI here.

pub mod analysis;
pub mod etw;
pub mod firefox;
mod model;
pub mod pprof;
pub mod record;
pub mod speedscope;
pub mod symbolize;
pub mod sys;
pub mod tools;

use std::{io::Read as _, path::Path};

pub use model::{Builder, Frame, Func, Module, Profile, Sample, Source, Stack, Thread};

/// Child processes start without a console window.
#[cfg(windows)]
pub(crate) const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Profiles bigger than this (decompressed) are refused.
const MAX_PROFILE: u64 = 2 << 30;

/// `bytes`, gunzipped when they are gzip.
fn decompress(bytes: Vec<u8>) -> Result<Vec<u8>, String> {
    if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut out = Vec::new();
        flate2::read::MultiGzDecoder::new(&bytes[..])
            .take(MAX_PROFILE)
            .read_to_end(&mut out)
            .map_err(|err| format!("Not a gzip file: {err}"))?;
        Ok(out)
    } else {
        Ok(bytes)
    }
}

/// Read the profile at `path`, whatever wrote it: samply's `.json.gz`
/// (with its `.syms.json` beside it), pprof (`.pb.gz`, `.pprof`, `.prof`)
/// or speedscope (`.json`). Native frames get source lines through
/// `llvm-symbolizer` when it is installed. Blocking: run off the main
/// thread.
pub fn load(path: &Path) -> Result<Profile, String> {
    let bytes = std::fs::read(path).map_err(|err| format!("{}: {err}", path.display()))?;
    let bytes = decompress(bytes)?;
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    if speedscope::sniff(&bytes) {
        return speedscope::parse(&bytes, &name);
    }
    if firefox::sniff(&bytes) {
        let sidecar = std::fs::read(firefox::sidecar_path(path)).ok();
        let profile = firefox::parse(&bytes, sidecar.as_deref(), &name)?;
        return Ok(with_lines(profile));
    }
    if pprof::sniff(&bytes) {
        return pprof::parse(&bytes, &name);
    }
    Err(format!("{name} is not a profile dove reads (samply, pprof or speedscope)"))
}

/// `profile` with native frames' source lines, when `llvm-symbolizer` is
/// installed and the binaries are on disk.
fn with_lines(profile: Profile) -> Profile {
    match symbolize::find_symbolizer() {
        Some(symbolizer) => symbolize::resolve(profile, &symbolizer).0,
        None => profile,
    }
}

/// Whether frames carry source lines (hot lines can be shown).
pub fn has_lines(profile: &Profile) -> bool {
    profile.frames.iter().any(|frame| frame.line > 0)
}
