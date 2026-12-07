//! Pure Rust `prost` Protobuf definitions and normalizer for TikTok Live
//! `PushFrame` and Webcast messages.
//!
//! Decodes and normalizes all 10 live ingestion `CoreEvent` variants:
//! `Chat`, `Gift` (tracking `repeat_end` accurately), `Follow`, `LikeBatch`,
//! `ViewerCount`, `Join`, `Share`, `PollUpdate`, `GoalUpdate`, and `BattleUpdate`.

use std::io::Read;

use flate2::read::GzDecoder;
use prost::Message;
use tracing::warn;
use ttl_protocol::{
    AutoModDisposition, BattleStatus, BattleUpdateEvent, ChatEvent, CoreEvent, FollowEvent,
    GiftEvent, GoalType, GoalUpdateEvent, JoinEvent, LikeBatchEvent, PollOption, PollStatus,
    PollUpdateEvent, ShareEvent, ViewerCountEvent, ViewerId, ViewerSnapshot,
};

use crate::error::IngestError;

/// Outer WebSocket transport frame used by TikTok Live push servers.
#[derive(Clone, PartialEq, Message)]
pub struct PushFrame {
    /// Sequence identifier.
    #[prost(uint64, tag = "1")]
    pub seq_id: u64,
    /// Log identifier echoed back in ack frames.
    #[prost(uint64, tag = "2")]
    pub log_id: u64,
    /// Service identifier.
    #[prost(uint64, tag = "3")]
    pub service: u64,
    /// Transport method identifier.
    #[prost(uint64, tag = "4")]
    pub method: u64,
    /// Key-value transport headers (e.g. `compress_type: gzip`).
    #[prost(message, repeated, tag = "5")]
    pub headers: Vec<PushHeader>,
    /// Payload encoding label (e.g. `pb`, `gzip`).
    #[prost(string, tag = "6")]
    pub payload_encoding: String,
    /// Payload type (`msg`, `ack`, `hb`).
    #[prost(string, tag = "7")]
    pub payload_type: String,
    /// Raw or gzip-compressed inner Protobuf payload.
    #[prost(bytes = "vec", tag = "8")]
    pub payload: Vec<u8>,
}

/// Key-value header entry inside [`PushFrame`].
#[derive(Clone, PartialEq, Message)]
pub struct PushHeader {
    /// Header key.
    #[prost(string, tag = "1")]
    pub key: String,
    /// Header value.
    #[prost(string, tag = "2")]
    pub value: String,
}

/// Inner Webcast batch container carried in [`PushFrame::payload`] and returned
/// by TikTok/EulerStream `/webcast/fetch` responses.
#[derive(Clone, PartialEq, Message)]
pub struct WebcastResponse {
    /// Individual typed Webcast messages in this push packet.
    #[prost(message, repeated, tag = "1")]
    pub messages: Vec<WebcastMessage>,
    /// Cursor string for resumable fetches/reconnects.
    #[prost(string, tag = "2")]
    pub cursor: String,
    /// Recommended fetch interval in milliseconds.
    #[prost(int64, tag = "3")]
    pub fetch_interval: i64,
    /// Server timestamp.
    #[prost(int64, tag = "4")]
    pub now: i64,
    /// Opaque internal extension string echoed in acks and WS query params.
    #[prost(string, tag = "5")]
    pub internal_ext: String,
    /// Transport fetch type indicator (`1` = polling, `2` = websocket).
    #[prost(int32, tag = "6")]
    pub fetch_type: i32,
    /// Key-value routing query parameters appended to [`Self::push_server`].
    #[prost(btree_map = "string, string", tag = "7")]
    pub route_params: std::collections::BTreeMap<String, String>,
    /// Recommended WebSocket heartbeat duration in milliseconds.
    #[prost(int64, tag = "8")]
    pub heartbeat_duration: i64,
    /// Whether the server expects an `ack` PushFrame for this packet.
    #[prost(bool, tag = "9")]
    pub need_ack: bool,
    /// Signed WebSocket push server base URL (`wss://...`).
    #[prost(string, tag = "10")]
    pub push_server: String,
}

/// Single typed event entry inside [`WebcastResponse`].
#[derive(Clone, PartialEq, Message)]
pub struct WebcastMessage {
    /// Webcast method name (e.g. `WebcastChatMessage`, `WebcastGiftMessage`).
    #[prost(string, tag = "1")]
    pub method: String,
    /// Serialized Protobuf payload for `method`.
    #[prost(bytes = "vec", tag = "2")]
    pub payload: Vec<u8>,
    /// Platform message ID.
    #[prost(int64, tag = "3")]
    pub msg_id: i64,
}

