//! End-to-end test for the multiplexer against RoveControl messages.
//!
//! Each sender emits a fully-populated payload where **every field** derives
//! deterministically from its priority number. This means:
//!   - Packets from prio=1 and prio=2 differ in every field, not just a marker.
//!   - The decoder reconstructs the expected payload from any candidate
//!     priority and checks all fields match. If the multiplexer ever forwarded
//!     mixed bytes, a partial packet, or a packet from the wrong input, the
//!     decoder would reject it.
//!
//! Run with: `cargo run --bin test_rove_control`

use std::env;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use prost::Message;

use udp_multiplexer::proto::telemetry::{
    Flippers, Gripper, Orientation, Ovis, RoveControl, Tracks, Vector3,
};
use udp_multiplexer::test_support::run_suite;

fn now_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_micros() as u64
}

/// Derive a realistic-looking float value from the priority and a field index.
/// The formula is deterministic and distinct per priority, so every field
/// becomes a per-input signature.
fn field(priority: u16, field_id: u16) -> f32 {
    // Keep numbers in plausible ranges while making them unique per priority.
    // priority=1, field_id=0 -> 0.10; priority=2, field_id=0 -> 0.20, etc.
    // The 0.001 * field_id spread ensures every field is different from the others.
    0.1 * priority as f32 + 0.001 * field_id as f32
}

fn vec3(priority: u16, base: u16) -> Vector3 {
    Vector3 {
        x: field(priority, base),
        y: field(priority, base + 1),
        z: field(priority, base + 2),
    }
}

/// Build the full expected payload for a given priority.
/// Both the sender and the verifier call this — the decoder rebuilds the
/// expected struct for each candidate priority and compares.
fn build_expected(priority: u16) -> RoveControl {
    let p = priority as i32;
    RoveControl {
        tracks: Some(Tracks {
            left_vel: field(priority, 0),
            right_vel: field(priority, 1),
        }),
        // Flippers are sint32 step directions; vary by priority so each
        // sender produces a distinct payload.
        flippers: Some(Flippers {
            fl: p,
            fr: -p,
            rl: p + 1,
            rr: -(p + 1),
        }),
        // Ovis is a 6-DOF twist: orientation (yaw/pitch/roll) + position (xyz).
        ovis: Some(Ovis {
            orientation: Some(Orientation {
                yaw: field(priority, 10),
                pitch: field(priority, 11),
                roll: field(priority, 12),
            }),
            position: Some(vec3(priority, 20)),
        }),
        gripper: Some(Gripper {
            position: 10 * priority as u32,
        }),
        // timestamp_us is the one field that legitimately varies per packet
        timestamp_us: 0,
    }
}

fn build_packet_for(priority: u16) -> Vec<u8> {
    let mut msg = build_expected(priority);
    msg.timestamp_us = now_us();
    msg.encode_to_vec()
}

/// Decode a packet and figure out which priority sent it by reconstructing
/// the expected payload for each candidate and checking all fields match
/// except timestamp_us.
///
/// Returns None if the packet doesn't match any known sender — meaning the
/// bytes were corrupted, truncated, or came from an unexpected source.
fn identify_sender(bytes: &[u8]) -> Option<u16> {
    let received = RoveControl::decode(bytes).ok()?;

    // Try each candidate priority. The test only uses 1 and 2, but the loop
    // trivially extends if you add more inputs to the config.
    for candidate in 1..=20u16 {
        let mut expected = build_expected(candidate);
        expected.timestamp_us = received.timestamp_us;
        if expected == received {
            return Some(candidate);
        }
    }
    None
}

fn main() {
    let config_path = env::args()
        .nth(1)
        .unwrap_or_else(|| "test_rove_control.toml".to_string());

    let build_packet = Arc::new(|priority: u16, _left: f32, _right: f32| -> Vec<u8> {
        build_packet_for(priority)
    });

    let decode_priority = Arc::new(|bytes: &[u8]| -> Option<u16> { identify_sender(bytes) });

    let code = run_suite(
        "RoveControl",
        &config_path,
        build_packet,
        decode_priority,
    );
    std::process::exit(code);
}