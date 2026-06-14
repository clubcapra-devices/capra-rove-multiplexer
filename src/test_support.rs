//! Shared end-to-end scenario runners used by the per-proto test binaries.
//!
//! Two flavors:
//!   - `run_suite`  — UDP transport, continuous emission, priority/junk/staleness.
//!   - `run_suite_http` — HTTP transport, request/response, priority/junk/staleness.
//!
//! Each per-proto binary supplies small closures that build a wire payload and
//! decode it back to a "sender identity" (priority). The scenarios are
//! identical regardless of proto — any proto routed through the multiplexer
//! should produce the same verdicts.

use std::collections::VecDeque;
use std::io::Read;
use std::net::{SocketAddr, TcpListener, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::helpers::app_config::AppConfig;
use crate::models::input::Input;
use crate::models::output::Output;
use crate::run_multiplexer;

pub type PacketBuilder = Arc<dyn Fn(u16, f32, f32) -> Vec<u8> + Send + Sync + 'static>;
pub type PriorityDecoder = Arc<dyn Fn(&[u8]) -> Option<u16> + Send + Sync + 'static>;

#[derive(Clone)]
struct Received {
    priority: Option<u16>,
    at: Instant,
    decoded_ok: bool,
}

#[derive(Debug, Default)]
pub struct Counts {
    pub prio1: u64,
    pub prio2: u64,
    pub other: u64,
    pub bad: u64,
}

fn pf(b: bool) -> &'static str {
    if b {
        "PASS"
    } else {
        "FAIL"
    }
}

// ===========================================================================
// UDP suite (unchanged in semantics; updated to read app.layers[0])
// ===========================================================================

