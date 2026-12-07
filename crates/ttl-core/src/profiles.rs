//! Context-Aware Profile Engine (SRS Section 5.3):
//! - Cross-platform OS process detector (`sysinfo`, 100% safe Rust preserving `unsafe_code = "forbid"`).
//! - Reactive OBS active scene listener (`CurrentProgramSceneChanged`).
//! - `2.0s` hysteresis debounce preventing layout flicker on quick Alt-Tab.
//! - Explicit **Manual Profile Lock** pausing automatic profile switching.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use sysinfo::{ProcessesToUpdate, System};
use ttl_protocol::{ContextProfileConfig, ProfileStateSnapshot};

/// Hysteresis debounce window required before an automatic profile switch commits (SRS 5.3).
pub const PROFILE_HYSTERESIS_DEBOUNCE: Duration = Duration::from_secs(2);

/// Atomic profile switch notification emitted when the active profile changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileSwitchEvent {
    /// Newly active profile ID.
    pub profile_id: String,
    /// Portable dock layout name associated with this profile.
    pub layout_name: String,
    /// Whether this profile activates borderless high-contrast VR-HUD Mode.
    pub vr_hud_mode: bool,
    /// Addon IDs that should be running while this profile is active.
    pub desired_addons: Vec<String>,
    /// Diagnostic explanation of what triggered the switch.
    pub reason: String,
}

/// Stateful Context-Aware Profile Engine enforcing `2.0s` hysteresis and Manual Profile Lock.
#[derive(Debug)]
pub struct ProfileEngine {
    active_profile_id: String,
    manual_lock: bool,
    profiles: Vec<ContextProfileConfig>,
    app_aliases: BTreeMap<String, Vec<String>>,
    last_detected_app_alias: Option<String>,
    last_detected_obs_scene: Option<String>,
    pending_candidate: Option<(String, Instant, String)>,
    debounce: Duration,
}

impl ProfileEngine {
    /// Creates a new profile engine with the standard `2.0s` hysteresis debounce.
    #[must_use]
    pub fn new(
        initial_profile_id: String,
        profiles: Vec<ContextProfileConfig>,
        app_aliases: BTreeMap<String, Vec<String>>,
    ) -> Self {
        Self::with_debounce(
            initial_profile_id,
            profiles,
            app_aliases,
            PROFILE_HYSTERESIS_DEBOUNCE,
        )
    }

    /// Creates a profile engine with an explicit debounce duration (useful for unit tests).
    #[must_use]
    pub fn with_debounce(
        initial_profile_id: String,
        profiles: Vec<ContextProfileConfig>,
        app_aliases: BTreeMap<String, Vec<String>>,
        debounce: Duration,
    ) -> Self {
        let active_profile_id = if profiles.iter().any(|p| p.id == initial_profile_id) {
            initial_profile_id
        } else {
            profiles
                .first()
                .map(|p| p.id.clone())
                .unwrap_or_else(|| "desktop_moderation".to_owned())
        };

        Self {
            active_profile_id,
            manual_lock: false,
            profiles,
            app_aliases,
            last_detected_app_alias: None,
            last_detected_obs_scene: None,
            pending_candidate: None,
            debounce,
        }
    }

    /// Returns the currently active profile ID.
    #[must_use]
    pub fn active_profile_id(&self) -> &str {
        &self.active_profile_id
    }

    /// Returns `true` when Manual Profile Lock is engaged.
    #[must_use]
    pub const fn is_manual_locked(&self) -> bool {
        self.manual_lock
    }

    /// Engages or releases Manual Profile Lock.
    pub fn set_manual_lock(&mut self, locked: bool) {
        self.manual_lock = locked;
        if locked {
            self.pending_candidate = None;
        }
    }

    /// Replaces the configured profiles list.
    pub fn update_profiles(&mut self, profiles: Vec<ContextProfileConfig>) {
        if !profiles.is_empty() {
            self.profiles = profiles;
            if !self.profiles.iter().any(|p| p.id == self.active_profile_id)
                && let Some(first) = self.profiles.first()
            {
                self.active_profile_id = first.id.clone();
            }
        }
    }

    /// Updates the OS-scoped logical app alias map (`os_bindings.<os>.toml`).
    pub fn update_app_aliases(&mut self, app_aliases: BTreeMap<String, Vec<String>>) {
        self.app_aliases = app_aliases;
    }

