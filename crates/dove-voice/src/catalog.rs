//! Curated GGUF speech and VAD models published under `handy-computer` on
//! Hugging Face, pinned by commit revision, byte size, and SHA-256.
//!
//! Nothing in this catalog is bundled in the Dove binary or repository: each
//! model is downloaded on demand into the local models directory on first use.

use crate::model::ModelSpec;

/// A speech recognition model available for on-demand download.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CatalogModel {
    /// Stable identifier (used for configuration and lookup).
    pub id: &'static str,
    /// Human-readable display name.
    pub name: &'static str,
    /// Short description of the trade-off (speed, accuracy, languages).
    pub description: &'static str,
    /// Architecture family reported by `transcribe.cpp`.
    pub family: &'static str,
    /// Whether the model supports incremental native streaming decode.
    pub streaming: bool,
    /// ISO 639-1 language codes supported by the model.
    pub languages: &'static [&'static str],
    /// Download metadata (file name, pinned Hugging Face URL, size, SHA-256).
    pub(crate) spec: ModelSpec<'static>,
}

impl CatalogModel {
    /// File name stored inside the voice models directory.
    pub const fn file_name(&self) -> &'static str {
        self.spec.file_name
    }

    /// Download size in bytes.
    pub const fn size_bytes(&self) -> u64 {
        self.spec.size
    }
}

/// Silero VAD v6.2 (GGUF, F32, ~1.2 MB), run through `transcribe_cpp::VadSession`.
pub(crate) const SILERO_VAD: ModelSpec<'static> = ModelSpec {
    file_name: "silero-vad-v6.2-F32.gguf",
    url: "https://huggingface.co/handy-computer/silero-vad-v6.2-gguf/resolve/97bbd75179f535e4708bccdf61e9278b8b60dfc7/silero-vad-v6.2-F32.gguf",
    size: 1_241_056,
    sha256: "0d871a800c420fdd5d1b17a3aea4296d1c39608f0ff4a9295eb76457eb1c88e6",
};

const EN_ONLY: &[&str] = &["en"];
const COHERE_14: &[&str] = &["en", "fr", "de", "it", "es", "pt", "el", "nl", "pl", "zh", "ja", "ko", "vi", "ar"];
const PARAKEET_V3_25: &[&str] = &[
    "bg", "hr", "cs", "da", "nl", "en", "et", "fi", "fr", "de", "el", "hu", "it", "lv", "lt", "mt", "pl", "pt", "ro", "sk", "sl", "es",
    "sv", "ru", "uk",
];
const NEMOTRON_32: &[&str] = &[
    "en", "fr", "de", "es", "it", "pt", "nl", "pl", "ru", "uk", "cs", "sk", "bg", "hr", "da", "et", "fi", "el", "hu", "lv", "lt", "mt",
    "ro", "sl", "sv", "zh", "ja", "ko", "vi", "ar", "hi", "tr",
];

/// Whisper Base English (Q8_0, ~81 MB). Kept as the non-streaming default until
/// native streaming decode lands in #599 and switches the default to Parakeet.
pub const WHISPER_BASE_EN: CatalogModel = CatalogModel {
    id: "whisper-base.en",
    name: "Whisper Base English",
    description: "Compact English dictation model (batch/chunked)",
    family: "whisper",
    streaming: false,
    languages: EN_ONLY,
    spec: ModelSpec {
        file_name: "whisper-base.en-Q8_0.gguf",
        url: "https://huggingface.co/handy-computer/whisper-base.en-gguf/resolve/cf0804db15fb341d00c9274b90da9cbb4fe2e5c6/whisper-base.en-Q8_0.gguf",
        size: 84_886_208,
        sha256: "3b46ca40bccbf7609c68d88a36d96077a04ca7c87f2060ede06f129fac3e7652",
    },
};

/// NVIDIA Parakeet Unified English 0.6B (Q8_0, ~698 MB). Handy's recommended
/// English default with native streaming support.
pub const PARAKEET_UNIFIED_EN: CatalogModel = CatalogModel {
    id: "parakeet-unified-en-0.6b",
    name: "Parakeet Unified English 0.6B",
    description: "Best all-around choice for English dictation with native streaming",
    family: "parakeet",
    streaming: true,
    languages: EN_ONLY,
    spec: ModelSpec {
        file_name: "parakeet-unified-en-0.6b-Q8_0.gguf",
        url: "https://huggingface.co/handy-computer/parakeet-unified-en-0.6b-gguf/resolve/7e948f21b7bdbac698d3318db9d350f1096f3b6c/parakeet-unified-en-0.6b-Q8_0.gguf",
        size: 731_357_568,
        sha256: "4b50b6dd862bf6e346929aaf4f5eaacec003bfa3f56462d6c874b41ef2f38795",
    },
};

/// Moonshine Streaming Small (Q8_0, ~189 MB). Lightweight native streaming
/// English model suited for CPU-only machines and fast downloads.
pub const MOONSHINE_STREAMING_SMALL: CatalogModel = CatalogModel {
    id: "moonshine-streaming-small",
    name: "Moonshine Streaming Small",
    description: "Lightweight English streaming model for fast CPU dictation",
    family: "moonshine_streaming",
    streaming: true,
    languages: EN_ONLY,
    spec: ModelSpec {
        file_name: "moonshine-streaming-small-Q8_0.gguf",
        url: "https://huggingface.co/handy-computer/moonshine-streaming-small-gguf/resolve/41444173ed8210852a883e046fadcfba3e7bfbae/moonshine-streaming-small-Q8_0.gguf",
        size: 198_506_848,
        sha256: "d03670f69629b649085d0f44a63d97668b4119117cc9611a4e4ad94341713dfc",
    },
};