/// Run the three-scenario UDP suite against `config_path`. Expects exactly one
/// layer in the config (the test TOMLs omit `layer` → "default").
pub fn run_suite(
    suite_name: &str,
    config_path: &str,
    build_packet: PacketBuilder,
    decode_priority: PriorityDecoder,
) -> i32 {
    let app = match AppConfig::new(config_path) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("failed to load '{}': {}", config_path, e);
            return 2;
        }
    };

    if app.layers.len() != 1 {
        eprintln!(
            "'{}' must declare exactly one layer for the UDP suite (found {})",
            config_path,
            app.layers.len()
        );
        return 2;
    }
    let layer = &app.layers[0];

    let mut input_entries: Vec<(String, u16)> = Vec::new();
    for i in &layer.inputs {
        match i {
            Input::Udp { socket, priority, .. } => {
                input_entries.push((socket.local_addr().unwrap().to_string(), *priority));
            }
            Input::Http { .. } => {
                eprintln!("'{}': run_suite is UDP-only; saw an HTTP input", config_path);
                return 2;
            }
        }
    }
    let mut output_addrs: Vec<String> = Vec::new();
    for o in &layer.outputs {
        match o {
            Output::Udp { socket, .. } => {
                output_addrs.push(socket.peer_addr().unwrap().to_string());
            }
            Output::Http { .. } => {
                eprintln!("'{}': run_suite is UDP-only; saw an HTTP output", config_path);
                return 2;
            }
        }
    }
    let emit_interval = layer.emit_interval;
    let staleness = layer.staleness;

    let has_prio = |p: u16| input_entries.iter().any(|(_, pr)| *pr == p);
    if !has_prio(1) || !has_prio(2) {
        eprintln!("'{}' requires inputs with priority 1 and 2", config_path);
        return 2;
    }
    if output_addrs.is_empty() {
        eprintln!("'{}' requires at least one output", config_path);
        return 2;
    }

    let stop = Arc::new(AtomicBool::new(false));
    let mut listener_handles = Vec::new();
    let mut logs = Vec::new();
    for addr in &output_addrs {
        let (h, log) = spawn_output_listener(addr, Arc::clone(&stop), Arc::clone(&decode_priority));
        listener_handles.push(h);
        logs.push(log);
    }

    let mux_handle = thread::spawn(move || run_multiplexer(app));
    thread::sleep(Duration::from_millis(200));

    println!("=== {} ===", suite_name);
    println!("config: {}", config_path);
    println!(
        "emit_interval={:?} staleness={:?} inputs={} outputs={}",
        emit_interval,
        staleness,
        input_entries.len(),
        output_addrs.len()
    );

    let addr_of = |want: u16| -> String {
        input_entries
            .iter()
            .find(|(_, p)| *p == want)
            .map(|(a, _)| a.clone())
            .unwrap()
    };

    // --- Scenario A: priority wins ---
    println!("\n[A] priority: prio=1 & prio=2 stream; outputs must see only prio=1");
    let a_start = Instant::now();
    let a_duration = Duration::from_millis(1500);
    let s1 = spawn_sender(
        addr_of(1), 1, 50.0, a_duration, Arc::clone(&stop), false,
        Arc::clone(&build_packet),
    );
    let s2 = spawn_sender(
        addr_of(2), 2, 50.0, a_duration, Arc::clone(&stop), false,
        Arc::clone(&build_packet),
    );
    s1.join().unwrap();
    s2.join().unwrap();
    thread::sleep(Duration::from_millis(100));
    let a_counts = tally(&logs, a_start, Instant::now());
    let a_per = tally_per_log(&logs, a_start, Instant::now());
    // Every output must see prio=1 (fan-out actually reaches all sinks) and
    // none may see prio=2 (priority logic still holds per-output).
    let pass_priority = a_per.iter().all(|c| c.prio1 > 0 && c.prio2 == 0);
    println!("  total={:?} per-output={:?}  [{}]", a_counts, a_per, pf(pass_priority));
    thread::sleep(staleness + Duration::from_millis(100));

    // --- Scenario B: junk dropped ---
    println!("\n[B] junk: 1-in-5 garbage in prio=1 stream; outputs must see 0 decode failures");
    let b_start = Instant::now();
    let sb = spawn_sender(
        addr_of(1), 1, 50.0, Duration::from_millis(1500), Arc::clone(&stop), true,
        Arc::clone(&build_packet),
    );
    sb.join().unwrap();
    thread::sleep(Duration::from_millis(100));
    let b_counts = tally(&logs, b_start, Instant::now());
    let b_per = tally_per_log(&logs, b_start, Instant::now());
    let pass_junk = b_per.iter().all(|c| c.bad == 0 && c.prio1 > 0);
    println!("  total={:?} per-output={:?}  [{}]", b_counts, b_per, pf(pass_junk));
    thread::sleep(staleness + Duration::from_millis(100));

    // --- Scenario C: staleness failover ---
    println!("\n[C] staleness: prio=1 stops mid-run; prio=2 must take over after staleness");
    let c_start = Instant::now();
    let prio1_window = Duration::from_millis(800);
    let total_c = prio1_window + staleness + Duration::from_millis(700);
    let sc1 = spawn_sender(
        addr_of(1), 1, 50.0, prio1_window, Arc::clone(&stop), false,
        Arc::clone(&build_packet),
    );
    let sc2 = spawn_sender(
        addr_of(2), 2, 50.0, total_c, Arc::clone(&stop), false,
        Arc::clone(&build_packet),
    );
    let prio1_end = c_start + prio1_window;
    sc1.join().unwrap();
    sc2.join().unwrap();
    thread::sleep(Duration::from_millis(100));
    let c_early = tally(&logs, c_start, prio1_end);
    let c_late = tally(
        &logs,
        prio1_end + staleness + Duration::from_millis(150),
        Instant::now(),
    );
    let c_early_per = tally_per_log(&logs, c_start, prio1_end);
    let c_late_per = tally_per_log(
        &logs,
        prio1_end + staleness + Duration::from_millis(150),
        Instant::now(),
    );
    // Same per-output guarantees in both windows.
    let pass_staleness = c_early_per.iter().all(|c| c.prio1 > 0 && c.prio2 == 0)
        && c_late_per.iter().all(|c| c.prio2 > 0 && c.prio1 == 0);
    println!("  early: total={:?} per-output={:?}", c_early, c_early_per);
    println!("  late : total={:?} per-output={:?}  [{}]", c_late, c_late_per, pf(pass_staleness));

    stop.store(true, Ordering::Relaxed);
    let _ = mux_handle;
    for h in listener_handles {
        let _ = h.join();
    }

    println!("\n=== verdict [{}] ===", suite_name);
    println!("  priority  : {}", pf(pass_priority));
    println!("  junk      : {}", pf(pass_junk));
    println!("  staleness : {}", pf(pass_staleness));
    let ok = pass_priority && pass_junk && pass_staleness;
    println!("\n{}\n", if ok { "OK" } else { "FAIL" });
    if ok {
        0
    } else {
        1
    }
}