    /// Immediately switches to `profile_id` on explicit user selection (bypasses debounce).
    pub fn set_active_profile_manual(&mut self, profile_id: &str) -> Option<ProfileSwitchEvent> {
        let profile = self.profiles.iter().find(|p| p.id == profile_id)?.clone();
        self.pending_candidate = None;
        if self.active_profile_id == profile.id {
            return None;
        }
        self.active_profile_id = profile.id.clone();
        Some(ProfileSwitchEvent {
            profile_id: profile.id,
            layout_name: profile.layout_name,
            vr_hud_mode: profile.vr_hud_mode,
            desired_addons: profile.desired_addons,
            reason: "Manual profile selection".to_owned(),
        })
    }

    /// Evaluates currently running OS process names against logical `app_aliases`
    /// (`work_cad`, `vrchat`, `competitive_game`).
    pub fn observe_running_processes(
        &mut self,
        process_names: &[String],
        now: Instant,
    ) -> Option<ProfileSwitchEvent> {
        let matched_alias = self.match_app_alias(process_names);
        self.last_detected_app_alias = matched_alias.clone();

        if let Some(alias) = matched_alias
            && let Some(profile_id) = self
                .profiles
                .iter()
                .find(|p| p.app_aliases.iter().any(|a| a.eq_ignore_ascii_case(&alias)))
                .map(|p| p.id.clone())
        {
            return self.evaluate_candidate(
                profile_id,
                now,
                format!("Detected OS app alias '{alias}'"),
            );
        }
        None
    }

    /// Reactively observes an OBS active program scene change (`CurrentProgramSceneChanged`).
    pub fn observe_obs_scene(
        &mut self,
        scene_name: &str,
        now: Instant,
    ) -> Option<ProfileSwitchEvent> {
        self.last_detected_obs_scene = Some(scene_name.to_owned());

        if let Some(profile_id) = self
            .profiles
            .iter()
            .find(|p| p.obs_scenes.iter().any(|s| s.eq_ignore_ascii_case(scene_name)))
            .map(|p| p.id.clone())
        {
            return self.evaluate_candidate(
                profile_id,
                now,
                format!("Detected OBS scene '{scene_name}'"),
            );
        }
        None
    }

    /// Advances any pending debounced candidate (called on the 1 Hz context tick).
    pub fn tick(&mut self, now: Instant) -> Option<ProfileSwitchEvent> {
        if self.manual_lock {
            self.pending_candidate = None;
            return None;
        }
        let (candidate_id, since, reason) = self.pending_candidate.clone()?;
        if now.duration_since(since) >= self.debounce {
            return self.commit_switch(&candidate_id, reason);
        }
        None
    }

    /// Produces a non-blocking [`ProfileStateSnapshot`] for the UI toolbar.
    #[must_use]
    pub fn snapshot(&self) -> ProfileStateSnapshot {
        let active_profile = self
            .profiles
            .iter()
            .find(|p| p.id == self.active_profile_id);
        let active_layout_name = active_profile
            .map(|p| p.layout_name.clone())
            .unwrap_or_else(|| self.active_profile_id.clone());
        let vr_hud_mode = active_profile.is_some_and(|p| p.vr_hud_mode);

        ProfileStateSnapshot {
            active_profile_id: self.active_profile_id.clone(),
            active_layout_name,
            vr_hud_mode,
            manual_lock: self.manual_lock,
            last_detected_app_alias: self.last_detected_app_alias.clone(),
            last_detected_obs_scene: self.last_detected_obs_scene.clone(),
            pending_profile_id: self.pending_candidate.as_ref().map(|(id, _, _)| id.clone()),
            available_profiles: self.profiles.clone(),
        }
    }

    fn match_app_alias(&self, process_names: &[String]) -> Option<String> {
        // Check aliases in deterministic BTreeMap order, prioritizing vrchat / work_cad / competitive_game
        for (alias, exe_names) in &self.app_aliases {
            for proc_name in process_names {
                if exe_names
                    .iter()
                    .any(|exe| exe.eq_ignore_ascii_case(proc_name))
                {
                    return Some(alias.clone());
                }
            }
        }
        None
    }

    fn evaluate_candidate(
        &mut self,
        candidate_id: String,
        now: Instant,
        reason: String,
    ) -> Option<ProfileSwitchEvent> {
        if self.manual_lock {
            self.pending_candidate = None;
            return None;
        }
        if candidate_id == self.active_profile_id {
            self.pending_candidate = None;
            return None;
        }

        if let Some((ref pending_id, since, _)) = self.pending_candidate
            && pending_id == &candidate_id
        {
            if now.duration_since(since) >= self.debounce {
                return self.commit_switch(&candidate_id, reason);
            }
            return None;
        }

        self.pending_candidate = Some((candidate_id, now, reason));
        None
    }

