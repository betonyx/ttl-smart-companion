//! `obs-websocket` v5 wire framing, SHA-256 challenge-response authentication,
//! and telemetry bitrate calculation.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::error::{ObsError, ObsResult};

/// `obs-websocket` v5 opcode: Server Hello.
pub const OP_HELLO: u64 = 0;
/// `obs-websocket` v5 opcode: Client Identify.
pub const OP_IDENTIFY: u64 = 1;
/// `obs-websocket` v5 opcode: Server Identified.
pub const OP_IDENTIFIED: u64 = 2;
/// `obs-websocket` v5 opcode: Server Event.
pub const OP_EVENT: u64 = 5;
/// `obs-websocket` v5 opcode: Client Request.
pub const OP_REQUEST: u64 = 6;
/// `obs-websocket` v5 opcode: Server RequestResponse.
pub const OP_REQUEST_RESPONSE: u64 = 7;

/// Event subscription bitmask: General (1) | Scenes (4) | Inputs (8) | Outputs (64) | SceneItems (128).
pub const EVENT_SUBSCRIPTIONS_MASK: u64 = (1 << 0) | (1 << 2) | (1 << 3) | (1 << 6) | (1 << 7);

/// Computes the `obs-websocket` v5 authentication response string:
/// `base64(sha256(base64(sha256(password + salt)) + challenge))`.
#[must_use]
pub fn compute_auth_response(password: &str, salt: &str, challenge: &str) -> String {
    let mut secret_hasher = Sha256::new();
    secret_hasher.update(password.as_bytes());
    secret_hasher.update(salt.as_bytes());
    let secret = BASE64.encode(secret_hasher.finalize());

    let mut auth_hasher = Sha256::new();
    auth_hasher.update(secret.as_bytes());
    auth_hasher.update(challenge.as_bytes());
    BASE64.encode(auth_hasher.finalize())
}

/// Builds a serialized `Identify` (op 1) JSON frame.
#[must_use]
pub fn build_identify_message(authentication: Option<&str>) -> String {
    let mut data = json!({
        "rpcVersion": 1,
        "eventSubscriptions": EVENT_SUBSCRIPTIONS_MASK,
    });
    if let Some(auth) = authentication
        && let Some(obj) = data.as_object_mut()
    {
        obj.insert("authentication".to_owned(), Value::String(auth.to_owned()));
    }
    json!({ "op": OP_IDENTIFY, "d": data }).to_string()
}

/// Builds a serialized `Request` (op 6) JSON frame.
#[must_use]
pub fn build_request_message(
    request_type: &str,
    request_id: &str,
    request_data: Option<Value>,
) -> String {
    let mut data = json!({
        "requestType": request_type,
        "requestId": request_id,
    });
    if let Some(req_data) = request_data
        && let Some(obj) = data.as_object_mut()
    {
        obj.insert("requestData".to_owned(), req_data);
    }
    json!({ "op": OP_REQUEST, "d": data }).to_string()
}

/// Parsed inbound `obs-websocket` v5 message.
#[derive(Debug, Clone)]
pub enum ObsInboundMessage {
    /// Server `Hello` (op 0) with optional authentication challenge & salt.
    Hello {
        /// RPC version advertised by OBS.
        rpc_version: u64,
        /// Optional `(challenge, salt)` pair when authentication is enabled.
        auth_challenge: Option<(String, String)>,
    },
    /// Server `Identified` (op 2) confirming handshake completion.
    Identified {
        /// Negotiated RPC version.
        negotiated_rpc_version: u64,
    },
    /// Server `Event` (op 5).
    Event {
        /// Event type name (e.g. `CurrentProgramSceneChanged`).
        event_type: String,
        /// Event data JSON object.
        event_data: Value,
    },
    /// Server `RequestResponse` (op 7).
    RequestResponse {
        /// Original request type.
        request_type: String,
        /// Echoed request ID.
        request_id: String,
        /// `true` if OBS executed the request successfully.
        ok: bool,
        /// Numeric OBS status code.
        code: u64,
        /// Optional error comment.
        comment: String,
        /// Response data payload.
        response_data: Value,
    },
    /// Any other valid opcode ignored by this client.
    Other(u64),
}