/// Common message header embedded in Webcast payloads.
#[derive(Clone, PartialEq, Message)]
pub struct WebcastCommon {
    /// Method string.
    #[prost(string, tag = "1")]
    pub method: String,
    /// Platform message identifier.
    #[prost(int64, tag = "2")]
    pub msg_id: i64,
    /// Room identifier.
    #[prost(int64, tag = "3")]
    pub room_id: i64,
    /// Optional display text key (e.g. `pm_main_follow_message_viewer_2`, `pm_mt_guidance_share`).
    #[prost(string, tag = "8")]
    pub display_text_key: String,
}

/// Viewer moderation/role attributes inside [`WebcastUser`].
#[derive(Clone, PartialEq, Message)]
pub struct UserAttributes {
    /// `true` when TikTok reports the viewer as a room moderator/admin.
    #[prost(bool, tag = "3")]
    pub is_admin: bool,
}

/// Live badge descriptor inside [`WebcastUser`].
#[derive(Clone, PartialEq, Message)]
pub struct UserBadge {
    /// Human-readable badge label (e.g. `Moderator`, `Subscriber`, `Top Gifter`).
    #[prost(string, tag = "1")]
    pub label: String,
}

/// TikTok viewer identity payload.
#[derive(Clone, PartialEq, Message)]
pub struct WebcastUser {
    /// Immutable numeric TikTok `user_id`.
    #[prost(int64, tag = "1")]
    pub id: i64,
    /// Display nickname.
    #[prost(string, tag = "3")]
    pub nickname: String,
    /// Mutable `@handle` (`displayId` / `uniqueId`).
    #[prost(string, tag = "38")]
    pub display_id: String,
    /// Secondary immutable `sec_uid`.
    #[prost(string, tag = "46")]
    pub sec_uid: String,
    /// Role attributes (moderator flag).
    #[prost(message, optional, tag = "23")]
    pub user_attr: Option<UserAttributes>,
    /// Live badges shown next to the user.
    #[prost(message, repeated, tag = "64")]
    pub badges: Vec<UserBadge>,
}

/// `WebcastChatMessage` Protobuf payload.
#[derive(Clone, PartialEq, Message)]
pub struct WebcastChatMessage {
    /// Common message header.
    #[prost(message, optional, tag = "1")]
    pub common: Option<WebcastCommon>,
    /// Author user.
    #[prost(message, optional, tag = "2")]
    pub user: Option<WebcastUser>,
    /// Chat text body.
    #[prost(string, tag = "3")]
    pub content: String,
    /// Optional directly mentioned / replied-to user.
    #[prost(message, optional, tag = "5")]
    pub at_user: Option<WebcastUser>,
    /// Optional replied-to message ID.
    #[prost(int64, tag = "19")]
    pub reply_to_msg_id: i64,
    /// Additional explicitly mentioned user IDs.
    #[prost(int64, repeated, tag = "20")]
    pub mentioned_user_ids: Vec<i64>,
}

/// Gift metadata inside [`WebcastGiftMessage`].
#[derive(Clone, PartialEq, Message)]
pub struct GiftInfo {
    /// Gift display name (e.g. `Rose`, `Galaxy`).
    #[prost(string, tag = "16")]
    pub name: String,
    /// Unit diamond cost.
    #[prost(int32, tag = "12")]
    pub diamond_count: i32,
    /// Gift type: `1` = combo/streakable gift, other values = single-shot gift.
    #[prost(int32, tag = "5")]
    pub gift_type: i32,
}

/// `WebcastGiftMessage` Protobuf payload.
#[derive(Clone, PartialEq, Message)]
pub struct WebcastGiftMessage {
    /// Common message header.
    #[prost(message, optional, tag = "1")]
    pub common: Option<WebcastCommon>,
    /// Platform gift ID.
    #[prost(int64, tag = "2")]
    pub gift_id: i64,
    /// Combo group identifier.
    #[prost(int64, tag = "15")]
    pub group_id: i64,
    /// Current combo repeat count.
    #[prost(int32, tag = "5")]
    pub repeat_count: i32,
    /// Sender user.
    #[prost(message, optional, tag = "7")]
    pub user: Option<WebcastUser>,
    /// Non-zero when a streakable gift combo has finished (`repeat_end = true`).
    #[prost(int32, tag = "9")]
    pub repeat_end: i32,
    /// Gift metadata.
    #[prost(message, optional, tag = "16")]
    pub gift: Option<GiftInfo>,
}

