//! Isolated CPU worker engine coordinating logical audio alias routing, SFX
//! playback, and bounded-priority offline Piper TTS with `SkipCurrent`,
//! `FlushQueue`, and `ToggleMute`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::JoinHandle;

use tracing::warn;
use ttl_protocol::{
    AudioAliasBinding, AudioTtsSnapshot, SystemHealthEvent, TtsPriority, TtsQueueItem,
};
use uuid::Uuid;

use crate::piper::{PiperOnnxSynthesizer, TtsSynthesizer, scan_piper_voices};
use crate::queue::TtsPriorityQueue;
use crate::router::{AliasResolution, AudioBackend, CpalRodioBackend, resolve_audio_alias};
use crate::sanitizer::sanitize_tts_text;

/// Callback invoked whenever `ttl-audio` emits a [`SystemHealthEvent`] (e.g. `ALIAS_UNBOUND`).
pub type HealthCallback = Arc<dyn Fn(SystemHealthEvent) + Send + Sync>;

struct SfxRequest {
    alias: String,
    file_path: PathBuf,
    volume: f32,
}

struct WorkerShared {
    queue: TtsPriorityQueue,
    sfx_queue: Vec<SfxRequest>,
    in_flight: Option<TtsQueueItem>,
    muted: bool,
    default_voice: String,
    aliases: BTreeMap<String, AudioAliasBinding>,
    shutdown: bool,
}

/// Cheaply cloneable, non-blocking handle to the isolated `ttl-audio` CPU worker.
#[derive(Clone)]
pub struct AudioTtsHandle {
    state: Arc<(Mutex<WorkerShared>, Condvar)>,
    skip_flag: Arc<AtomicBool>,
    snapshot: Arc<RwLock<AudioTtsSnapshot>>,
    data_root: PathBuf,
    models_dir: PathBuf,
    backend: Arc<dyn AudioBackend>,
}

/// Owning handle to the `ttl-audio` worker thread (joined cleanly on shutdown/drop).
pub struct AudioTtsEngine {
    handle: AudioTtsHandle,
    worker: Option<JoinHandle<()>>,
}

impl AudioTtsEngine {
    /// Starts the production audio router & offline Piper TTS worker thread.
    pub fn start(
        data_root: PathBuf,
        models_dir: PathBuf,
        aliases: BTreeMap<String, AudioAliasBinding>,
        default_voice: String,
        health_cb: HealthCallback,
    ) -> Self {
        let backend: Arc<dyn AudioBackend> = Arc::new(CpalRodioBackend);
        let synthesizer: Arc<dyn TtsSynthesizer> = Arc::new(PiperOnnxSynthesizer::new(&models_dir));
        Self::start_with_backends(
            data_root,
            models_dir,
            aliases,
            default_voice,
            backend,
            synthesizer,
            health_cb,
        )
    }

    /// Starts the worker thread with injectable [`AudioBackend`] and [`TtsSynthesizer`]
    /// (ideal for deterministic headless CI tests).
    pub fn start_with_backends(
        data_root: PathBuf,
        models_dir: PathBuf,
        aliases: BTreeMap<String, AudioAliasBinding>,
        default_voice: String,
        backend: Arc<dyn AudioBackend>,
        synthesizer: Arc<dyn TtsSynthesizer>,
        health_cb: HealthCallback,
    ) -> Self {
        let devices = backend.enumerate_output_devices();
        let voices = scan_piper_voices(&models_dir);
        let initial_snapshot = AudioTtsSnapshot {
            devices,
            aliases: aliases.clone(),
            voices,
            default_voice: default_voice.clone(),
            muted: false,
            in_flight: None,
            queued: Vec::new(),
        };

        let snapshot = Arc::new(RwLock::new(initial_snapshot));
        let skip_flag = Arc::new(AtomicBool::new(false));
        let state = Arc::new((
            Mutex::new(WorkerShared {
                queue: TtsPriorityQueue::new(),
                sfx_queue: Vec::new(),
                in_flight: None,
                muted: false,
                default_voice,
                aliases,
                shutdown: false,
            }),
            Condvar::new(),
        ));

        let handle = AudioTtsHandle {
            state: Arc::clone(&state),
            skip_flag: Arc::clone(&skip_flag),
            snapshot: Arc::clone(&snapshot),
            data_root,
            models_dir,
            backend: Arc::clone(&backend),
        };

        let worker_state = Arc::clone(&state);
        let worker_skip = Arc::clone(&skip_flag);
        let worker_snap = Arc::clone(&snapshot);
        let worker_backend = Arc::clone(&backend);

        let worker = std::thread::Builder::new()
            .name("ttl-audio-tts".to_owned())
            .spawn(move || {
                run_audio_worker(
                    worker_state,
                    worker_skip,
                    worker_snap,
                    worker_backend,
                    synthesizer,
                    health_cb,
                );
            })
            .ok();

        Self { handle, worker }
    }