fn spawn_output_listener(
    addr: &str,
    stop: Arc<AtomicBool>,
    decode_priority: PriorityDecoder,
) -> (thread::JoinHandle<()>, Arc<Mutex<VecDeque<Received>>>) {
    let sock = UdpSocket::bind(addr)
        .unwrap_or_else(|e| panic!("test listener bind {} failed: {}", addr, e));
    sock.set_read_timeout(Some(Duration::from_millis(100))).ok();

    let log: Arc<Mutex<VecDeque<Received>>> = Arc::new(Mutex::new(VecDeque::new()));
    let log_w = Arc::clone(&log);

    let h = thread::spawn(move || {
        let mut buf = [0u8; 65_535];
        while !stop.load(Ordering::Relaxed) {
            match sock.recv_from(&mut buf) {
                Ok((len, _)) => {
                    let entry = match decode_priority(&buf[..len]) {
                        Some(p) => Received {
                            priority: Some(p),
                            at: Instant::now(),
                            decoded_ok: true,
                        },
                        None => Received {
                            priority: None,
                            at: Instant::now(),
                            decoded_ok: false,
                        },
                    };
                    log_w.lock().unwrap().push_back(entry);
                }
                Err(_) => {}
            }
        }
    });
    (h, log)
}

fn spawn_sender(
    addr: String,
    priority: u16,
    rate_hz: f64,
    dur: Duration,
    stop: Arc<AtomicBool>,
    mix_junk: bool,
    build_packet: PacketBuilder,
) -> thread::JoinHandle<()> {
    let deadline = Instant::now() + dur;
    thread::spawn(move || {
        let sock = UdpSocket::bind("0.0.0.0:0").expect("sender bind");
        sock.connect(&addr).expect("sender connect");
        let left = priority as f32 * 0.1;
        let right = -(priority as f32) * 0.1;
        let period = Duration::from_secs_f64(1.0 / rate_hz);

        let mut i: u64 = 0;
        let mut next = Instant::now();
        while !stop.load(Ordering::Relaxed) && Instant::now() < deadline {
            let payload = if mix_junk && i % 5 == 0 {
                b"GARBAGE_BYTES_NOT_A_VALID_PROTO_MESSAGE".to_vec()
            } else {
                build_packet(priority, left, right)
            };
            let _ = sock.send(&payload);
            i += 1;
            next += period;
            let now = Instant::now();
            if next > now {
                thread::sleep(next - now);
            } else {
                next = now;
            }
        }
    })
}

fn tally(logs: &[Arc<Mutex<VecDeque<Received>>>], from: Instant, to: Instant) -> Counts {
    let mut total = Counts::default();
    for c in tally_per_log(logs, from, to) {
        total.prio1 += c.prio1;
        total.prio2 += c.prio2;
        total.other += c.other;
        total.bad += c.bad;
    }
    total
}

fn tally_per_log(
    logs: &[Arc<Mutex<VecDeque<Received>>>],
    from: Instant,
    to: Instant,
) -> Vec<Counts> {
    let mut out = Vec::with_capacity(logs.len());
    for log in logs {
        let log = log.lock().unwrap();
        let mut c = Counts::default();
        for e in log.iter() {
            if e.at < from || e.at > to {
                continue;
            }
            if !e.decoded_ok {
                c.bad += 1;
                continue;
            }
            match e.priority {
                Some(1) => c.prio1 += 1,
                Some(2) => c.prio2 += 1,
                _ => c.other += 1,
            }
        }
        out.push(c);
    }
    out
}

pub fn priority_from_left(left: f32) -> Option<u16> {
    let n = (left * 10.0).round();
    if (1.0..=20.0).contains(&n) && (n - (left * 10.0)).abs() < 0.01 {
        Some(n as u16)
    } else {
        None
    }
}