/// `WebcastSocialMessage` Protobuf payload (Follow and Share events).
#[derive(Clone, PartialEq, Message)]
pub struct WebcastSocialMessage {
    /// Common message header.
    #[prost(message, optional, tag = "1")]
    pub common: Option<WebcastCommon>,
    /// Acting viewer.
    #[prost(message, optional, tag = "2")]
    pub user: Option<WebcastUser>,
    /// Action code: `1` = Follow, `3` = Share.
    #[prost(int64, tag = "4")]
    pub action: i64,
}

/// `WebcastLikeMessage` Protobuf payload.
#[derive(Clone, PartialEq, Message)]
pub struct WebcastLikeMessage {
    /// Common message header.
    #[prost(message, optional, tag = "1")]
    pub common: Option<WebcastCommon>,
    /// Number of likes in this batch.
    #[prost(int64, tag = "2")]
    pub count: i64,
    /// Cumulative room likes.
    #[prost(int64, tag = "3")]
    pub total: i64,
    /// Viewer sending likes.
    #[prost(message, optional, tag = "5")]
    pub user: Option<WebcastUser>,
}

/// Ranked top viewer entry inside [`WebcastRoomUserSeqMessage`].
#[derive(Clone, PartialEq, Message)]
pub struct RoomUserRank {
    /// Viewer identity.
    #[prost(message, optional, tag = "1")]
    pub user: Option<WebcastUser>,
    /// Contribution score.
    #[prost(int64, tag = "2")]
    pub score: i64,
}

/// `WebcastRoomUserSeqMessage` Protobuf payload (`ViewerCount`).
#[derive(Clone, PartialEq, Message)]
pub struct WebcastRoomUserSeqMessage {
    /// Ranked top viewers in the room.
    #[prost(message, repeated, tag = "2")]
    pub ranks: Vec<RoomUserRank>,
    /// Current concurrent viewer count.
    #[prost(int64, tag = "3")]
    pub total: i64,
}

/// `WebcastMemberMessage` Protobuf payload (`Join`).
#[derive(Clone, PartialEq, Message)]
pub struct WebcastMemberMessage {
    /// Common message header.
    #[prost(message, optional, tag = "1")]
    pub common: Option<WebcastCommon>,
    /// Viewer who joined the room.
    #[prost(message, optional, tag = "2")]
    pub user: Option<WebcastUser>,
}

/// Option entry inside [`WebcastPollMessage`].
#[derive(Clone, PartialEq, Message)]
pub struct WebcastPollOption {
    /// Option identifier.
    #[prost(int32, tag = "1")]
    pub option_idx: i32,
    /// Option label text.
    #[prost(string, tag = "2")]
    pub display_content: String,
    /// Current vote count.
    #[prost(int64, tag = "3")]
    pub votes: i64,
}

/// `WebcastPollMessage` Protobuf payload (`PollUpdate`).
#[derive(Clone, PartialEq, Message)]
pub struct WebcastPollMessage {
    /// Poll identifier.
    #[prost(int64, tag = "2")]
    pub poll_id: i64,
    /// Message type: `0` = started, `1` = ended, `2` = updated.
    #[prost(int64, tag = "3")]
    pub message_type: i64,
    /// Poll question text.
    #[prost(string, tag = "4")]
    pub question: String,
    /// Poll options and vote counts.
    #[prost(message, repeated, tag = "5")]
    pub options: Vec<WebcastPollOption>,
}

/// `WebcastGoalUpdateMessage` Protobuf payload (`GoalUpdate`).
#[derive(Clone, PartialEq, Message)]
pub struct WebcastGoalUpdateMessage {
    /// Goal identifier.
    #[prost(int64, tag = "1")]
    pub goal_id: i64,
    /// Goal type: `1` = Gift, `2` = Like, `3` = Sub.
    #[prost(int32, tag = "2")]
    pub goal_type: i32,
    /// Human-readable description.
    #[prost(string, tag = "3")]
    pub description: String,
    /// Current progress value.
    #[prost(int64, tag = "4")]
    pub current_value: i64,
    /// Target completion value.
    #[prost(int64, tag = "5")]
    pub target_value: i64,
    /// Whether the goal is completed.
    #[prost(bool, tag = "6")]
    pub completed: bool,
}