/// NVIDIA Nemotron 3.5 ASR Streaming 0.6B (Q8_0, ~716 MB). Multilingual native
/// streaming model covering 32 languages.
pub const NEMOTRON_STREAMING_0_6B: CatalogModel = CatalogModel {
    id: "nemotron-3.5-asr-streaming-0.6b",
    name: "Nemotron Streaming 3.5",
    description: "Multilingual streaming dictation across 32 languages",
    family: "parakeet",
    streaming: true,
    languages: NEMOTRON_32,
    spec: ModelSpec {
        file_name: "nemotron-3.5-asr-streaming-0.6b-Q8_0.gguf",
        url: "https://huggingface.co/handy-computer/nemotron-3.5-asr-streaming-0.6b-gguf/resolve/6d44e540bc31b0de1dbe174a3cea87f53a7f22fb/nemotron-3.5-asr-streaming-0.6b-Q8_0.gguf",
        size: 751_094_240,
        sha256: "b94545b313b3223fda7b2857a52681da813935c2127643d1e9ff0c23d988089c",
    },
};

/// NVIDIA Parakeet TDT 0.6B v3 (Q8_0, ~705 MB). High-accuracy European
/// multilingual dictation (chunked).
pub const PARAKEET_TDT_V3: CatalogModel = CatalogModel {
    id: "parakeet-tdt-0.6b-v3",
    name: "Parakeet TDT 0.6B v3",
    description: "Fast, accurate dictation across 25 European languages",
    family: "parakeet",
    streaming: false,
    languages: PARAKEET_V3_25,
    spec: ModelSpec {
        file_name: "parakeet-tdt-0.6b-v3-Q8_0.gguf",
        url: "https://huggingface.co/handy-computer/parakeet-tdt-0.6b-v3-gguf/resolve/85ac09ea12fc4b1112fa76810059364bc6adc9de/parakeet-tdt-0.6b-v3-Q8_0.gguf",
        size: 739_508_576,
        sha256: "5859f77944efcd8eafa23a6350731960b2b55b2203df51f319665c807d802cc7",
    },
};

/// Cohere Transcribe 2 Nano (Q8_0, ~503 MB). High-accuracy multilingual model
/// across 14 languages (chunked).
pub const COHERE_TRANSCRIBE_2_NANO: CatalogModel = CatalogModel {
    id: "cohere-transcribe-2.0-nano",
    name: "Cohere Transcribe 2 Nano",
    description: "Fast, accurate dictation in 14 languages on any hardware",
    family: "cohere_v2",
    streaming: false,
    languages: COHERE_14,
    spec: ModelSpec {
        file_name: "cohere-transcribe-2.0-nano-Q8_0.gguf",
        url: "https://huggingface.co/handy-computer/cohere-transcribe-2.0-nano-gguf/resolve/e964315c3683c5c767418452ccce0819f455ac11/cohere-transcribe-2.0-nano-Q8_0.gguf",
        size: 527_797_280,
        sha256: "2afb16bce03e75f2c25aefc3dbc0eaba8734a98a6ddb3bba50147d6b6fcbcd89",
    },
};

/// All curated speech recognition models in recommended presentation order.
pub const MODELS: &[CatalogModel] =
    &[PARAKEET_UNIFIED_EN, MOONSHINE_STREAMING_SMALL, NEMOTRON_STREAMING_0_6B, PARAKEET_TDT_V3, COHERE_TRANSCRIBE_2_NANO, WHISPER_BASE_EN];

/// Return the curated speech recognition model catalog.
pub fn catalog() -> &'static [CatalogModel] {
    MODELS
}

/// Look up a speech recognition model by its stable ID.
pub fn by_id(id: &str) -> Option<&'static CatalogModel> {
    MODELS.iter().find(|model| model.id == id)
}

/// The default speech recognition model used by [`crate::Voice::new`].
pub const fn default_model() -> &'static CatalogModel {
    &WHISPER_BASE_EN
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn assert_valid_spec(spec: &ModelSpec<'_>) {
        assert!(spec.file_name.ends_with(".gguf"), "expected GGUF file: {}", spec.file_name);
        assert!(spec.url.starts_with("https://huggingface.co/handy-computer/"), "unexpected host: {}", spec.url);
        assert!(spec.url.ends_with(spec.file_name), "URL does not match file name: {}", spec.url);
        let rev = spec.url.split("/resolve/").nth(1).and_then(|rest| rest.split('/').next()).expect("pinned revision in URL");
        assert_eq!(rev.len(), 40, "revision must be a full 40-char git SHA: {rev}");
        assert!(rev.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()), "revision must be lowercase hex: {rev}");
        assert!(spec.size > 0);
        assert_eq!(spec.sha256.len(), 64, "SHA-256 must be 64 hex chars: {}", spec.sha256);
        assert!(spec.sha256.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
    }

    #[test]
    fn catalog_entries_are_well_formed_and_unique() {
        let mut ids = HashSet::new();
        let mut files = HashSet::new();
        for model in catalog() {
            assert!(ids.insert(model.id), "duplicate model id {}", model.id);
            assert!(files.insert(model.file_name()), "duplicate file name {}", model.file_name());
            assert!(!model.name.is_empty());
            assert!(!model.description.is_empty());
            assert!(!model.family.is_empty());
            assert!(!model.languages.is_empty());
            assert_valid_spec(&model.spec);
            assert_eq!(by_id(model.id), Some(model));
        }
        assert_valid_spec(&SILERO_VAD);
        assert!(by_id("nonexistent-model").is_none());
        assert_eq!(by_id(default_model().id), Some(default_model()));
    }
}
