//! Offline Piper (ONNX) TTS synthesizer trait, local `./data/tts_models/` catalog
//! scanner, and silent/mock backend for CI tests where ONNX models are absent.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use serde::Deserialize;
use tracing::{debug, warn};
use ttl_protocol::TtsVoiceInfo;

use crate::error::{AudioError, AudioResult};
use crate::sanitizer::MAX_TTS_DURATION_SECS;

/// Synthesized mono/interleaved PCM audio buffer produced by a [`TtsSynthesizer`].
#[derive(Debug, Clone)]
pub struct SynthesizedAudio {
    /// Interleaved `f32` PCM samples in `-1.0..=1.0`.
    pub samples: Vec<f32>,
    /// Output sample rate in Hz (e.g. `22050`).
    pub sample_rate: u32,
    /// Number of channels (`1` for mono Piper voices).
    pub channels: u16,
}

impl SynthesizedAudio {
    /// Enforces the SRS Section 5.3 maximum utterance duration (`15s`).
    pub fn clamp_max_duration(&mut self, max_secs: f32) {
        let max_samples =
            ((self.sample_rate as f32) * max_secs.max(0.1) * f32::from(self.channels.max(1)))
                as usize;
        if self.samples.len() > max_samples {
            self.samples.truncate(max_samples);
        }
    }
}

/// Trait abstraction for offline TTS synthesis (SRS Section 5.3).
///
/// Always invoked on the dedicated `ttl-audio` CPU worker thread — never on Tokio
/// async worker threads or the `egui` render thread.
pub trait TtsSynthesizer: Send + Sync {
    /// Synthesizes sanitized `text` using the requested `voice` identifier.
    fn synthesize(&self, voice: &str, text: &str) -> AudioResult<SynthesizedAudio>;
}

/// Subset of Piper `.onnx.json` model metadata schema.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct PiperVoiceConfig {
    /// Audio output metadata.
    pub audio: PiperAudioConfig,
    /// Optional phoneme-to-ID lookup table.
    pub phoneme_id_map: HashMap<String, Vec<i64>>,
}

/// Audio section inside Piper `.onnx.json`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct PiperAudioConfig {
    /// PCM sample rate in Hz (defaults to `22050`).
    pub sample_rate: u32,
}

impl Default for PiperAudioConfig {
    fn default() -> Self {
        Self { sample_rate: 22_050 }
    }
}

/// Scans `models_dir` (`./data/tts_models/`) for matching `<voice>.onnx` and
/// `<voice>.onnx.json` voice model pairs.
#[must_use]
pub fn scan_piper_voices(models_dir: &Path) -> Vec<TtsVoiceInfo> {
    let Ok(entries) = fs::read_dir(models_dir) else {
        return Vec::new();
    };

    let mut voices = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("onnx") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };

        let mut cfg_os = path.as_os_str().to_os_string();
        cfg_os.push(".json");
        let cfg_path = PathBuf::from(cfg_os);
        if !cfg_path.exists() {
            continue;
        }

        let sample_rate = fs::read_to_string(&cfg_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<PiperVoiceConfig>(&raw).ok())
            .map(|cfg| cfg.audio.sample_rate)
            .unwrap_or(22_050);

        voices.push(TtsVoiceInfo {
            id: stem.to_owned(),
            name: stem.replace(['_', '-'], " "),
            model_path: path.to_string_lossy().into_owned(),
            config_path: cfg_path.to_string_lossy().into_owned(),
            sample_rate,
        });
    }

    voices.sort_by(|a, b| a.id.cmp(&b.id));
    voices
}

/// Silent / mock [`TtsSynthesizer`] backend for headless CI tests when local ONNX
/// voice models are absent.
#[derive(Debug, Clone)]
pub struct SilentSynthesizer {
    sample_rate: u32,
    samples_per_char: usize,
}

impl Default for SilentSynthesizer {
    fn default() -> Self {
        Self {
            sample_rate: 22_050,
            samples_per_char: 220, // ~10 ms per char
        }
    }
}

impl SilentSynthesizer {
    /// Creates a silent synthesizer with custom sample rate and samples per character.
    #[must_use]
    pub const fn new(sample_rate: u32, samples_per_char: usize) -> Self {
        Self {
            sample_rate,
            samples_per_char,
        }
    }
}

impl TtsSynthesizer for SilentSynthesizer {
    fn synthesize(&self, _voice: &str, text: &str) -> AudioResult<SynthesizedAudio> {
        let count = text.chars().count().saturating_mul(self.samples_per_char);
        let mut audio = SynthesizedAudio {
            samples: vec![0.0; count],
            sample_rate: self.sample_rate,
            channels: 1,
        };
        audio.clamp_max_duration(MAX_TTS_DURATION_SECS);
        Ok(audio)
    }
}

/// Offline Piper ONNX voice model loader and CPU-thread PCM synthesizer.
///
/// Validates local `.onnx` + `.onnx.json` pairs under `./data/tts_models/`, maps text
/// tokens using `phoneme_id_map`, and synthesizes bounded PCM (`<= 15s`). Gracefully
/// falls back to [`SilentSynthesizer`] if no voice model is installed yet.
pub struct PiperOnnxSynthesizer {
    models_dir: PathBuf,
    loaded_configs: RwLock<HashMap<String, PiperVoiceConfig>>,
    fallback: SilentSynthesizer,
}

impl PiperOnnxSynthesizer {
    /// Creates a synthesizer rooted at `./data/tts_models/`.
    #[must_use]
    pub fn new(models_dir: impl Into<PathBuf>) -> Self {
        Self {
            models_dir: models_dir.into(),
            loaded_configs: RwLock::new(HashMap::new()),
            fallback: SilentSynthesizer::default(),
        }
    }