    /// Returns a cheaply cloneable non-blocking [`AudioTtsHandle`].
    #[must_use]
    pub fn handle(&self) -> AudioTtsHandle {
        self.handle.clone()
    }

    /// Signals shutdown and joins the dedicated CPU worker thread cleanly.
    pub fn shutdown(mut self) {
        self.handle.request_shutdown();
        if let Some(join) = self.worker.take() {
            let _ = join.join();
        }
    }
}

impl Drop for AudioTtsEngine {
    fn drop(&mut self) {
        self.handle.request_shutdown();
        if let Some(join) = self.worker.take() {
            let _ = join.join();
        }
    }
}

impl AudioTtsHandle {
    /// Returns a non-blocking snapshot of devices, aliases, voices, and TTS queue.
    #[must_use]
    pub fn snapshot(&self) -> AudioTtsSnapshot {
        self.snapshot
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Sanitizes and enqueues a TTS utterance onto the bounded priority queue (capacity `32`).
    /// Returns `true` if queued, `false` if dropped (empty after sanitization or queue full).
    pub fn enqueue_tts(
        &self,
        alias: impl Into<String>,
        voice: impl Into<String>,
        raw_text: &str,
        priority: TtsPriority,
    ) -> bool {
        let sanitized = sanitize_tts_text(raw_text);
        if sanitized.is_empty() {
            return false;
        }

        let (lock, cvar) = &*self.state;
        let Ok(mut guard) = lock.lock() else {
            return false;
        };

        let voice_str = voice.into();
        let resolved_voice = if voice_str.trim().is_empty() {
            guard.default_voice.clone()
        } else {
            voice_str
        };

        let item = TtsQueueItem {
            id: Uuid::new_v4(),
            alias: alias.into(),
            voice: resolved_voice,
            text: sanitized,
            priority,
        };

        let accepted = guard.queue.enqueue(item);
        if accepted {
            // High priority preempts queued Normal items without cutting off an in-flight High utterance.
            // If an in-flight Normal utterance is playing when High arrives, we let High jump ahead
            // of all queued Normal items and notify immediately.
            sync_snapshot_locked(&guard, &self.snapshot);
            cvar.notify_one();
        }
        accepted
    }

    /// Immediately aborts the currently playing TTS utterance without clearing queued items.
    pub fn skip_current(&self) {
        self.skip_flag.store(true, Ordering::Release);
        let (_, cvar) = &*self.state;
        cvar.notify_one();
    }

    /// Immediately clears all pending TTS utterances and aborts any in-flight utterance.
    pub fn flush_queue(&self) -> usize {
        self.skip_flag.store(true, Ordering::Release);
        let (lock, cvar) = &*self.state;
        let removed = if let Ok(mut guard) = lock.lock() {
            let n = guard.queue.flush();
            sync_snapshot_locked(&guard, &self.snapshot);
            n
        } else {
            0
        };
        cvar.notify_one();
        removed
    }

    /// Toggles global TTS mute state (muting also interrupts the current utterance).
    pub fn toggle_mute(&self) -> bool {
        let (lock, cvar) = &*self.state;
        let muted = if let Ok(mut guard) = lock.lock() {
            guard.muted = !guard.muted;
            if guard.muted {
                self.skip_flag.store(true, Ordering::Release);
            }
            sync_snapshot_locked(&guard, &self.snapshot);
            guard.muted
        } else {
            false
        };
        cvar.notify_one();
        muted
    }

    /// Updates the default Piper TTS voice identifier.
    pub fn set_default_voice(&self, voice: impl Into<String>) {
        let (lock, _) = &*self.state;
        if let Ok(mut guard) = lock.lock() {
            guard.default_voice = voice.into();
            sync_snapshot_locked(&guard, &self.snapshot);
        }
    }

    /// Updates a logical audio alias binding (`vr_headset`, `obs_alerts`, `desktop_monitor`).
    pub fn update_alias(&self, alias: impl Into<String>, binding: AudioAliasBinding) {
        let (lock, _) = &*self.state;
        if let Ok(mut guard) = lock.lock() {
            guard.aliases.insert(alias.into(), binding);
            sync_snapshot_locked(&guard, &self.snapshot);
        }
    }

    /// Re-enumerates OS audio output devices and local Piper voices in `./data/tts_models/`.
    pub fn refresh_devices_and_voices(&self) {
        let devices = self.backend.enumerate_output_devices();
        let voices = scan_piper_voices(&self.models_dir);
        if let Ok(mut snap) = self.snapshot.write() {
            snap.devices = devices;
            snap.voices = voices;
        }
    }

    /// Enqueues a local SFX file (resolved relative to `./data/`, preventing path traversal).
    pub fn play_sfx(&self, alias: impl Into<String>, relative_file: &str, volume: f32) -> bool {
        let rel = Path::new(relative_file);
        if rel.is_absolute()
            || rel
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            warn!(file = relative_file, "Rejected unsafe SFX path");
            return false;
        }
        let full_path = self.data_root.join(rel);
        let (lock, cvar) = &*self.state;
        if let Ok(mut guard) = lock.lock() {
            guard.sfx_queue.push(SfxRequest {
                alias: alias.into(),
                file_path: full_path,
                volume: volume.clamp(0.0, 1.0),
            });
            cvar.notify_one();
            true
        } else {
            false
        }
    }