// ===========================================================================
// HTTP suite — request/response, priority/junk/staleness over POST
// ===========================================================================

/// A POST response made by a test client.
#[derive(Debug, Clone)]
pub struct HttpVerdict {
    pub status: u16,
    pub body: Vec<u8>,
    pub at: Instant,
}

/// Closures the HTTP suite needs from the per-proto binary:
///   - `build_request(priority)` — encoded request body
///   - `build_response(priority)` — encoded response body the stub backend echoes
///   - `decode_response_priority(&[u8])` — verify the response is the right shape;
///     return the priority the response was built for, or None if decode fails
pub type RequestBuilder = Arc<dyn Fn(u16) -> Vec<u8> + Send + Sync + 'static>;
pub type ResponseBuilder = Arc<dyn Fn(u16) -> Vec<u8> + Send + Sync + 'static>;
pub type ResponseDecoder = Arc<dyn Fn(&[u8]) -> Option<u16> + Send + Sync + 'static>;

const APP_OCTET: &str = "application/x-protobuf";

/// Run the three-scenario HTTP suite. The config must have exactly one layer
/// with HTTP inputs for priority 1 and 2 and exactly one HTTP output. The
/// suite spins up a stub backend on the configured HTTP output URL.
pub fn run_suite_http(
    suite_name: &str,
    config_path: &str,
    build_request: RequestBuilder,
    build_response: ResponseBuilder,
    decode_response_priority: ResponseDecoder,
) -> i32 {
    let app = match AppConfig::new(config_path) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("failed to load '{}': {}", config_path, e);
            return 2;
        }
    };

    if app.layers.len() != 1 {
        eprintln!(
            "'{}' must declare exactly one layer for the HTTP suite (found {})",
            config_path,
            app.layers.len()
        );
        return 2;
    }
    let layer = &app.layers[0];

    // Collect HTTP input endpoints (url to POST against).
    let mut input_urls: Vec<(String, u16)> = Vec::new();
    for i in &layer.inputs {
        match i {
            Input::Http { bind, path, priority, .. } => {
                input_urls.push((format!("http://{}{}", bind, path), *priority));
            }
            Input::Udp { .. } => {
                eprintln!("'{}': run_suite_http is HTTP-only; saw a UDP input", config_path);
                return 2;
            }
        }
    }

    // The stub backend listens at the HTTP output URL. Find it.
    let mut backend_url: Option<String> = None;
    for o in &layer.outputs {
        match o {
            Output::Http { url, .. } => {
                if backend_url.is_some() {
                    eprintln!("'{}': more than one HTTP output not allowed", config_path);
                    return 2;
                }
                backend_url = Some(url.clone());
            }
            Output::Udp { .. } => {
                eprintln!("'{}': run_suite_http does not exercise UDP outputs", config_path);
                return 2;
            }
        }
    }
    let backend_url = match backend_url {
        Some(u) => u,
        None => {
            eprintln!("'{}': run_suite_http requires one HTTP output", config_path);
            return 2;
        }
    };
    let (backend_bind, backend_path) = match parse_url(&backend_url) {
        Some(p) => p,
        None => {
            eprintln!("could not parse backend url '{}'", backend_url);
            return 2;
        }
    };

    let staleness = layer.staleness;
    let has_prio = |p: u16| input_urls.iter().any(|(_, pr)| *pr == p);
    if !has_prio(1) || !has_prio(2) {
        eprintln!("'{}' requires HTTP inputs with priority 1 and 2", config_path);
        return 2;
    }

    let url_of = |want: u16| -> String {
        input_urls
            .iter()
            .find(|(_, p)| *p == want)
            .map(|(u, _)| u.clone())
            .unwrap()
    };

    // Stub backend: receives whatever the multiplexer forwards; replies with
    // build_response(priority_decoded_from_request). The test that calls in
    // gets that response back through the multiplexer.
    //
    // To know what priority the *request* carried, the backend has to decode
    // it the same way the input endpoint priority is encoded — we use the
    // same closure shape: build_response takes a priority. The backend
    // reconstructs the request via the build_request shape and identifies
    // the sender by trial.
    let backend_received = Arc::new(AtomicU64::new(0));
    let backend_stop = Arc::new(AtomicBool::new(false));
    let backend_handle = spawn_stub_backend(
        backend_bind,
        backend_path,
        Arc::clone(&build_response),
        Arc::clone(&build_request),
        Arc::clone(&backend_received),
        Arc::clone(&backend_stop),
    );

    let mux_handle = thread::spawn(move || run_multiplexer(app));
    thread::sleep(Duration::from_millis(300));

    println!("=== {} (HTTP) ===", suite_name);
    println!("config: {}", config_path);
    println!(
        "staleness={:?} inputs={} backend={}",
        staleness,
        input_urls.len(),
        backend_url
    );

    // ---- Scenario A: priority ----
    // Two clients POST concurrently; prio=1 must get a 200 with a valid
    // MissionResult; prio=2 must get a 409 (preempted).
    println!("\n[A] priority: prio=1 & prio=2 POST concurrently; prio=2 must get 409, prio=1 must get 200");
    let stop = Arc::new(AtomicBool::new(false));
    let a_p1 = spawn_http_sender(
        url_of(1), 1, 20.0, Duration::from_millis(1200),
        Arc::clone(&stop), false, Arc::clone(&build_request),
    );
    // Give prio=1 a small head start so it establishes "fresh winner" state
    // before prio=2's first POST arrives. Without this, the very first prio=2
    // POST naturally wins (nothing else is fresh) and the test sees 1 false-
    // positive 200 even though the priority logic is correct.
    thread::sleep(Duration::from_millis(80));
    let a_p2 = spawn_http_sender(
        url_of(2), 2, 20.0, Duration::from_millis(1120),
        Arc::clone(&stop), false, Arc::clone(&build_request),
    );
    let a_p1_results = a_p1.join().unwrap();
    let a_p2_results = a_p2.join().unwrap();
    let pass_priority = {
        let p1_ok = a_p1_results.iter().any(|r| r.status == 200);
        let p1_decoded_ok = a_p1_results
            .iter()
            .filter(|r| r.status == 200)
            .all(|r| decode_response_priority(&r.body) == Some(1));
        let p2_all_preempted = !a_p2_results.is_empty()
            && a_p2_results.iter().all(|r| r.status == 409);
        p1_ok && p1_decoded_ok && p2_all_preempted
    };
    println!(
        "  prio1 results: {} (200s: {}); prio2 results: {} (409s: {})  [{}]",
        a_p1_results.len(),
        a_p1_results.iter().filter(|r| r.status == 200).count(),
        a_p2_results.len(),
        a_p2_results.iter().filter(|r| r.status == 409).count(),
        pf(pass_priority)
    );

    thread::sleep(staleness + Duration::from_millis(100));

    // ---- Scenario B: junk ----
    // prio=1 client mixes garbage bodies. Multiplexer must 400 those and the
    // backend must never see them. Good ones still return 200.
    println!("\n[B] junk: prio=1 mixes garbage; junk POSTs get 400, good POSTs get 200, backend never sees garbage");
    let backend_before_b = backend_received.load(Ordering::Relaxed);
    let b = spawn_http_sender(
        url_of(1), 1, 20.0, Duration::from_millis(1200),
        Arc::clone(&stop), true, Arc::clone(&build_request),
    );
    let b_results = b.join().unwrap();
    let backend_after_b = backend_received.load(Ordering::Relaxed);
    let b_total = b_results.len();
    let b_400 = b_results.iter().filter(|r| r.status == 400).count();
    let b_200 = b_results.iter().filter(|r| r.status == 200).count();
    // Roughly 1-in-5 are junk; both populations must be non-zero.
    let pass_junk = b_400 > 0 && b_200 > 0 && backend_after_b - backend_before_b == b_200 as u64;
    println!(
        "  total={} 400={} 200={} backend_delta={}  [{}]",
        b_total,
        b_400,
        b_200,
        backend_after_b - backend_before_b,
        pf(pass_junk)
    );

    thread::sleep(staleness + Duration::from_millis(100));

    // ---- Scenario C: staleness ----
    // prio=1 sends a burst, stops, then prio=2 sends after staleness clears.
    // prio=2 should now win (no longer preempted) and get a 200.
    println!("\n[C] staleness: prio=1 burst then silent; prio=2 must succeed after staleness clears");
    let c_p1 = spawn_http_sender(
        url_of(1), 1, 20.0, Duration::from_millis(400),
        Arc::clone(&stop), false, Arc::clone(&build_request),
    );
    let c_p1_results = c_p1.join().unwrap();
    // Wait past staleness.
    thread::sleep(staleness + Duration::from_millis(150));
    let c_p2 = spawn_http_sender(
        url_of(2), 2, 10.0, Duration::from_millis(400),
        Arc::clone(&stop), false, Arc::clone(&build_request),
    );
    let c_p2_results = c_p2.join().unwrap();
    let pass_staleness = c_p1_results.iter().any(|r| r.status == 200)
        && !c_p2_results.is_empty()
        && c_p2_results.iter().all(|r| r.status == 200)
        && c_p2_results
            .iter()
            .all(|r| decode_response_priority(&r.body) == Some(2));
    println!(
        "  p1 200s: {} ; p2 results: {} (200s: {})  [{}]",
        c_p1_results.iter().filter(|r| r.status == 200).count(),
        c_p2_results.len(),
        c_p2_results.iter().filter(|r| r.status == 200).count(),
        pf(pass_staleness)
    );

    stop.store(true, Ordering::Relaxed);
    backend_stop.store(true, Ordering::Relaxed);
    drop(mux_handle);
    let _ = backend_handle.join();

    println!("\n=== verdict [{}] ===", suite_name);
    println!("  priority  : {}", pf(pass_priority));
    println!("  junk      : {}", pf(pass_junk));
    println!("  staleness : {}", pf(pass_staleness));
    let ok = pass_priority && pass_junk && pass_staleness;
    println!("\n{}\n", if ok { "OK" } else { "FAIL" });
    if ok {
        0
    } else {
        1
    }
}

