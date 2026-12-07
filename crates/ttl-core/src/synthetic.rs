//! Built-in Synthetic Event Emitter for offline verification and replay testing.

use ttl_protocol::{
    AutoModDisposition, ChatEvent, CoreEvent, FollowEvent, GiftEvent, HealthSeverity,
    HealthSubsystem, SyntheticEventKind, SystemHealthEvent, ViewerCountEvent, ViewerId,
    ViewerSnapshot,
};

/// Deterministic generator producing realistic sample events without network access.
#[derive(Debug, Default)]
pub struct SyntheticEmitter {
    counter: u64,
}

impl SyntheticEmitter {
    /// Creates a new synthetic emitter starting from sequence counter 0.
    #[must_use]
    pub fn new() -> Self {
        Self { counter: 0 }
    }

    /// Generates one or more realistic [`CoreEvent`] payloads for `kind`.
    pub fn generate(&mut self, kind: SyntheticEventKind) -> Vec<CoreEvent> {
        match kind {
            SyntheticEventKind::Chat => vec![self.next_chat()],
            SyntheticEventKind::Gift => vec![self.next_gift()],
            SyntheticEventKind::Follow => vec![self.next_follow()],
            SyntheticEventKind::ViewerCount => vec![self.next_viewer_count()],
            SyntheticEventKind::SystemHealth => vec![self.next_system_health()],
            SyntheticEventKind::Burst => vec![
                self.next_viewer_count(),
                self.next_chat(),
                self.next_follow(),
                self.next_gift(),
                self.next_chat(),
            ],
        }
    }

    fn next_chat(&mut self) -> CoreEvent {
        self.counter += 1;
        let idx = self.counter;
        let sample_messages = [
            "Loving the Linux setup today! Smooth FPS.",
            "¡Saludos desde Guadalajara! ¿Qué modelo estás armando?",
            "Can we check the replay speed at 5x?",
            "VR-HUD mode is going to be so clean for VRChat streams.",
            "Zero browser RAM overhead feels unreal.",
        ];
        let text = sample_messages[(idx as usize) % sample_messages.len()].to_owned();
        let viewer = sample_viewer(idx);
        let crm_tags = viewer.tags.clone();
        let badges = if viewer.is_tiktok_mod {
            vec!["Moderator".to_owned()]
        } else {
            vec!["Top Gifter".to_owned()]
        };

        CoreEvent::Chat(Box::new(ChatEvent {
            message_id: format!("synth-msg-{idx:06}"),
            viewer,
            text,
            reply_to_user_id: None,
            reply_to_message_id: None,
            mentioned_user_ids: Vec::new(),
            badges,
            crm_tags,
            automod_disposition: AutoModDisposition::Passed,
        }))
    }

    fn next_gift(&mut self) -> CoreEvent {
        self.counter += 1;
        let idx = self.counter;
        let gifts = [
            ("gift_rose", "Rose", 1_u64, 5_u32),
            ("gift_gg", "GG", 10_u64, 3_u32),
            ("gift_galaxy", "Galaxy", 1000_u64, 1_u32),
            ("gift_confetti", "Confetti", 100_u64, 2_u32),
        ];
        let (gift_id, gift_name, diamond_cost, repeat_count) = gifts[(idx as usize) % gifts.len()];
        let viewer = sample_viewer(idx);

        CoreEvent::Gift(Box::new(GiftEvent {
            gift_id: gift_id.to_owned(),
            gift_name: gift_name.to_owned(),
            viewer,
            diamond_cost,
            repeat_count,
            repeat_end: true,
            combo_group_id: format!("synth-combo-{idx:06}"),
        }))
    }

    fn next_follow(&mut self) -> CoreEvent {
        self.counter += 1;
        CoreEvent::Follow(Box::new(FollowEvent {
            viewer: sample_viewer(self.counter),
        }))
    }

    fn next_viewer_count(&mut self) -> CoreEvent {
        self.counter += 1;
        let concurrent_viewers = 120 + (self.counter * 7) % 85;
        CoreEvent::ViewerCount(Box::new(ViewerCountEvent {
            concurrent_viewers,
            top_viewers: vec![sample_viewer(1), sample_viewer(2)],
        }))
    }

    fn next_system_health(&mut self) -> CoreEvent {
        self.counter += 1;
        CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
            subsystem: HealthSubsystem::EventBus,
            severity: HealthSeverity::Info,
            code: "SYNTHETIC_HEARTBEAT".to_owned(),
            message: format!("Synthetic diagnostic pulse #{}", self.counter),
        }))
    }
}

fn sample_viewer(seed: u64) -> ViewerSnapshot {
    let roster = [
        ("7001001", "valeria_vr", "Valeria VR", true, 1250_u64, 48_u64, &["VIP", "Regular"][..]),
        ("7001002", "diego_linux", "Diego Linux", false, 320_u64, 19_u64, &["Regular"][..]),
        ("7001003", "mika_dev", "Mika", false, 2400_u64, 83_u64, &["VIP"][..]),
        ("7001004", "carlos_live", "Carlos Live", false, 45_u64, 6_u64, &[][..]),
    ];
    let (uid, username, display_name, is_mod, coins, msgs, tags) =
        roster[(seed as usize) % roster.len()];

    ViewerSnapshot {
        user_id: ViewerId::new(uid),
        sec_uid: Some(format!("sec_{uid}")),
        username: username.to_owned(),
        display_name: display_name.to_owned(),
        is_tiktok_mod: is_mod,
        is_local_mod_whitelisted: is_mod,
        total_coins_gifted: coins,
        message_count: msgs,
        tags: tags.iter().map(|t| (*t).to_owned()).collect(),
    }
}