/// `WebcastLinkMicBattle` / `WebcastLinkMicArmies` Protobuf payload (`BattleUpdate`).
#[derive(Clone, PartialEq, Message)]
pub struct WebcastBattleMessage {
    /// Battle identifier.
    #[prost(int64, tag = "1")]
    pub battle_id: i64,
    /// Battle status: `0` = Started, `1` = ScoreTick, `2` = Ended.
    #[prost(int32, tag = "2")]
    pub status: i32,
    /// Remaining seconds.
    #[prost(uint32, tag = "3")]
    pub remaining_sec: u32,
    /// Host score.
    #[prost(uint64, tag = "4")]
    pub host_score: u64,
    /// Opponent display name.
    #[prost(string, tag = "5")]
    pub opponent_name: String,
    /// Opponent score.
    #[prost(uint64, tag = "6")]
    pub opponent_score: u64,
}

/// Result of decoding one WebSocket binary [`PushFrame`].
#[derive(Debug, Default)]
pub struct DecodedFrame {
    /// Normalized [`CoreEvent`] payloads ready for the pipeline.
    pub events: Vec<CoreEvent>,
    /// Optional serialized `ack` [`PushFrame`] to send back on the WebSocket.
    pub ack_frame_bytes: Option<Vec<u8>>,
    /// Updated cursor when present in `WebcastResponse`.
    pub cursor: Option<String>,
    /// Count of individual inner messages that failed Protobuf decoding.
    pub malformed_messages: usize,
}

/// Decodes a binary WebSocket [`PushFrame`] into normalized [`CoreEvent`] values.
///
/// Individual malformed Webcast messages are skipped and counted in
/// [`DecodedFrame::malformed_messages`] so one bad payload never breaks the stream.
pub fn decode_push_frame(bytes: &[u8]) -> Result<DecodedFrame, IngestError> {
    let frame = PushFrame::decode(bytes)?;
    if frame.payload.is_empty() {
        return Ok(DecodedFrame::default());
    }

    let raw_payload = if is_gzip_payload(&frame) {
        let mut decoder = GzDecoder::new(frame.payload.as_slice());
        let mut decompressed = Vec::new();
        decoder.read_to_end(&mut decompressed)?;
        decompressed
    } else {
        frame.payload
    };

    let response = WebcastResponse::decode(raw_payload.as_slice())?;
    let mut out = DecodedFrame {
        cursor: if response.cursor.is_empty() {
            None
        } else {
            Some(response.cursor)
        },
        ..DecodedFrame::default()
    };

    if response.need_ack {
        let ack = PushFrame {
            seq_id: frame.seq_id,
            log_id: frame.log_id,
            service: frame.service,
            method: frame.method,
            headers: Vec::new(),
            payload_encoding: String::new(),
            payload_type: "ack".to_owned(),
            payload: response.internal_ext.into_bytes(),
        };
        out.ack_frame_bytes = Some(ack.encode_to_vec());
    }

    for msg in response.messages {
        match decode_webcast_message(&msg) {
            Ok(Some(event)) => out.events.push(event),
            Ok(None) => {}
            Err(err) => {
                out.malformed_messages += 1;
                warn!(
                    method = %msg.method,
                    msg_id = msg.msg_id,
                    error = %err,
                    "Skipped malformed TikTok Webcast message"
                );
            }
        }
    }

    Ok(out)
}

/// Builds a minimal heartbeat `PushFrame` (`hb`) to keep the WebSocket alive.
#[must_use]
pub fn build_heartbeat_frame() -> Vec<u8> {
    PushFrame {
        seq_id: 0,
        log_id: 0,
        service: 0,
        method: 0,
        headers: Vec::new(),
        payload_encoding: String::new(),
        payload_type: "hb".to_owned(),
        payload: Vec::new(),
    }
    .encode_to_vec()
}

fn is_gzip_payload(frame: &PushFrame) -> bool {
    if frame.payload_encoding.eq_ignore_ascii_case("gzip") {
        return true;
    }
    if frame
        .headers
        .iter()
        .any(|h| h.key.eq_ignore_ascii_case("compress_type") && h.value.eq_ignore_ascii_case("gzip"))
    {
        return true;
    }
    frame.payload.len() >= 2 && frame.payload[0] == 0x1f && frame.payload[1] == 0x8b
}

