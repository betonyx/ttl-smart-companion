//! Cross-platform `cpal` / `rodio` audio device enumeration, playback backend,
//! and logical-to-physical alias resolution (`R.03`).

use std::collections::BTreeMap;
use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait};
use rodio::buffer::SamplesBuffer;
use rodio::{Decoder, OutputStream, Sink};
use ttl_protocol::{
    AUDIO_ALIAS_VR_HEADSET, AudioAliasBinding, AudioDeviceInfo, HealthSeverity, HealthSubsystem,
    MissingDevicePolicy, SystemHealthEvent,
};

use crate::error::{AudioError, AudioResult};

/// Outcome of resolving a logical audio alias against available OS output devices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AliasResolution {
    /// Bound OS hardware device is present and ready.
    Resolved {
        /// Matched OS device identifier.
        device_id: String,
    },
    /// Bound device was missing, so `FallbackDefault` routed to the OS default output.
    FallbackDefault {
        /// Default OS device identifier.
        device_id: String,
    },
    /// Bound device was missing and `MissingDevicePolicy::Mute` (or zero OS devices)
    /// silenced playback, emitting `SystemHealth(Audio, Warn, "ALIAS_UNBOUND")`.
    MutedUnbound {
        /// Health warning to emit onto the Core Event Bus.
        health: SystemHealthEvent,
    },
}

/// Resolves a logical audio alias (e.g. `vr_headset`, `obs_alerts`, `desktop_monitor`)
/// against OS bindings and currently available hardware devices (`R.03`).
///
/// Privacy-safe default: `vr_headset` always defaults to [`MissingDevicePolicy::Mute`]
/// if no explicit binding is present so private headset TTS never leaks to speakers/OBS.
#[must_use]
pub fn resolve_audio_alias(
    alias: &str,
    bindings: &BTreeMap<String, AudioAliasBinding>,
    available_devices: &[AudioDeviceInfo],
) -> AliasResolution {
    let default_policy = if alias == AUDIO_ALIAS_VR_HEADSET {
        MissingDevicePolicy::Mute
    } else {
        MissingDevicePolicy::FallbackDefault
    };

    let (bound_id, policy) = match bindings.get(alias) {
        Some(binding) => (binding.device_id.as_str(), binding.missing_device_policy),
        None => ("", default_policy),
    };

    // 1. Exact or case-insensitive match against available devices when bound_id is non-empty.
    if !bound_id.is_empty()
        && let Some(dev) = available_devices
            .iter()
            .find(|d| d.id == bound_id || d.name.eq_ignore_ascii_case(bound_id))
    {
        return AliasResolution::Resolved {
            device_id: dev.id.clone(),
        };
    }

    // 2. Device is missing or unbound; enforce missing_device_policy.
    match policy {
        MissingDevicePolicy::Mute => AliasResolution::MutedUnbound {
            health: SystemHealthEvent {
                subsystem: HealthSubsystem::Audio,
                severity: HealthSeverity::Warn,
                code: "ALIAS_UNBOUND".to_owned(),
                message: format!(
                    "Audio alias '{alias}' is unbound or its hardware device is unplugged; playback muted."
                ),
            },
        },
        MissingDevicePolicy::FallbackDefault => {
            if let Some(default_dev) = available_devices
                .iter()
                .find(|d| d.is_default)
                .or_else(|| available_devices.first())
            {
                AliasResolution::FallbackDefault {
                    device_id: default_dev.id.clone(),
                }
            } else {
                AliasResolution::MutedUnbound {
                    health: SystemHealthEvent {
                        subsystem: HealthSubsystem::Audio,
                        severity: HealthSeverity::Warn,
                        code: "ALIAS_UNBOUND".to_owned(),
                        message: format!(
                            "Audio alias '{alias}' has no available OS audio output devices; playback muted."
                        ),
                    },
                }
            }
        }
    }
}

/// Abstract audio output backend (implemented by [`CpalRodioBackend`] and [`MockAudioBackend`]).
pub trait AudioBackend: Send + Sync {
    /// Enumerates currently available OS audio output devices.
    fn enumerate_output_devices(&self) -> Vec<AudioDeviceInfo>;

    /// Plays interleaved `f32` PCM samples to `device_id`, aborting promptly if `cancel_flag`
    /// is set to `true` (used by `SkipCurrent` and `FlushQueue`).
    fn play_pcm(
        &self,
        device_id: &str,
        samples: &[f32],
        sample_rate: u32,
        channels: u16,
        volume: f32,
        cancel_flag: &AtomicBool,
    ) -> AudioResult<()>;