    fn request_shutdown(&self) {
        self.skip_flag.store(true, Ordering::Release);
        let (lock, cvar) = &*self.state;
        if let Ok(mut guard) = lock.lock() {
            guard.shutdown = true;
        }
        cvar.notify_all();
    }
}

fn sync_snapshot_locked(guard: &WorkerShared, snapshot: &Arc<RwLock<AudioTtsSnapshot>>) {
    if let Ok(mut snap) = snapshot.write() {
        snap.aliases = guard.aliases.clone();
        snap.default_voice = guard.default_voice.clone();
        snap.muted = guard.muted;
        snap.in_flight = guard.in_flight.clone();
        snap.queued = guard.queue.snapshot();
    }
}

fn run_audio_worker(
    state: Arc<(Mutex<WorkerShared>, Condvar)>,
    skip_flag: Arc<AtomicBool>,
    snapshot: Arc<RwLock<AudioTtsSnapshot>>,
    backend: Arc<dyn AudioBackend>,
    synthesizer: Arc<dyn TtsSynthesizer>,
    health_cb: HealthCallback,
) {
    let (lock, cvar) = &*state;
    let sfx_cancel = AtomicBool::new(false);

    loop {
        enum NextWork {
            Sfx(SfxRequest, BTreeMap<String, AudioAliasBinding>),
            Tts(TtsQueueItem, BTreeMap<String, AudioAliasBinding>, bool),
            Exit,
        }

        let work = {
            let Ok(mut guard) = lock.lock() else {
                break;
            };
            while !guard.shutdown && guard.sfx_queue.is_empty() && guard.queue.is_empty() {
                match cvar.wait(guard) {
                    Ok(g) => guard = g,
                    Err(_) => return,
                }
            }
            if guard.shutdown {
                NextWork::Exit
            } else if !guard.sfx_queue.is_empty() {
                let req = guard.sfx_queue.remove(0);
                NextWork::Sfx(req, guard.aliases.clone())
            } else if let Some(item) = guard.queue.pop_next() {
                let muted = guard.muted;
                guard.in_flight = Some(item.clone());
                skip_flag.store(false, Ordering::Release);
                sync_snapshot_locked(&guard, &snapshot);
                NextWork::Tts(item, guard.aliases.clone(), muted)
            } else {
                continue;
            }
        };

        match work {
            NextWork::Exit => break,
            NextWork::Sfx(req, aliases) => {
                let devices = backend.enumerate_output_devices();
                match resolve_audio_alias(&req.alias, &aliases, &devices) {
                    AliasResolution::Resolved { device_id }
                    | AliasResolution::FallbackDefault { device_id } => {
                        if let Err(err) =
                            backend.play_file(&device_id, &req.file_path, req.volume, &sfx_cancel)
                        {
                            warn!(error = %err, file = %req.file_path.display(), "SFX playback failed");
                        }
                    }
                    AliasResolution::MutedUnbound { health } => {
                        health_cb(health);
                    }
                }
            }
            NextWork::Tts(item, aliases, muted) => {
                if !muted {
                    let devices = backend.enumerate_output_devices();
                    match resolve_audio_alias(&item.alias, &aliases, &devices) {
                        AliasResolution::Resolved { device_id }
                        | AliasResolution::FallbackDefault { device_id } => {
                            match synthesizer.synthesize(&item.voice, &item.text) {
                                Ok(audio) => {
                                    if let Err(err) = backend.play_pcm(
                                        &device_id,
                                        &audio.samples,
                                        audio.sample_rate,
                                        audio.channels,
                                        1.0,
                                        &skip_flag,
                                    ) {
                                        warn!(error = %err, "TTS PCM playback failed");
                                    }
                                }
                                Err(err) => {
                                    warn!(error = %err, "TTS synthesis failed");
                                }
                            }
                        }
                        AliasResolution::MutedUnbound { health } => {
                            health_cb(health);
                        }
                    }
                }

                if let Ok(mut guard) = lock.lock() {
                    guard.in_flight = None;
                    sync_snapshot_locked(&guard, &snapshot);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use tempfile::TempDir;
    use ttl_protocol::{
        AUDIO_ALIAS_OBS_ALERTS, AUDIO_ALIAS_VR_HEADSET, AudioDeviceInfo, MissingDevicePolicy,
    };

    use super::*;
    use crate::piper::SilentSynthesizer;
    use crate::router::MockAudioBackend;

    #[test]
    fn skip_current_and_flush_queue_interrupt_playback_and_clear_pending() {
        let dir = TempDir::new().unwrap();
        let devices = vec![AudioDeviceInfo {
            id: "Headset".to_owned(),
            name: "Headset".to_owned(),
            is_default: true,
        }];
        let backend = MockAudioBackend::new(devices, Duration::from_millis(200));
        let synth = Arc::new(SilentSynthesizer::default());

        let mut aliases = BTreeMap::new();
        aliases.insert(
            AUDIO_ALIAS_VR_HEADSET.to_owned(),
            AudioAliasBinding {
                device_id: "Headset".to_owned(),
                missing_device_policy: MissingDevicePolicy::Mute,
            },
        );

        let health_events = Arc::new(Mutex::new(Vec::new()));
        let health_clone = Arc::clone(&health_events);
        let engine = AudioTtsEngine::start_with_backends(
            dir.path().to_path_buf(),
            dir.path().join("tts_models"),
            aliases,
            "mock".to_owned(),
            backend.clone(),
            synth,
            Arc::new(move |ev| {
                if let Ok(mut g) = health_clone.lock() {
                    g.push(ev);
                }
            }),
        );

        let handle = engine.handle();
        assert!(handle.enqueue_tts(AUDIO_ALIAS_VR_HEADSET, "", "first utterance", TtsPriority::Normal));
        assert!(handle.enqueue_tts(AUDIO_ALIAS_VR_HEADSET, "", "second utterance", TtsPriority::Normal));
        assert!(handle.enqueue_tts(AUDIO_ALIAS_VR_HEADSET, "", "third utterance", TtsPriority::Normal));

        // Wait until the first utterance is in flight
        let deadline = Instant::now() + Duration::from_secs(2);
        while handle.snapshot().in_flight.is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }

        // FlushQueue should drop pending items and cancel the in-flight item
        let removed = handle.flush_queue();
        assert!(removed >= 1);

        let deadline = Instant::now() + Duration::from_secs(2);
        while handle.snapshot().in_flight.is_some() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }

        let records = backend.records();
        assert_eq!(records.len(), 1);
        assert!(records[0].cancelled);

        engine.shutdown();
    }

    #[test]
    fn unbound_vr_headset_emits_alias_unbound_health_and_never_leaks_audio() {
        let dir = TempDir::new().unwrap();
        let devices = vec![AudioDeviceInfo {
            id: "Room Speakers".to_owned(),
            name: "Room Speakers".to_owned(),
            is_default: true,
        }];
        let backend = MockAudioBackend::new(devices, Duration::ZERO);
        let synth = Arc::new(SilentSynthesizer::default());

        let health_events = Arc::new(Mutex::new(Vec::new()));
        let health_clone = Arc::clone(&health_events);
        let engine = AudioTtsEngine::start_with_backends(
            dir.path().to_path_buf(),
            dir.path().join("tts_models"),
            BTreeMap::new(),
            "mock".to_owned(),
            backend.clone(),
            synth,
            Arc::new(move |ev| {
                if let Ok(mut g) = health_clone.lock() {
                    g.push(ev);
                }
            }),
        );

        let handle = engine.handle();
        // Private VR headset utterance with unplugged headset must NOT leak to Room Speakers
        assert!(handle.enqueue_tts(AUDIO_ALIAS_VR_HEADSET, "", "private chat", TtsPriority::High));
        // Public OBS alert with FallbackDefault SHOULD play on Room Speakers
        assert!(handle.enqueue_tts(AUDIO_ALIAS_OBS_ALERTS, "", "public alert", TtsPriority::Normal));

        let deadline = Instant::now() + Duration::from_secs(2);
        while backend.records().is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(30));

        let records = backend.records();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].device_id, "Room Speakers");

        let alerts = health_events.lock().unwrap().clone();
        assert!(alerts.iter().any(|h| h.code == "ALIAS_UNBOUND"));

        engine.shutdown();
    }
}