    fn commit_switch(&mut self, profile_id: &str, reason: String) -> Option<ProfileSwitchEvent> {
        self.pending_candidate = None;
        let profile = self.profiles.iter().find(|p| p.id == profile_id)?.clone();
        if self.active_profile_id == profile.id {
            return None;
        }
        self.active_profile_id = profile.id.clone();
        Some(ProfileSwitchEvent {
            profile_id: profile.id,
            layout_name: profile.layout_name,
            vr_hud_mode: profile.vr_hud_mode,
            desired_addons: profile.desired_addons,
            reason,
        })
    }
}

/// Safe, cross-platform OS running-process snapshotter backed by `sysinfo`.
///
/// Designed to run inside `tokio::task::spawn_blocking` at 1 Hz so Tokio async
/// worker threads never block on OS process enumeration.
#[derive(Default)]
pub struct SafeProcessScanner {
    system: System,
}

impl SafeProcessScanner {
    /// Creates a new `sysinfo`-backed process scanner.
    #[must_use]
    pub fn new() -> Self {
        Self {
            system: System::new(),
        }
    }

    /// Refreshes the OS process table and returns lowercase process executable names.
    pub fn scan_process_names(&mut self) -> Vec<String> {
        self.system
            .refresh_processes(ProcessesToUpdate::All, true);
        self.system
            .processes()
            .values()
            .map(|p| p.name().to_string_lossy().into_owned())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use ttl_protocol::default_context_profiles;

    use super::*;

    fn sample_aliases() -> BTreeMap<String, Vec<String>> {
        let mut map = BTreeMap::new();
        map.insert("vrchat".to_owned(), vec!["vrchat.exe".to_owned()]);
        map.insert("work_cad".to_owned(), vec!["blender.exe".to_owned()]);
        map
    }

    #[test]
    fn enforces_2s_hysteresis_debounce_for_os_app_and_obs_scene() {
        let mut engine = ProfileEngine::new(
            "desktop_moderation".to_owned(),
            default_context_profiles(),
            sample_aliases(),
        );
        let t0 = Instant::now();

        // First observation starts 2.0s debounce window (no immediate switch)
        assert!(
            engine
                .observe_running_processes(&["vrchat.exe".to_owned()], t0)
                .is_none()
        );
        assert_eq!(engine.active_profile_id(), "desktop_moderation");
        assert_eq!(
            engine.snapshot().pending_profile_id.as_deref(),
            Some("vrchat_creator")
        );

        // At 1.5s still debouncing
        assert!(
            engine
                .observe_running_processes(
                    &["vrchat.exe".to_owned()],
                    t0 + Duration::from_millis(1500)
                )
                .is_none()
        );
        assert_eq!(engine.active_profile_id(), "desktop_moderation");

        // At 2.1s debounce elapses -> atomic switch commits!
        let switched = engine
            .observe_running_processes(
                &["vrchat.exe".to_owned()],
                t0 + Duration::from_millis(2100),
            )
            .expect("should switch after 2.0s debounce");
        assert_eq!(switched.profile_id, "vrchat_creator");
        assert_eq!(switched.layout_name, "vrchat_creator");
        assert_eq!(engine.active_profile_id(), "vrchat_creator");

        // Quick OBS scene flicker before 2.0s does not switch
        let t1 = t0 + Duration::from_secs(5);
        assert!(engine.observe_obs_scene("Work", t1).is_none());
        assert!(
            engine
                .observe_obs_scene("VR_Main", t1 + Duration::from_millis(500))
                .is_none()
        );
        assert_eq!(engine.active_profile_id(), "vrchat_creator");
        assert!(engine.snapshot().pending_profile_id.is_none());
    }

    #[test]
    fn manual_profile_lock_blocks_automatic_switches_until_released() {
        let mut engine = ProfileEngine::new(
            "desktop_moderation".to_owned(),
            default_context_profiles(),
            sample_aliases(),
        );
        engine.set_manual_lock(true);

        let t0 = Instant::now();
        assert!(engine.observe_obs_scene("VR_Main", t0).is_none());
        assert!(engine.tick(t0 + Duration::from_secs(5)).is_none());
        assert_eq!(engine.active_profile_id(), "desktop_moderation");

        // Manual selection still works while locked
        let manual = engine
            .set_active_profile_manual("work_music")
            .expect("manual selection should succeed");
        assert_eq!(manual.profile_id, "work_music");
        assert_eq!(engine.active_profile_id(), "work_music");

        // Release lock -> automatic switching resumes with 2.0s debounce
        engine.set_manual_lock(false);
        assert!(engine.observe_obs_scene("VR_Main", t0 + Duration::from_secs(10)).is_none());
        let auto = engine
            .tick(t0 + Duration::from_secs(13))
            .expect("should auto-switch after unlock + 2.0s");
        assert_eq!(auto.profile_id, "vrchat_creator");
    }
}