fn parse_url(url: &str) -> Option<(SocketAddr, String)> {
    let rest = url.strip_prefix("http://")?;
    let slash = rest.find('/')?;
    let host = &rest[..slash];
    let path = &rest[slash..];
    let addr: SocketAddr = host.parse().ok()?;
    Some((addr, path.to_string()))
}

fn spawn_stub_backend(
    bind: SocketAddr,
    path: String,
    build_response: ResponseBuilder,
    build_request: RequestBuilder,
    received: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
) -> thread::JoinHandle<()> {
    // We don't reuse tiny_http here because the multiplexer pulls it in for
    // its server; reusing it would mean another runtime dep wrinkle. Hand-roll
    // a minimal HTTP/1.1 POST handler (single request per connection, no
    // keepalive) — that's all `ureq` from the multiplexer needs.
    let listener = TcpListener::bind(bind).unwrap_or_else(|e| {
        panic!("stub backend bind {} failed: {}", bind, e);
    });
    listener
        .set_nonblocking(false)
        .expect("set blocking");
    let stop_for_thread = Arc::clone(&stop);
    thread::spawn(move || {
        listener
            .set_nonblocking(true)
            .expect("set nonblocking");
        while !stop_for_thread.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _peer)) => {
                    let build_response = Arc::clone(&build_response);
                    let build_request = Arc::clone(&build_request);
                    let received = Arc::clone(&received);
                    let path = path.clone();
                    thread::spawn(move || {
                        stream.set_read_timeout(Some(Duration::from_millis(500))).ok();
                        stream.set_write_timeout(Some(Duration::from_millis(500))).ok();
                        let mut buf = Vec::with_capacity(4096);
                        let mut tmp = [0u8; 4096];
                        // Read until headers are complete.
                        let body_start;
                        let content_length;
                        loop {
                            let n = match stream.read(&mut tmp) {
                                Ok(0) => return,
                                Ok(n) => n,
                                Err(_) => return,
                            };
                            buf.extend_from_slice(&tmp[..n]);
                            if let Some(idx) = find_double_crlf(&buf) {
                                body_start = idx + 4;
                                content_length = parse_content_length(&buf[..idx]).unwrap_or(0);
                                break;
                            }
                            if buf.len() > 64 * 1024 {
                                return;
                            }
                        }
                        // Sanity-check request line: POST <path> HTTP/1.1
                        let first_line_end = buf.iter().position(|&b| b == b'\n').unwrap_or(0);
                        let first_line = String::from_utf8_lossy(&buf[..first_line_end]);
                        let expected_prefix = format!("POST {} HTTP/1.1", path);
                        if !first_line.trim_end().starts_with(&expected_prefix) {
                            let _ = write_response(&mut stream, 404, b"");
                            return;
                        }
                        // Read remaining body.
                        while buf.len() - body_start < content_length {
                            let n = match stream.read(&mut tmp) {
                                Ok(0) => break,
                                Ok(n) => n,
                                Err(_) => return,
                            };
                            buf.extend_from_slice(&tmp[..n]);
                        }
                        let body = &buf[body_start..body_start + content_length];

                        // Identify the priority that built the request.
                        let mut found: Option<u16> = None;
                        for candidate in 1..=20u16 {
                            if build_request(candidate) == body {
                                found = Some(candidate);
                                break;
                            }
                        }
                        let priority = found.unwrap_or(1);

                        let response_body = build_response(priority);
                        received.fetch_add(1, Ordering::Relaxed);
                        let _ = write_response(&mut stream, 200, &response_body);
                    });
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(20));
                }
                Err(_) => {
                    thread::sleep(Duration::from_millis(20));
                }
            }
        }
    })
}

