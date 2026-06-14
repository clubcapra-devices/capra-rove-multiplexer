//! End-to-end HTTP test for the multiplexer against Mission messages.
//!
//! Each priority builds a deterministic Mission payload; the stub backend
//! echoes a MissionResult whose `detail` field encodes the priority that
//! built the request. The suite asserts priority-wins, junk-rejection, and
//! staleness-failover semantics — same shape as the UDP suites, but with
//! HTTP status codes (200 / 400 / 409) as the verdicts.
//!
//! Run with: `cargo run --bin test_mission_http`

use std::env;
use std::sync::Arc;

use prost::Message;

use udp_multiplexer::proto::telemetry::mission_result::Status as MrStatus;
use udp_multiplexer::proto::telemetry::{Mission, MissionResult};
use udp_multiplexer::test_support::run_suite_http;

fn build_mission(priority: u16) -> Mission {
    Mission {
        schema_version: 100 + priority as u32,
        firmware_hash: format!("hash-{}", priority),
        name: format!("mission-p{}", priority),
        variables: vec![],
        sequence: vec![],
    }
}

fn build_request_bytes(priority: u16) -> Vec<u8> {
    build_mission(priority).encode_to_vec()
}

fn build_response_bytes(priority: u16) -> Vec<u8> {
    MissionResult {
        status: MrStatus::Accepted as i32,
        detail: format!("p{}", priority),
        rejected_step: 0,
    }
    .encode_to_vec()
}

fn decode_response_priority(bytes: &[u8]) -> Option<u16> {
    let r = MissionResult::decode(bytes).ok()?;
    if r.status != MrStatus::Accepted as i32 {
        return None;
    }
    let n: u16 = r.detail.strip_prefix('p')?.parse().ok()?;
    Some(n)
}

fn main() {
    let config_path = env::args()
        .nth(1)
        .unwrap_or_else(|| "test_mission_http.toml".to_string());

    let code = run_suite_http(
        "Mission",
        &config_path,
        Arc::new(build_request_bytes),
        Arc::new(build_response_bytes),
        Arc::new(decode_response_priority),
    );
    std::process::exit(code);
}
