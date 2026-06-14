use prost::Message;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::proto::telemetry::{CameraSwitch, Mission, RoveControl, RoveTelemetry};

pub type Validator = fn(&[u8]) -> Option<u64>;

pub fn registry() -> HashMap<&'static str, Validator> {
    let mut m: HashMap<&'static str, Validator> = HashMap::new();
    m.insert("RoveControl.proto", validate_rove_control);
    m.insert("RoveTelemetry.proto", validate_rove_telemetry);
    m.insert("Mission.proto", validate_mission);
    m.insert("CameraSwitch.proto", validate_camera_switch);
    m
}

fn validate_rove_control(bytes: &[u8]) -> Option<u64> {
    RoveControl::decode(bytes).ok().map(|m| m.timestamp_us)
}

fn validate_rove_telemetry(bytes: &[u8]) -> Option<u64> {
    RoveTelemetry::decode(bytes).ok().map(|m| m.timestamp_us)
}

// Mission has no timestamp field — it's a one-shot command, not a stream.
// The selector needs a strictly-increasing per-input timestamp, so we stamp
// arrival time. The static counter guards against two arrivals within the
// same microsecond from racing past the "newer than last" check in `ingest`.
fn validate_mission(bytes: &[u8]) -> Option<u64> {
    Mission::decode(bytes).ok().map(|_| arrival_us())
}

fn validate_camera_switch(bytes: &[u8]) -> Option<u64> {
    CameraSwitch::decode(bytes).ok().map(|m| m.timestamp_us)
}

fn arrival_us() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0);
    loop {
        let prev = LAST.load(Ordering::Relaxed);
        let next = if now > prev { now } else { prev + 1 };
        if LAST
            .compare_exchange(prev, next, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            return next;
        }
    }
}