/// Parses a raw JSON text frame from `obs-websocket` v5.
pub fn parse_inbound_message(raw: &str) -> ObsResult<ObsInboundMessage> {
    let root: Value = serde_json::from_str(raw)
        .map_err(|err| ObsError::Protocol(format!("invalid JSON frame: {err}")))?;
    let op = root
        .get("op")
        .and_then(Value::as_u64)
        .ok_or_else(|| ObsError::Protocol("missing numeric 'op' field".to_owned()))?;
    let d = root.get("d").cloned().unwrap_or(Value::Null);

    match op {
        OP_HELLO => {
            let rpc_version = d.get("rpcVersion").and_then(Value::as_u64).unwrap_or(1);
            let auth_challenge = d.get("authentication").and_then(|auth| {
                let challenge = auth.get("challenge")?.as_str()?.to_owned();
                let salt = auth.get("salt")?.as_str()?.to_owned();
                Some((challenge, salt))
            });
            Ok(ObsInboundMessage::Hello {
                rpc_version,
                auth_challenge,
            })
        }
        OP_IDENTIFIED => {
            let negotiated_rpc_version = d
                .get("negotiatedRpcVersion")
                .and_then(Value::as_u64)
                .unwrap_or(1);
            Ok(ObsInboundMessage::Identified {
                negotiated_rpc_version,
            })
        }
        OP_EVENT => {
            let event_type = d
                .get("eventType")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let event_data = d.get("eventData").cloned().unwrap_or(Value::Null);
            Ok(ObsInboundMessage::Event {
                event_type,
                event_data,
            })
        }
        OP_REQUEST_RESPONSE => {
            let request_type = d
                .get("requestType")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let request_id = d
                .get("requestId")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let status = d.get("requestStatus");
            let ok = status
                .and_then(|s| s.get("result"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let code = status
                .and_then(|s| s.get("code"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let comment = status
                .and_then(|s| s.get("comment"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let response_data = d.get("responseData").cloned().unwrap_or(Value::Null);
            Ok(ObsInboundMessage::RequestResponse {
                request_type,
                request_id,
                ok,
                code,
                comment,
                response_data,
            })
        }
        other => Ok(ObsInboundMessage::Other(other)),
    }
}

/// Computes live stream output bitrate (kbps) from consecutive `GetStreamStatus` samples.
#[derive(Debug, Default, Clone)]
pub struct BitrateCalculator {
    prev_bytes: Option<u64>,
    prev_duration_ms: Option<u64>,
}

impl BitrateCalculator {
    /// Resets delta tracking (for example, when streaming stops or reconnects).
    pub fn reset(&mut self) {
        self.prev_bytes = None;
        self.prev_duration_ms = None;
    }

    /// Updates with the latest `(output_bytes, output_duration_ms)` sample and returns
    /// instantaneous output bitrate in kbps.
    pub fn update(&mut self, output_bytes: u64, output_duration_ms: u64) -> f64 {
        let kbps = match (self.prev_bytes, self.prev_duration_ms) {
            (Some(pb), Some(pd)) if output_bytes >= pb && output_duration_ms > pd => {
                let delta_bytes = (output_bytes - pb) as f64;
                let delta_sec = (output_duration_ms - pd) as f64 / 1000.0;
                (delta_bytes * 8.0) / (delta_sec * 1000.0)
            }
            _ => 0.0,
        };
        self.prev_bytes = Some(output_bytes);
        self.prev_duration_ms = Some(output_duration_ms);
        kbps
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn obs_v5_auth_response_matches_reference_vector() {
        // Known obs-websocket v5 protocol specification example vector:
        // password = "supersecretpassword", salt = "lM1GncleQOaCu9lT1yeUZhFYnqhsLLP1G5lAGo3ixaI=",
        // challenge = "+IxH4CnCiqpX1rM9scsNynZzbOe4KhDeYcTNS3PDaeY="
        let auth = compute_auth_response(
            "supersecretpassword",
            "lM1GncleQOaCu9lT1yeUZhFYnqhsLLP1G5lAGo3ixaI=",
            "+IxH4CnCiqpX1rM9scsNynZzbOe4KhDeYcTNS3PDaeY=",
        );
        assert_eq!(auth, "1Ct943GAT+6YQUUX47Ia/ncufilbe6+oD6lY+5kaCu4=");
    }

    #[test]
    fn bitrate_calculator_computes_kbps_from_deltas() {
        let mut calc = BitrateCalculator::default();
        assert_eq!(calc.update(1_000_000, 1_000), 0.0);
        // +750_000 bytes in 1_000 ms = 6_000_000 bits/s = 6000 kbps
        let kbps = calc.update(1_750_000, 2_000);
        assert!((kbps - 6_000.0).abs() < 0.01);
    }
}