fn find_double_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn parse_content_length(headers: &[u8]) -> Option<usize> {
    let s = std::str::from_utf8(headers).ok()?;
    for line in s.split("\r\n") {
        if let Some(rest) = line.strip_prefix("Content-Length:")
            .or_else(|| line.strip_prefix("content-length:"))
        {
            return rest.trim().parse().ok();
        }
    }
    None
}

fn write_response(
    stream: &mut std::net::TcpStream,
    status: u16,
    body: &[u8],
) -> std::io::Result<()> {
    use std::io::Write;
    let reason = match status {
        200 => "OK",
        404 => "Not Found",
        _ => "Status",
    };
    let header = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        status,
        reason,
        APP_OCTET,
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    if !body.is_empty() {
        stream.write_all(body)?;
    }
    Ok(())
}

fn spawn_http_sender(
    url: String,
    priority: u16,
    rate_hz: f64,
    dur: Duration,
    stop: Arc<AtomicBool>,
    mix_junk: bool,
    build_request: RequestBuilder,
) -> thread::JoinHandle<Vec<HttpVerdict>> {
    let deadline = Instant::now() + dur;
    thread::spawn(move || {
        let mut out: Vec<HttpVerdict> = Vec::new();
        let period = Duration::from_secs_f64(1.0 / rate_hz);
        let mut next = Instant::now();
        let mut i: u64 = 0;
        while !stop.load(Ordering::Relaxed) && Instant::now() < deadline {
            let body = if mix_junk && i % 5 == 0 {
                b"GARBAGE_BYTES_NOT_A_VALID_PROTO_MESSAGE".to_vec()
            } else {
                build_request(priority)
            };
            let verdict = match ureq::post(&url)
                .set("Content-Type", APP_OCTET)
                .timeout(Duration::from_millis(1500))
                .send_bytes(&body)
            {
                Ok(resp) => {
                    let status = resp.status();
                    let mut buf = Vec::new();
                    let _ = resp.into_reader().read_to_end(&mut buf);
                    HttpVerdict { status, body: buf, at: Instant::now() }
                }
                Err(ureq::Error::Status(code, resp)) => {
                    let mut buf = Vec::new();
                    let _ = resp.into_reader().read_to_end(&mut buf);
                    HttpVerdict { status: code, body: buf, at: Instant::now() }
                }
                Err(e) => HttpVerdict {
                    status: 0,
                    body: format!("transport: {}", e).into_bytes(),
                    at: Instant::now(),
                },
            };
            out.push(verdict);
            i += 1;
            next += period;
            let now = Instant::now();
            if next > now {
                thread::sleep(next - now);
            } else {
                next = now;
            }
        }
        out
    })
}