    /// Plays an audio file (OGG/WAV/MP3/FLAC) to `device_id`.
    fn play_file(
        &self,
        device_id: &str,
        file_path: &Path,
        volume: f32,
        cancel_flag: &AtomicBool,
    ) -> AudioResult<()>;
}

/// Production cross-platform audio backend using `cpal` + `rodio`
/// (WASAPI on Windows; PipeWire/PulseAudio/ALSA on Linux).
#[derive(Debug, Default)]
pub struct CpalRodioBackend;

impl CpalRodioBackend {
    fn find_cpal_device(device_id: &str) -> Option<cpal::Device> {
        let host = cpal::default_host();
        if let Ok(devices) = host.output_devices() {
            for dev in devices {
                if let Ok(name) = dev.name()
                    && (name == device_id || name.eq_ignore_ascii_case(device_id))
                {
                    return Some(dev);
                }
            }
        }
        host.default_output_device()
    }
}

impl AudioBackend for CpalRodioBackend {
    fn enumerate_output_devices(&self) -> Vec<AudioDeviceInfo> {
        let host = cpal::default_host();
        let default_name = host
            .default_output_device()
            .and_then(|d| d.name().ok());

        let mut list = Vec::new();
        if let Ok(devices) = host.output_devices() {
            for dev in devices {
                if let Ok(name) = dev.name() {
                    let is_default = default_name.as_deref() == Some(name.as_str());
                    list.push(AudioDeviceInfo {
                        id: name.clone(),
                        name,
                        is_default,
                    });
                }
            }
        }
        list
    }

    fn play_pcm(
        &self,
        device_id: &str,
        samples: &[f32],
        sample_rate: u32,
        channels: u16,
        volume: f32,
        cancel_flag: &AtomicBool,
    ) -> AudioResult<()> {
        if samples.is_empty() || cancel_flag.load(Ordering::Acquire) {
            return Ok(());
        }

        let device = Self::find_cpal_device(device_id)
            .ok_or_else(|| AudioError::Device(format!("output device '{device_id}' unavailable")))?;
        let (_stream, handle) = OutputStream::try_from_device(&device)
            .map_err(|err| AudioError::Device(err.to_string()))?;
        let sink = Sink::try_new(&handle).map_err(|err| AudioError::Device(err.to_string()))?;
        sink.set_volume(volume.clamp(0.0, 2.0));

        let buffer = SamplesBuffer::new(channels.max(1), sample_rate.max(8000), samples.to_vec());
        sink.append(buffer);

        while !sink.empty() {
            if cancel_flag.load(Ordering::Acquire) {
                sink.stop();
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }

        Ok(())
    }

    fn play_file(
        &self,
        device_id: &str,
        file_path: &Path,
        volume: f32,
        cancel_flag: &AtomicBool,
    ) -> AudioResult<()> {
        if cancel_flag.load(Ordering::Acquire) {
            return Ok(());
        }
        let file = File::open(file_path).map_err(|source| AudioError::Io {
            path: file_path.to_path_buf(),
            source,
        })?;
        let decoder = Decoder::new(BufReader::new(file))
            .map_err(|err| AudioError::Decode(err.to_string()))?;

        let device = Self::find_cpal_device(device_id)
            .ok_or_else(|| AudioError::Device(format!("output device '{device_id}' unavailable")))?;
        let (_stream, handle) = OutputStream::try_from_device(&device)
            .map_err(|err| AudioError::Device(err.to_string()))?;
        let sink = Sink::try_new(&handle).map_err(|err| AudioError::Device(err.to_string()))?;
        sink.set_volume(volume.clamp(0.0, 2.0));
        sink.append(decoder);

        while !sink.empty() {
            if cancel_flag.load(Ordering::Acquire) {
                sink.stop();
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }

        Ok(())
    }
}

/// Recorded playback event captured by [`MockAudioBackend`] for headless tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockPlaybackRecord {
    /// Resolved target OS device ID.
    pub device_id: String,
    /// Number of PCM samples played (or 0 for file playback).
    pub sample_count: usize,
    /// Whether playback was interrupted via `cancel_flag`.
    pub cancelled: bool,
}

/// Deterministic in-memory audio backend for headless CI tests.
#[derive(Debug, Default)]
pub struct MockAudioBackend {
    devices: Mutex<Vec<AudioDeviceInfo>>,
    records: Mutex<Vec<MockPlaybackRecord>>,
    simulated_step_delay: Duration,
}

impl MockAudioBackend {
    /// Creates a mock backend exposing `devices` with optional per-call delay.
    #[must_use]
    pub fn new(devices: Vec<AudioDeviceInfo>, simulated_step_delay: Duration) -> Arc<Self> {
        Arc::new(Self {
            devices: Mutex::new(devices),
            records: Mutex::new(Vec::new()),
            simulated_step_delay,
        })
    }

