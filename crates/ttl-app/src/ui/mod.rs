//! Modular UI views extracted from TtlApp.

pub(crate) mod chat_feed;
pub(crate) mod crm_panel;
pub(crate) mod moderation_panel;
pub(crate) mod settings;
pub(crate) mod top_bar;

use egui::{Color32, RichText, Ui};
use ttl_protocol::{ConnectionState, CoreEvent, TagSource};

use crate::app::FeedFilter;
use crate::theme;

pub(crate) fn connection_badge_meta(state: &ConnectionState) -> (&'static str, Color32, Option<String>) {
    match state {
        ConnectionState::Disconnected => ("toolbar.conn.disconnected", theme::TEXT_MUTED, None),
        ConnectionState::Signing { room_handle } => (
            "toolbar.conn.signing",
            theme::ACCENT_INFO,
            Some(format!("Signing URL for {room_handle}")),
        ),
        ConnectionState::Connecting { room_handle } => (
            "toolbar.conn.connecting",
            theme::ACCENT_INFO,
            Some(format!("Connecting to {room_handle}")),
        ),
        ConnectionState::Connected {
            room_handle,
            room_id,
        } => (
            "toolbar.conn.connected",
            theme::ACCENT_SUCCESS,
            Some(match room_id {
                Some(id) => format!("{room_handle} (room_id={id})"),
                None => room_handle.clone(),
            }),
        ),
        ConnectionState::Reconnecting {
            room_handle,
            attempt,
            next_retry_ms,
            reason,
        } => (
            "toolbar.conn.reconnecting",
            theme::ACCENT_WARN,
            Some(format!(
                "{room_handle} attempt #{attempt} in {next_retry_ms}ms: {reason}"
            )),
        ),
        ConnectionState::FatalError {
            room_handle,
            code,
            message,
        } => (
            "toolbar.conn.error",
            theme::ACCENT_ALERT,
            Some(format!("{room_handle} [{code}]: {message}")),
        ),
    }
}

pub(crate) fn tag_color(tag: &str, source: TagSource) -> Color32 {
    if tag.eq_ignore_ascii_case("VIP") {
        theme::ACCENT_GIFT
    } else if tag.eq_ignore_ascii_case("Regular") {
        theme::ACCENT_INFO
    } else if tag.eq_ignore_ascii_case("Troll") {
        theme::ACCENT_ALERT
    } else {
        match source {
            TagSource::Auto => theme::ACCENT_SUCCESS,
            TagSource::Manual => theme::ACCENT_SYNTHETIC,
        }
    }
}

pub(crate) fn short_timestamp(ts: &str) -> &str {
    ts.get(..19).unwrap_or(ts)
}

pub(crate) fn kv_row(ui: &mut Ui, label: &str, value: &str, value_color: Color32) {
    ui.label(RichText::new(label).small().color(theme::TEXT_MUTED));
    ui.label(RichText::new(value).monospace().small().color(value_color));
    ui.end_row();
}

pub(crate) fn matches_filter(filter: FeedFilter, payload: &CoreEvent) -> bool {
    match filter {
        FeedFilter::All => true,
        FeedFilter::Gifts => matches!(payload, CoreEvent::Gift(_)),
        FeedFilter::QuestionsMentions => match payload {
            CoreEvent::Chat(chat) => {
                chat.text.contains('?')
                    || chat.text.contains('¿')
                    || chat.text.contains('@')
                    || chat.reply_to_user_id.is_some()
                    || !chat.mentioned_user_ids.is_empty()
            }
            _ => false,
        },
        FeedFilter::SubsVips => match payload {
            CoreEvent::Chat(chat) => {
                chat.viewer.is_tiktok_mod
                    || chat.crm_tags.iter().any(|t| t.eq_ignore_ascii_case("VIP"))
                    || chat.badges.iter().any(|b| {
                        let lower = b.to_ascii_lowercase();
                        lower.contains("sub") || lower.contains("vip") || lower.contains("mod")
                    })
            }
            CoreEvent::Gift(gift) => {
                gift.viewer.is_tiktok_mod
                    || gift
                        .viewer
                        .tags
                        .iter()
                        .any(|t| t.eq_ignore_ascii_case("VIP"))
            }
            _ => false,
        },
    }
}