fn decode_webcast_message(msg: &WebcastMessage) -> Result<Option<CoreEvent>, prost::DecodeError> {
    let data = msg.payload.as_slice();
    match msg.method.as_str() {
        "WebcastChatMessage" => {
            let chat = WebcastChatMessage::decode(data)?;
            let Some(user) = chat.user else {
                return Ok(None);
            };
            let (viewer, badges) = normalize_user(&user);
            let message_id = chat
                .common
                .as_ref()
                .map(|c| c.msg_id)
                .filter(|id| *id > 0)
                .unwrap_or(msg.msg_id)
                .to_string();
            let reply_to_user_id = chat
                .at_user
                .as_ref()
                .filter(|u| u.id > 0)
                .map(|u| ViewerId::new(u.id.to_string()));
            let reply_to_message_id = (chat.reply_to_msg_id > 0).then(|| chat.reply_to_msg_id.to_string());
            let mut mentioned_user_ids: Vec<ViewerId> = chat
                .mentioned_user_ids
                .into_iter()
                .filter(|id| *id > 0)
                .map(|id| ViewerId::new(id.to_string()))
                .collect();
            if let Some(at_id) = &reply_to_user_id
                && !mentioned_user_ids.contains(at_id)
            {
                mentioned_user_ids.push(at_id.clone());
            }

            Ok(Some(CoreEvent::Chat(Box::new(ChatEvent {
                message_id,
                viewer,
                text: chat.content,
                reply_to_user_id,
                reply_to_message_id,
                mentioned_user_ids,
                badges,
                crm_tags: Vec::new(),
                automod_disposition: AutoModDisposition::Passed,
            }))))
        }
        "WebcastGiftMessage" => {
            let gift = WebcastGiftMessage::decode(data)?;
            let Some(user) = gift.user else {
                return Ok(None);
            };
            let (viewer, _) = normalize_user(&user);
            let (gift_name, diamond_cost, is_streakable) = match gift.gift {
                Some(info) => (
                    if info.name.is_empty() {
                        format!("Gift #{}", gift.gift_id)
                    } else {
                        info.name
                    },
                    u64::try_from(info.diamond_count.max(0)).unwrap_or(0),
                    info.gift_type == 1,
                ),
                None => (format!("Gift #{}", gift.gift_id), 0, true),
            };
            // Streakable gifts (`gift_type == 1`) settle only when `repeat_end != 0`.
            // Single-shot gifts (`gift_type != 1`) are immediately settled.
            let repeat_end = if is_streakable {
                gift.repeat_end != 0
            } else {
                true
            };
            let repeat_count = u32::try_from(gift.repeat_count.max(1)).unwrap_or(1);
            let combo_group_id = if gift.group_id > 0 {
                gift.group_id.to_string()
            } else {
                format!("{}-{}", viewer.user_id, gift.gift_id)
            };

            Ok(Some(CoreEvent::Gift(Box::new(GiftEvent {
                gift_id: gift.gift_id.to_string(),
                gift_name,
                viewer,
                diamond_cost,
                repeat_count,
                repeat_end,
                combo_group_id,
            }))))
        }
        "WebcastSocialMessage" => {
            let social = WebcastSocialMessage::decode(data)?;
            let Some(user) = social.user else {
                return Ok(None);
            };
            let (viewer, _) = normalize_user(&user);
            let display_key = social
                .common
                .as_ref()
                .map(|c| c.display_text_key.as_str())
                .unwrap_or_default();
            if social.action == 3 || display_key.contains("share") {
                Ok(Some(CoreEvent::Share(Box::new(ShareEvent { viewer }))))
            } else {
                Ok(Some(CoreEvent::Follow(Box::new(FollowEvent { viewer }))))
            }
        }
        "WebcastLikeMessage" => {
            let like = WebcastLikeMessage::decode(data)?;
            let Some(user) = like.user else {
                return Ok(None);
            };
            let (viewer, _) = normalize_user(&user);
            Ok(Some(CoreEvent::LikeBatch(Box::new(LikeBatchEvent {
                viewer,
                like_count: u32::try_from(like.count.max(1)).unwrap_or(u32::MAX),
                total_room_likes: u64::try_from(like.total.max(0)).unwrap_or(0),
            }))))
        }
        "WebcastRoomUserSeqMessage" => {
            let seq = WebcastRoomUserSeqMessage::decode(data)?;
            let top_viewers = seq
                .ranks
                .into_iter()
                .filter_map(|r| r.user.map(|u| normalize_user(&u).0))
                .collect();
            Ok(Some(CoreEvent::ViewerCount(Box::new(ViewerCountEvent {
                concurrent_viewers: u64::try_from(seq.total.max(0)).unwrap_or(0),
                top_viewers,
            }))))
        }
        "WebcastMemberMessage" => {
            let member = WebcastMemberMessage::decode(data)?;
            let Some(user) = member.user else {
                return Ok(None);
            };
            let (viewer, _) = normalize_user(&user);
            Ok(Some(CoreEvent::Join(Box::new(JoinEvent { viewer }))))
        }
        "WebcastPollMessage" => {
            let poll = WebcastPollMessage::decode(data)?;
            let status = if poll.message_type == 1 {
                PollStatus::Ended
            } else {
                PollStatus::Active
            };
            let options = poll
                .options
                .into_iter()
                .map(|opt| PollOption {
                    id: opt.option_idx.to_string(),
                    label: opt.display_content,
                    votes: u64::try_from(opt.votes.max(0)).unwrap_or(0),
                })
                .collect();
            Ok(Some(CoreEvent::PollUpdate(Box::new(PollUpdateEvent {
                poll_id: poll.poll_id.to_string(),
                question: poll.question,
                status,
                options,
            }))))
        }
        "WebcastGoalUpdateMessage" => {
            let goal = WebcastGoalUpdateMessage::decode(data)?;
            let goal_type = match goal.goal_type {
                2 => GoalType::Like,
                3 => GoalType::Sub,
                _ => GoalType::Gift,
            };
            let current_value = u64::try_from(goal.current_value.max(0)).unwrap_or(0);
            let target_value = u64::try_from(goal.target_value.max(0)).unwrap_or(0);
            let completed = goal.completed || (target_value > 0 && current_value >= target_value);
            Ok(Some(CoreEvent::GoalUpdate(Box::new(GoalUpdateEvent {
                goal_id: goal.goal_id.to_string(),
                goal_type,
                description: goal.description,
                current_value,
                target_value,
                completed,
            }))))
        }
        "WebcastLinkMicBattle" | "WebcastLinkMicArmies" => {
            let battle = WebcastBattleMessage::decode(data)?;
            let status = match battle.status {
                0 => BattleStatus::Started,
                2 => BattleStatus::Ended,
                _ => BattleStatus::ScoreTick,
            };
            Ok(Some(CoreEvent::BattleUpdate(Box::new(BattleUpdateEvent {
                battle_id: battle.battle_id.to_string(),
                status,
                remaining_sec: battle.remaining_sec,
                host_score: battle.host_score,
                opponent_name: battle.opponent_name,
                opponent_score: battle.opponent_score,
            }))))
        }
        _ => Ok(None),
    }
}

