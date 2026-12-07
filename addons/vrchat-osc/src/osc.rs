//! Minimal, zero-dependency pure-Rust OSC 1.0 UDP packet encoder and sender
//! for VRChat `/avatar/parameters/*` and `/chatbox/input`.

use std::net::SocketAddr;
use tokio::net::UdpSocket;

/// Maximum UTF-8 characters VRChat accepts in `/chatbox/input`.
pub const VRCHAT_CHATBOX_MAX_CHARS: usize = 144;

/// Supported OSC 1.0 argument types for VRChat avatar parameters and chatbox.
#[derive(Debug, Clone, PartialEq)]
pub enum OscArg {
    /// 32-bit big-endian signed integer (`i`).
    Int(i32),
    /// 32-bit big-endian IEEE 754 float (`f`).
    Float(f32),
    /// 4-byte padded NUL-terminated UTF-8 string (`s`).
    String(String),
    /// Boolean true (`T`, zero payload bytes).
    Bool(bool),
}

/// Encodes a single OSC 1.0 message into big-endian 4-byte aligned bytes.
#[must_use]
pub fn encode_osc_message(address: &str, args: &[OscArg]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(64);
    write_osc_string(&mut buf, address);

    let mut type_tags = String::with_capacity(1 + args.len());
    type_tags.push(',');
    for arg in args {
        match arg {
            OscArg::Int(_) => type_tags.push('i'),
            OscArg::Float(_) => type_tags.push('f'),
            OscArg::String(_) => type_tags.push('s'),
            OscArg::Bool(true) => type_tags.push('T'),
            OscArg::Bool(false) => type_tags.push('F'),
        }
    }
    write_osc_string(&mut buf, &type_tags);

    for arg in args {
        match arg {
            OscArg::Int(v) => buf.extend_from_slice(&v.to_be_bytes()),
            OscArg::Float(v) => buf.extend_from_slice(&v.to_be_bytes()),
            OscArg::String(s) => write_osc_string(&mut buf, s),
            OscArg::Bool(_) => {}
        }
    }

    buf
}

fn write_osc_string(buf: &mut Vec<u8>, s: &str) {
    // Strip embedded NULs to preserve OSC framing integrity.
    for &b in s.as_bytes() {
        if b != 0 {
            buf.push(b);
        }
    }
    buf.push(0);
    while !buf.len().is_multiple_of(4) {
        buf.push(0);
    }
}

/// Builds a VRChat `/avatar/parameters/<sanitized_name>` OSC packet.
#[must_use]
pub fn encode_avatar_param(param_name: &str, value: OscArg) -> Vec<u8> {
    let clean: String = param_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-' || *c == '/')
        .collect();
    let trimmed = clean.trim_start_matches('/');
    let address = format!("/avatar/parameters/{trimmed}");
    encode_osc_message(&address, &[value])
}

/// Builds a VRChat `/chatbox/input` OSC packet (`[text, send_immediately=true, sfx=true]`).
#[must_use]
pub fn encode_chatbox_input(text: &str, immediate: bool, notify_sfx: bool) -> Vec<u8> {
    let truncated: String = text.chars().take(VRCHAT_CHATBOX_MAX_CHARS).collect();
    encode_osc_message(
        "/chatbox/input",
        &[
            OscArg::String(truncated),
            OscArg::Bool(immediate),
            OscArg::Bool(notify_sfx),
        ],
    )
}

/// Sends raw OSC UDP bytes to `target_addr` via `socket`.
pub async fn send_osc_udp(
    socket: &UdpSocket,
    target_addr: SocketAddr,
    packet: &[u8],
) -> std::io::Result<usize> {
    socket.send_to(packet, target_addr).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_bool_avatar_parameter_with_four_byte_alignment() {
        let pkt = encode_avatar_param("GiftSparkle", OscArg::Bool(true));
        assert_eq!(pkt.len() % 4, 0);
        assert!(pkt.starts_with(b"/avatar/parameters/GiftSparkle\0\0"));
        assert!(pkt.ends_with(b",T\0\0"));
    }

    #[test]
    fn encodes_int_and_float_big_endian() {
        let pkt = encode_osc_message("/test", &[OscArg::Int(42), OscArg::Float(1.5)]);
        assert_eq!(pkt.len() % 4, 0);
        assert_eq!(&pkt[0..8], b"/test\0\0\0");
        assert_eq!(&pkt[8..12], b",if\0");
        assert_eq!(&pkt[12..16], &42_i32.to_be_bytes());
        assert_eq!(&pkt[16..20], &1.5_f32.to_be_bytes());
    }

    #[test]
    fn chatbox_truncates_to_vrchat_limit() {
        let long = "a".repeat(300);
        let pkt = encode_chatbox_input(&long, true, true);
        assert_eq!(pkt.len() % 4, 0);
        assert!(pkt.starts_with(b"/chatbox/input\0\0,sTT\0\0\0\0"));
        // 144 'a' bytes + 1 NUL + 3 pad = 148 bytes
        assert_eq!(pkt.len(), 16 + 8 + 148);
    }

    #[tokio::test]
    async fn sends_osc_packet_over_loopback_udp() {
        let receiver = UdpSocket::bind("127.0.0.1:0")
            .await
            .expect("bind receiver");
        let dest = receiver.local_addr().expect("local addr");
        let sender = UdpSocket::bind("127.0.0.1:0").await.expect("bind sender");

        let pkt = encode_avatar_param("GiftRose", OscArg::Bool(true));
        send_osc_udp(&sender, dest, &pkt)
            .await
            .expect("send udp");

        let mut buf = [0u8; 256];
        let (len, _) = receiver.recv_from(&mut buf).await.expect("recv udp");
        assert_eq!(&buf[..len], pkt.as_slice());
    }
}