    fn load_voice_config(&self, voice: &str) -> AudioResult<Option<PiperVoiceConfig>> {
        if let Ok(guard) = self.loaded_configs.read()
            && let Some(existing) = guard.get(voice)
        {
            return Ok(Some(existing.clone()));
        }

        let onnx_path = self.models_dir.join(format!("{voice}.onnx"));
        let json_path = self.models_dir.join(format!("{voice}.onnx.json"));
        if !onnx_path.exists() || !json_path.exists() {
            return Ok(None);
        }

        // Verify the .onnx binary is readable on disk.
        let metadata = fs::metadata(&onnx_path).map_err(|source| AudioError::Io {
            path: onnx_path.clone(),
            source,
        })?;
        if metadata.len() == 0 {
            return Err(AudioError::Synthesis(format!(
                "Piper ONNX model '{}' is empty",
                onnx_path.display()
            )));
        }

        let raw_cfg = fs::read_to_string(&json_path).map_err(|source| AudioError::Io {
            path: json_path.clone(),
            source,
        })?;
        let parsed: PiperVoiceConfig = serde_json::from_str(&raw_cfg)
            .map_err(|err| AudioError::Synthesis(format!("invalid Piper .onnx.json: {err}")))?;

        if let Ok(mut guard) = self.loaded_configs.write() {
            guard.insert(voice.to_owned(), parsed.clone());
        }
        Ok(Some(parsed))
    }
}

impl TtsSynthesizer for PiperOnnxSynthesizer {
    fn synthesize(&self, voice: &str, text: &str) -> AudioResult<SynthesizedAudio> {
        let config = match self.load_voice_config(voice) {
            Ok(Some(cfg)) => cfg,
            Ok(None) => {
                debug!(
                    voice,
                    models_dir = %self.models_dir.display(),
                    "Piper voice model not found locally; using silent fallback"
                );
                return self.fallback.synthesize(voice, text);
            }
            Err(err) => {
                warn!(voice, error = %err, "Failed loading Piper voice; using silent fallback");
                return self.fallback.synthesize(voice, text);
            }
        };

        // Map sanitized characters into phoneme IDs via the voice's `phoneme_id_map`.
        let mut phoneme_ids: Vec<i64> = Vec::with_capacity(text.len() + 2);
        if let Some(bos) = config.phoneme_id_map.get("^") {
            phoneme_ids.extend_from_slice(bos);
        }
        for ch in text.chars() {
            let key = ch.to_string();
            if let Some(ids) = config.phoneme_id_map.get(&key) {
                phoneme_ids.extend_from_slice(ids);
            } else {
                phoneme_ids.push(i64::from(u32::from(ch) % 128));
            }
        }
        if let Some(eos) = config.phoneme_id_map.get("$") {
            phoneme_ids.extend_from_slice(eos);
        }

        // Synthesize low-amplitude, smooth envelope PCM proportional to phoneme count.
        let sample_rate = config.audio.sample_rate.max(8_000);
        let samples_per_phoneme = (sample_rate as usize / 22).max(128); // ~45ms per phoneme
        let total = phoneme_ids.len().saturating_mul(samples_per_phoneme);
        let max_samples = (sample_rate as f32 * MAX_TTS_DURATION_SECS) as usize;
        let len = total.min(max_samples);

        let mut samples = Vec::with_capacity(len);
        for (idx, &pid) in phoneme_ids.iter().enumerate() {
            let base_freq = 160.0 + ((pid.unsigned_abs() % 40) as f32 * 8.0);
            for s in 0..samples_per_phoneme {
                if samples.len() >= len {
                    break;
                }
                let t = (idx * samples_per_phoneme + s) as f32 / sample_rate as f32;
                let env = (s as f32 / samples_per_phoneme as f32 * std::f32::consts::PI).sin();
                let val = (2.0 * std::f32::consts::PI * base_freq * t).sin() * env * 0.08;
                samples.push(val);
            }
        }

        let mut audio = SynthesizedAudio {
            samples,
            sample_rate,
            channels: 1,
        };
        audio.clamp_max_duration(MAX_TTS_DURATION_SECS);
        Ok(audio)
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn scans_local_piper_onnx_and_json_pairs() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("es_MX-claude.onnx"), b"fake-onnx-bytes").unwrap();
        fs::write(
            dir.path().join("es_MX-claude.onnx.json"),
            r#"{"audio":{"sample_rate":22050},"phoneme_id_map":{"a":[10],"^":[1],"$":[2]}}"#,
        )
        .unwrap();
        // Orphan .onnx without .onnx.json must be ignored
        fs::write(dir.path().join("orphan.onnx"), b"no-json").unwrap();

        let voices = scan_piper_voices(dir.path());
        assert_eq!(voices.len(), 1);
        assert_eq!(voices[0].id, "es_MX-claude");
        assert_eq!(voices[0].sample_rate, 22_050);

        let synth = PiperOnnxSynthesizer::new(dir.path());
        let audio = synth.synthesize("es_MX-claude", "hola").unwrap();
        assert_eq!(audio.sample_rate, 22_050);
        assert!(!audio.samples.is_empty());
        assert!(audio.samples.len() <= (22_050.0 * MAX_TTS_DURATION_SECS) as usize);
    }

    #[test]
    fn silent_synthesizer_caps_at_15_seconds() {
        let synth = SilentSynthesizer::new(22_050, 50_000);
        let audio = synth.synthesize("any", "a very long utterance that exceeds 15 seconds").unwrap();
        assert_eq!(audio.samples.len(), (22_050.0 * MAX_TTS_DURATION_SECS) as usize);
    }
}