fn normalize_user(user: &WebcastUser) -> (ViewerSnapshot, Vec<String>) {
    let badges: Vec<String> = user
        .badges
        .iter()
        .map(|b| b.label.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    let is_mod = user.user_attr.as_ref().is_some_and(|attr| attr.is_admin)
        || badges
            .iter()
            .any(|b| b.eq_ignore_ascii_case("moderator") || b.eq_ignore_ascii_case("mod"));

    let username = if user.display_id.is_empty() {
        format!("user_{}", user.id)
    } else {
        user.display_id.clone()
    };
    let display_name = if user.nickname.is_empty() {
        username.clone()
    } else {
        user.nickname.clone()
    };
    let sec_uid = (!user.sec_uid.is_empty()).then(|| user.sec_uid.clone());

    let snapshot = ViewerSnapshot {
        user_id: ViewerId::new(user.id.to_string()),
        sec_uid,
        username,
        display_name,
        is_tiktok_mod: is_mod,
        is_local_mod_whitelisted: false,
        total_coins_gifted: 0,
        message_count: 0,
        tags: Vec::new(),
    };
    (snapshot, badges)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use flate2::Compression;
    use flate2::write::GzEncoder;

    use super::*;

    fn sample_user(id: i64, handle: &str, nick: &str, is_mod: bool) -> WebcastUser {
        WebcastUser {
            id,
            nickname: nick.to_owned(),
            display_id: handle.to_owned(),
            sec_uid: format!("sec_{id}"),
            user_attr: Some(UserAttributes { is_admin: is_mod }),
            badges: if is_mod {
                vec![UserBadge {
                    label: "Moderator".to_owned(),
                }]
            } else {
                vec![UserBadge {
                    label: "Subscriber".to_owned(),
                }]
            },
        }
    }

    fn wrap_in_push_frame(messages: Vec<WebcastMessage>, gzip: bool, need_ack: bool) -> Vec<u8> {
        let resp = WebcastResponse {
            messages,
            cursor: "cur_123".to_owned(),
            fetch_interval: 1000,
            now: 1_700_000_000,
            internal_ext: "ext_token".to_owned(),
            need_ack,
            ..Default::default()
        };
        let raw = resp.encode_to_vec();
        let (payload, headers, encoding) = if gzip {
            let mut enc = GzEncoder::new(Vec::new(), Compression::default());
            enc.write_all(&raw).unwrap();
            (
                enc.finish().unwrap(),
                vec![PushHeader {
                    key: "compress_type".to_owned(),
                    value: "gzip".to_owned(),
                }],
                "gzip".to_owned(),
            )
        } else {
            (raw, Vec::new(), "pb".to_owned())
        };

        PushFrame {
            seq_id: 1,
            log_id: 42,
            service: 1,
            method: 1,
            headers,
            payload_encoding: encoding,
            payload_type: "msg".to_owned(),
            payload,
        }
        .encode_to_vec()
    }

    #[test]
    fn decodes_chat_gift_streak_poll_goal_battle_and_social_events() {
        let chat = WebcastChatMessage {
            common: Some(WebcastCommon {
                method: "WebcastChatMessage".to_owned(),
                msg_id: 9001,
                room_id: 100,
                display_text_key: String::new(),
            }),
            user: Some(sample_user(101, "valeria_vr", "Valeria", true)),
            content: "Hello @diego_linux?".to_owned(),
            at_user: Some(sample_user(102, "diego_linux", "Diego", false)),
            reply_to_msg_id: 8999,
            mentioned_user_ids: vec![102],
        };

        let gift_in_progress = WebcastGiftMessage {
            common: None,
            gift_id: 5655,
            group_id: 777,
            repeat_count: 3,
            user: Some(sample_user(102, "diego_linux", "Diego", false)),
            repeat_end: 0,
            gift: Some(GiftInfo {
                name: "Rose".to_owned(),
                diamond_count: 1,
                gift_type: 1,
            }),
        };

        let gift_settled = WebcastGiftMessage {
            repeat_count: 5,
            repeat_end: 1,
            ..gift_in_progress.clone()
        };

        let follow = WebcastSocialMessage {
            common: None,
            user: Some(sample_user(103, "mika_dev", "Mika", false)),
            action: 1,
        };

        let share = WebcastSocialMessage {
            common: None,
            user: Some(sample_user(103, "mika_dev", "Mika", false)),
            action: 3,
        };

        let like = WebcastLikeMessage {
            common: None,
            count: 15,
            total: 4200,
            user: Some(sample_user(103, "mika_dev", "Mika", false)),
        };

        let viewers = WebcastRoomUserSeqMessage {
            ranks: vec![RoomUserRank {
                user: Some(sample_user(101, "valeria_vr", "Valeria", true)),
                score: 500,
            }],
            total: 312,
        };

        let join = WebcastMemberMessage {
            common: None,
            user: Some(sample_user(104, "carlos_live", "Carlos", false)),
        };

        let poll = WebcastPollMessage {
            poll_id: 55,
            message_type: 0,
            question: "Next game?".to_owned(),
            options: vec![
                WebcastPollOption {
                    option_idx: 1,
                    display_content: "VRChat".to_owned(),
                    votes: 42,
                },
                WebcastPollOption {
                    option_idx: 2,
                    display_content: "Beat Saber".to_owned(),
                    votes: 28,
                },
            ],
        };

        let goal = WebcastGoalUpdateMessage {
            goal_id: 88,
            goal_type: 1,
            description: "Rose Goal".to_owned(),
            current_value: 75,
            target_value: 100,
            completed: false,
        };

        let battle = WebcastBattleMessage {
            battle_id: 99,
            status: 1,
            remaining_sec: 145,
            host_score: 2500,
            opponent_name: "RivalStreamer".to_owned(),
            opponent_score: 1900,
        };

        let messages = vec![
            WebcastMessage {
                method: "WebcastChatMessage".to_owned(),
                payload: chat.encode_to_vec(),
                msg_id: 9001,
            },
            WebcastMessage {
                method: "WebcastGiftMessage".to_owned(),
                payload: gift_in_progress.encode_to_vec(),
                msg_id: 9002,
            },
            WebcastMessage {
                method: "WebcastGiftMessage".to_owned(),
                payload: gift_settled.encode_to_vec(),
                msg_id: 9003,
            },
            WebcastMessage {
                method: "WebcastSocialMessage".to_owned(),
                payload: follow.encode_to_vec(),
                msg_id: 9004,
            },
            WebcastMessage {
                method: "WebcastSocialMessage".to_owned(),
                payload: share.encode_to_vec(),
                msg_id: 9005,
            },
            WebcastMessage {
                method: "WebcastLikeMessage".to_owned(),
                payload: like.encode_to_vec(),
                msg_id: 9006,
            },
            WebcastMessage {
                method: "WebcastRoomUserSeqMessage".to_owned(),
                payload: viewers.encode_to_vec(),
                msg_id: 9007,
            },
            WebcastMessage {
                method: "WebcastMemberMessage".to_owned(),
                payload: join.encode_to_vec(),
                msg_id: 9008,
            },
            WebcastMessage {
                method: "WebcastPollMessage".to_owned(),
                payload: poll.encode_to_vec(),
                msg_id: 9009,
            },
            WebcastMessage {
                method: "WebcastGoalUpdateMessage".to_owned(),
                payload: goal.encode_to_vec(),
                msg_id: 9010,
            },
            WebcastMessage {
                method: "WebcastLinkMicBattle".to_owned(),
                payload: battle.encode_to_vec(),
                msg_id: 9011,
            },
        ];

        let bytes = wrap_in_push_frame(messages, true, true);
        let decoded = decode_push_frame(&bytes).unwrap();
        assert_eq!(decoded.malformed_messages, 0);
        assert_eq!(decoded.cursor.as_deref(), Some("cur_123"));
        assert!(decoded.ack_frame_bytes.is_some());
        assert_eq!(decoded.events.len(), 11);

        match &decoded.events[0] {
            CoreEvent::Chat(c) => {
                assert_eq!(c.viewer.user_id, ViewerId::new("101"));
                assert!(c.viewer.is_tiktok_mod);
                assert_eq!(c.reply_to_user_id, Some(ViewerId::new("102")));
                assert_eq!(c.reply_to_message_id.as_deref(), Some("8999"));
            }
            other => panic!("expected Chat, got {other:?}"),
        }

        match &decoded.events[1] {
            CoreEvent::Gift(g) => {
                assert!(!g.repeat_end);
                assert_eq!(g.repeat_count, 3);
            }
            other => panic!("expected Gift (in progress), got {other:?}"),
        }

        match &decoded.events[2] {
            CoreEvent::Gift(g) => {
                assert!(g.repeat_end);
                assert_eq!(g.repeat_count, 5);
                assert_eq!(g.diamond_cost, 1);
            }
            other => panic!("expected Gift (settled), got {other:?}"),
        }

        assert_eq!(decoded.events[3].variant_name(), "Follow");
        assert_eq!(decoded.events[4].variant_name(), "Share");
        assert_eq!(decoded.events[5].variant_name(), "LikeBatch");
        assert_eq!(decoded.events[6].variant_name(), "ViewerCount");
        assert_eq!(decoded.events[7].variant_name(), "Join");

        match &decoded.events[8] {
            CoreEvent::PollUpdate(p) => {
                assert_eq!(p.question, "Next game?");
                assert_eq!(p.status, PollStatus::Active);
                assert_eq!(p.options.len(), 2);
                assert_eq!(p.options[0].votes, 42);
            }
            other => panic!("expected PollUpdate, got {other:?}"),
        }

        match &decoded.events[9] {
            CoreEvent::GoalUpdate(g) => {
                assert_eq!(g.goal_type, GoalType::Gift);
                assert_eq!(g.current_value, 75);
                assert_eq!(g.target_value, 100);
                assert!(!g.completed);
            }
            other => panic!("expected GoalUpdate, got {other:?}"),
        }

        match &decoded.events[10] {
            CoreEvent::BattleUpdate(b) => {
                assert_eq!(b.status, BattleStatus::ScoreTick);
                assert_eq!(b.host_score, 2500);
                assert_eq!(b.opponent_score, 1900);
                assert_eq!(b.opponent_name, "RivalStreamer");
            }
            other => panic!("expected BattleUpdate, got {other:?}"),
        }
    }

    #[test]
    fn malformed_inner_message_is_counted_without_aborting_batch() {
        let valid_join = WebcastMemberMessage {
            common: None,
            user: Some(sample_user(201, "good_user", "Good", false)),
        };
        let messages = vec![
            WebcastMessage {
                method: "WebcastChatMessage".to_owned(),
                payload: vec![0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF],
                msg_id: 1,
            },
            WebcastMessage {
                method: "WebcastMemberMessage".to_owned(),
                payload: valid_join.encode_to_vec(),
                msg_id: 2,
            },
        ];
        let bytes = wrap_in_push_frame(messages, false, false);
        let decoded = decode_push_frame(&bytes).unwrap();
        assert_eq!(decoded.malformed_messages, 1);
        assert_eq!(decoded.events.len(), 1);
        assert_eq!(decoded.events[0].variant_name(), "Join");
    }
}