    /// Replaces the simulated OS device list (e.g. to simulate unplugging a VR headset).
    pub fn set_devices(&self, devices: Vec<AudioDeviceInfo>) {
        if let Ok(mut guard) = self.devices.lock() {
            *guard = devices;
        }
    }

    /// Returns a snapshot of all recorded playbacks.
    #[must_use]
    pub fn records(&self) -> Vec<MockPlaybackRecord> {
        self.records
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }
}

impl AudioBackend for MockAudioBackend {
    fn enumerate_output_devices(&self) -> Vec<AudioDeviceInfo> {
        self.devices
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    fn play_pcm(
        &self,
        device_id: &str,
        samples: &[f32],
        _sample_rate: u32,
        _channels: u16,
        _volume: f32,
        cancel_flag: &AtomicBool,
    ) -> AudioResult<()> {
        let mut cancelled = false;
        if !self.simulated_step_delay.is_zero() {
            let steps = 10u32;
            let slice = self.simulated_step_delay / steps;
            for _ in 0..steps {
                if cancel_flag.load(Ordering::Acquire) {
                    cancelled = true;
                    break;
                }
                std::thread::sleep(slice);
            }
        } else if cancel_flag.load(Ordering::Acquire) {
            cancelled = true;
        }

        if let Ok(mut guard) = self.records.lock() {
            guard.push(MockPlaybackRecord {
                device_id: device_id.to_owned(),
                sample_count: samples.len(),
                cancelled,
            });
        }
        Ok(())
    }

    fn play_file(
        &self,
        device_id: &str,
        _file_path: &Path,
        _volume: f32,
        cancel_flag: &AtomicBool,
    ) -> AudioResult<()> {
        let cancelled = cancel_flag.load(Ordering::Acquire);
        if let Ok(mut guard) = self.records.lock() {
            guard.push(MockPlaybackRecord {
                device_id: device_id.to_owned(),
                sample_count: 0,
                cancelled,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_devices() -> Vec<AudioDeviceInfo> {
        vec![
            AudioDeviceInfo {
                id: "Speakers (Realtek)".to_owned(),
                name: "Speakers (Realtek)".to_owned(),
                is_default: true,
            },
            AudioDeviceInfo {
                id: "Valve Index HMD".to_owned(),
                name: "Valve Index HMD".to_owned(),
                is_default: false,
            },
        ]
    }

    #[test]
    fn resolves_bound_device_when_present() {
        let mut bindings = BTreeMap::new();
        bindings.insert(
            AUDIO_ALIAS_VR_HEADSET.to_owned(),
            AudioAliasBinding {
                device_id: "Valve Index HMD".to_owned(),
                missing_device_policy: MissingDevicePolicy::Mute,
            },
        );

        let res = resolve_audio_alias(AUDIO_ALIAS_VR_HEADSET, &bindings, &sample_devices());
        assert_eq!(
            res,
            AliasResolution::Resolved {
                device_id: "Valve Index HMD".to_owned()
            }
        );
    }

    #[test]
    fn vr_headset_defaults_to_privacy_safe_mute_when_unplugged_or_unbound() {
        let bindings = BTreeMap::new();
        let devices = vec![AudioDeviceInfo {
            id: "Speakers (Realtek)".to_owned(),
            name: "Speakers (Realtek)".to_owned(),
            is_default: true,
        }];

        let res = resolve_audio_alias(AUDIO_ALIAS_VR_HEADSET, &bindings, &devices);
        match res {
            AliasResolution::MutedUnbound { health } => {
                assert_eq!(health.subsystem, HealthSubsystem::Audio);
                assert_eq!(health.severity, HealthSeverity::Warn);
                assert_eq!(health.code, "ALIAS_UNBOUND");
            }
            other => panic!("expected MutedUnbound for vr_headset, got {other:?}"),
        }
    }

    #[test]
    fn obs_alerts_falls_back_to_default_device_when_policy_is_fallback() {
        let mut bindings = BTreeMap::new();
        bindings.insert(
            "obs_alerts".to_owned(),
            AudioAliasBinding {
                device_id: "Virtual Cable (Missing)".to_owned(),
                missing_device_policy: MissingDevicePolicy::FallbackDefault,
            },
        );

        let res = resolve_audio_alias("obs_alerts", &bindings, &sample_devices());
        assert_eq!(
            res,
            AliasResolution::FallbackDefault {
                device_id: "Speakers (Realtek)".to_owned()
            }
        );
    }
}
