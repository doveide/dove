//! The profiler's samples, as the disassembly shows them: how often each
//! instruction was the one running (its self samples), per binary.
//!
//! The profiler (any backend with native addresses, samply today)
//! publishes a [`HotSamples`]; the disassembly maps each module's relative
//! addresses onto its listing.

use std::{
    collections::BTreeMap,
    ops::Range,
    path::{Path, PathBuf},
};

/// One binary's samples.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModuleHits {
    /// The binary on disk.
    pub module: PathBuf,
    /// Address relative to the module's image base (the profile's
    /// lib-relative address) → samples with it as the leaf frame.
    pub rva_samples: BTreeMap<u64, u64>,
    /// Every sample of the profile, for percentages.
    pub total: u64,
}

impl ModuleHits {
    /// Samples at relative address `rva`.
    pub fn at(&self, rva: u64) -> u64 {
        self.rva_samples.get(&rva).copied().unwrap_or(0)
    }

    /// Samples inside the relative range `rvas`.
    pub fn within(&self, rvas: Range<u64>) -> u64 {
        self.rva_samples.range(rvas).map(|(_, samples)| samples).sum()
    }

    /// `samples` as a share of the profile, 0..=1.
    pub fn share(&self, samples: u64) -> f32 {
        if self.total == 0 { 0. } else { samples as f32 / self.total as f32 }
    }
}

/// A profile's samples, per binary.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HotSamples {
    /// Where they came from ("samply · 12.4k samples").
    pub label: String,
    pub modules: Vec<ModuleHits>,
}

impl HotSamples {
    /// The samples of `binary`: by path, else by file name (a profile
    /// recorded from a copy of the binary).
    pub fn module(&self, binary: &Path) -> Option<&ModuleHits> {
        let key = crate::binary::normalize(binary);
        self.modules
            .iter()
            .find(|module| crate::binary::normalize(&module.module) == key)
            .or_else(|| {
                let name = binary.file_name()?.to_string_lossy().to_lowercase();
                self.modules.iter().find(|module| {
                    module
                        .module
                        .file_name()
                        .is_some_and(|other| other.to_string_lossy().to_lowercase() == name)
                })
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_modules_and_sums_ranges() {
        let module = ModuleHits {
            module: PathBuf::from("/build/kestrel"),
            rva_samples: BTreeMap::from([(0x1000, 5), (0x1004, 20), (0x2000, 1)]),
            total: 100,
        };
        let samples = HotSamples {
            label: "samply".into(),
            modules: vec![module],
        };
        let hits = samples.module(Path::new("/build/kestrel")).unwrap();
        assert_eq!(hits.within(0x1000..0x1010), 25);
        assert_eq!(hits.at(0x1004), 20);
        assert!((hits.share(25) - 0.25).abs() < 1e-6);
        // A copy elsewhere still matches by name.
        assert!(samples.module(Path::new("/tmp/copy/kestrel")).is_some());
        assert!(samples.module(Path::new("/build/other")).is_none());
    }
}
