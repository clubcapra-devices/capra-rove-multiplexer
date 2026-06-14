//! Core of the multiplexer, exposed as a library so both the `udp_multiplexer`
//! binary and the test binaries can drive it without duplicating logic.
//!
//! ## Layers
//! The multiplexer hosts N independent priority groups ("layers") in one
//! process. Each layer has its own inputs, outputs, selector loop, and
//! emit/staleness timing. Layers are auto-discovered from the `layer = "..."`
//! field on each input/output in the config.
//!
//! ## Transports
//! Inputs and outputs can be UDP (the original behavior) or HTTP. HTTP
//! requests carry the same raw protobuf bytes as UDP packets. An HTTP arrival
//! is evaluated against the layer's priority/staleness rules *at arrival
//! time*: if it's the current winner, the multiplexer forwards to the layer's
//! outputs and returns the layer's HTTP output backend reply (if any) to the
//! caller. If a fresher higher-priority entry preempts it, the caller gets
//! 409 Conflict immediately.

pub mod helpers {
    pub mod app_config;
    pub mod proto_registry;
}
pub mod models {
    pub mod input;
    pub mod output;
}
pub mod proto;
pub mod test_support;

use std::collections::HashMap;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use helpers::app_config::{AppConfig, LayerConfig};
use helpers::proto_registry::{registry, Validator};
use models::input::Input;
use models::output::Output;

const APP_OCTET: &str = "application/x-protobuf";

/// Verbose per-packet logging switch. Off by default (only errors/drops are
/// logged); the binary flips it on with `--debug` so every packet received and
/// forwarded is printed to the CLI. Process-global so we don't have to thread a
/// flag through every listener/selector thread.
static DEBUG: AtomicBool = AtomicBool::new(false);

/// Enable or disable verbose per-packet (RECV/FORWARD) logging.
pub fn set_debug(on: bool) {
    DEBUG.store(on, Ordering::Relaxed);
}

#[inline]
fn debug_enabled() -> bool {
    DEBUG.load(Ordering::Relaxed)
}

enum HttpReply {
    Forwarded(Vec<u8>),
    NoHttpOutput,
    Preempted,
}

struct Incoming {
    input_index: usize,
    priority: u16,
    timestamp_us: u64,
    bytes: Vec<u8>,
    reply: Option<mpsc::Sender<HttpReply>>,
}

struct LatestPacket {
    priority: u16,
    timestamp_us: u64,
    bytes: Vec<u8>,
    received_at: Instant,
}

struct HttpRoute {
    layer_tx: mpsc::Sender<Incoming>,
    input_index: usize,
    priority: u16,
    validator: Validator,
    proto_name: String,
    layer_name: String,
}

pub fn run_multiplexer(app: AppConfig) {
    if app.layers.is_empty() {
        eprintln!("No layers configured — nothing to do.");
        return;
    }

    let reg = registry();

    // Per-layer plumbing built up here, then threads spawned at the end.
    let mut layer_senders: Vec<mpsc::Sender<Incoming>> = Vec::new();
    let mut selector_handles: Vec<thread::JoinHandle<()>> = Vec::new();
    let mut udp_handles: Vec<thread::JoinHandle<()>> = Vec::new();
    // HTTP servers grouped by bind addr; each gets a routes table.
    let mut http_servers: HashMap<std::net::SocketAddr, HashMap<String, HttpRoute>> =
        HashMap::new();

    for layer in app.layers {
        let LayerConfig {
            name,
            emit_interval,
            staleness,
            inputs,
            outputs,
        } = layer;

        // Resolve validators up-front (panic early if a proto isn't registered).
        let mut validators: Vec<Validator> = Vec::with_capacity(inputs.len());
        for input in &inputs {
            match reg.get(input.protobuf()) {
                Some(v) => validators.push(*v),
                None => panic!(
                    "layer '{}': no validator registered for proto '{}'",
                    name,
                    input.protobuf()
                ),
            }
        }

        let (tx, rx) = mpsc::channel::<Incoming>();
        layer_senders.push(tx.clone());

        // Register HTTP routes and spawn UDP listeners.
        for (idx, (input, validator)) in inputs.into_iter().zip(validators).enumerate() {
            match input {
                Input::Udp {
                    socket,
                    priority,
                    protobuf,
                    layer: _,
                } => {
                    let tx_for_listener = tx.clone();
                    let layer_name = name.clone();
                    let handle = thread::spawn(move || {
                        udp_listener(
                            layer_name, idx, socket, priority, protobuf, validator,
                            tx_for_listener,
                        );
                    });
                    udp_handles.push(handle);
                }
                Input::Http {
                    bind,
                    path,
                    priority,
                    protobuf,
                    layer: _,
                } => {
                    let route = HttpRoute {
                        layer_tx: tx.clone(),
                        input_index: idx,
                        priority,
                        validator,
                        proto_name: protobuf,
                        layer_name: name.clone(),
                    };
                    let entry = http_servers.entry(bind).or_default();
                    if entry.contains_key(&path) {
                        panic!(
                            "duplicate HTTP route: {}{} is registered twice",
                            bind, path
                        );
                    }
                    entry.insert(path, route);
                }
            }
        }

        // Selector owns the outputs.
        let layer_name = name.clone();
        let handle = thread::spawn(move || {
            selector_layer(layer_name, outputs, rx, emit_interval, staleness);
        });
        selector_handles.push(handle);
    }

    // Drop our copies of the senders; selectors exit when all senders go away.
    drop(layer_senders);

    // Spawn one HTTP server per unique bind addr.
    let mut http_handles: Vec<thread::JoinHandle<()>> = Vec::new();
    for (bind, routes) in http_servers {
        let routes = Arc::new(routes);
        let handle = thread::spawn(move || run_http_server(bind, routes));
        http_handles.push(handle);
    }

    // Wait on selectors; UDP listeners and HTTP servers run until the process exits.
    for h in selector_handles {
        let _ = h.join();
    }
    // Listeners and servers will be torn down by process exit.
    drop(udp_handles);
    drop(http_handles);
}

fn udp_listener(
    layer_name: String,
    input_index: usize,
    socket: std::net::UdpSocket,
    priority: u16,
    proto_name: String,
    validate: Validator,
    tx: mpsc::Sender<Incoming>,
) {
    let mut buf = [0u8; 65_535];
    let local = socket
        .local_addr()
        .map(|a| a.to_string())
        .unwrap_or_else(|_| "<unknown>".to_string());

    loop {
        match socket.recv_from(&mut buf) {
            Ok((len, src)) => {
                let slice = &buf[..len];
                match validate(slice) {
                    Some(timestamp_us) => {
                        if debug_enabled() {
                            println!(
                                "[layer={} udp={} prio={}] RECV {} bytes ts={} from {}",
                                layer_name, local, priority, len, timestamp_us, src
                            );
                        }
                        let incoming = Incoming {
                            input_index,
                            priority,
                            timestamp_us,
                            bytes: slice.to_vec(),
                            reply: None,
                        };
                        if tx.send(incoming).is_err() {
                            break;
                        }
                    }
                    None => {
                        eprintln!(
                            "[layer={} udp={} prio={} proto={}] DROP: {} bytes from {} failed to decode",
                            layer_name, local, priority, proto_name, len, src
                        );
                    }
                }
            }
            Err(e) => {
                eprintln!(
                    "[layer={} udp={}] recv_from error: {} — stopping listener",
                    layer_name, local, e
                );
                break;
            }
        }
    }
}

fn run_http_server(bind: std::net::SocketAddr, routes: Arc<HashMap<String, HttpRoute>>) {
    let server = match tiny_http::Server::http(bind) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("failed to start HTTP server on {}: {}", bind, e);
            return;
        }
    };
    println!("HTTP server listening on {}", bind);

    for mut request in server.incoming_requests() {
        let routes = Arc::clone(&routes);
        // Spawn per request so a slow backend on one path doesn't block another.
        thread::spawn(move || {
            let path = request.url().to_string();
            // Strip query string if present.
            let path_only = path.split('?').next().unwrap_or("/").to_string();

            if *request.method() != tiny_http::Method::Post {
                let _ = request.respond(
                    tiny_http::Response::from_string("method not allowed")
                        .with_status_code(405),
                );
                return;
            }

            let route = match routes.get(&path_only) {
                Some(r) => r,
                None => {
                    let _ = request.respond(
                        tiny_http::Response::from_string("not found").with_status_code(404),
                    );
                    return;
                }
            };

            let mut body = Vec::new();
            if let Err(e) = request.as_reader().read_to_end(&mut body) {
                eprintln!(
                    "[layer={} http={}{}] body read failed: {}",
                    route.layer_name, bind, path_only, e
                );
                let _ = request.respond(
                    tiny_http::Response::from_string("bad body").with_status_code(400),
                );
                return;
            }

            let timestamp_us = match (route.validator)(&body) {
                Some(ts) => ts,
                None => {
                    eprintln!(
                        "[layer={} http={}{} prio={} proto={}] DROP: {} bytes failed to decode",
                        route.layer_name,
                        bind,
                        path_only,
                        route.priority,
                        route.proto_name,
                        body.len()
                    );
                    let _ = request.respond(
                        tiny_http::Response::from_string("decode failed")
                            .with_status_code(400),
                    );
                    return;
                }
            };

            if debug_enabled() {
                println!(
                    "[layer={} http={}{} prio={}] RECV {} bytes ts={}",
                    route.layer_name,
                    bind,
                    path_only,
                    route.priority,
                    body.len(),
                    timestamp_us
                );
            }

            let (reply_tx, reply_rx) = mpsc::channel::<HttpReply>();
            let incoming = Incoming {
                input_index: route.input_index,
                priority: route.priority,
                timestamp_us,
                bytes: body,
                reply: Some(reply_tx),
            };
            if route.layer_tx.send(incoming).is_err() {
                let _ = request.respond(
                    tiny_http::Response::from_string("multiplexer offline")
                        .with_status_code(503),
                );
                return;
            }

            match reply_rx.recv() {
                Ok(HttpReply::Forwarded(bytes)) => {
                    let resp = tiny_http::Response::from_data(bytes)
                        .with_header(content_type_header());
                    let _ = request.respond(resp);
                }
                Ok(HttpReply::NoHttpOutput) => {
                    let _ = request.respond(
                        tiny_http::Response::empty(204),
                    );
                }
                Ok(HttpReply::Preempted) => {
                    let _ = request.respond(
                        tiny_http::Response::empty(409),
                    );
                }
                Err(_) => {
                    let _ = request.respond(
                        tiny_http::Response::from_string("multiplexer dropped reply")
                            .with_status_code(503),
                    );
                }
            }
        });
    }
}

fn content_type_header() -> tiny_http::Header {
    tiny_http::Header::from_bytes(&b"Content-Type"[..], APP_OCTET.as_bytes()).unwrap()
}

fn selector_layer(
    name: String,
    outputs: Vec<Output>,
    rx: mpsc::Receiver<Incoming>,
    emit_interval: Duration,
    staleness: Duration,
) {
    // Cache the single HTTP output URL (if any) so we can reply to HTTP
    // callers without re-scanning outputs.
    let http_out_url: Option<String> = outputs
        .iter()
        .find_map(|o| match o {
            Output::Http { url, .. } => Some(url.clone()),
            _ => None,
        });

    let mut latest: Vec<Option<LatestPacket>> = Vec::new();
    let mut last_emitted: Option<(usize, u64)> = None;
    let mut next_tick = Instant::now() + emit_interval;

    loop {
        let now = Instant::now();
        let wait = next_tick.saturating_duration_since(now);
        match rx.recv_timeout(wait) {
            Ok(mut msg) => {
                let reply = msg.reply.take();
                let input_index = msg.input_index;
                let arrival_ts = msg.timestamp_us;
                ingest(&mut latest, msg);

                match reply {
                    None => {
                        // UDP: tick will pick this up if it ends up the winner.
                    }
                    Some(reply_tx) => {
                        // HTTP: evaluate immediately.
                        let winner = pick_winner(&latest, staleness);
                        let is_winner = winner
                            .as_ref()
                            .map(|(i, w)| *i == input_index && w.timestamp_us == arrival_ts)
                            .unwrap_or(false);

                        if !is_winner {
                            let _ = reply_tx.send(HttpReply::Preempted);
                            continue;
                        }

                        let (idx, w) = winner.unwrap();
                        fan_out_udp(&name, &outputs, idx, w);
                        last_emitted = Some((idx, w.timestamp_us));

                        match http_out_url.as_deref() {
                            Some(url) => {
                              if debug_enabled() {
                                println!(
                                    "[layer={}] FORWARD input#{} prio={} ts={} -> {} ({} bytes, http)",
                                    name, idx, w.priority, w.timestamp_us, url, w.bytes.len()
                                );
                              }
                              match post_to_http_backend(url, &w.bytes) {
                                Ok(resp_bytes) => {
                                    let _ = reply_tx.send(HttpReply::Forwarded(resp_bytes));
                                }
                                Err(e) => {
                                    eprintln!(
                                        "[layer={}] HTTP backend {} failed: {}",
                                        name, url, e
                                    );
                                    // Surface as 503-ish to caller via dropped channel.
                                    let _ = reply_tx.send(HttpReply::NoHttpOutput);
                                }
                              }
                            }
                            None => {
                                let _ = reply_tx.send(HttpReply::NoHttpOutput);
                            }
                        }
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Some((idx, winner)) = pick_winner(&latest, staleness) {
                    let key = (idx, winner.timestamp_us);
                    if last_emitted != Some(key) {
                        fan_out_udp(&name, &outputs, idx, winner);
                        last_emitted = Some(key);
                    }
                }
                next_tick += emit_interval;
                let now = Instant::now();
                if next_tick < now {
                    next_tick = now + emit_interval;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn ingest(latest: &mut Vec<Option<LatestPacket>>, msg: Incoming) {
    if msg.input_index >= latest.len() {
        latest.resize_with(msg.input_index + 1, || None);
    }
    let accept = match &latest[msg.input_index] {
        Some(prev) => msg.timestamp_us > prev.timestamp_us,
        None => true,
    };
    if !accept {
        return;
    }
    latest[msg.input_index] = Some(LatestPacket {
        priority: msg.priority,
        timestamp_us: msg.timestamp_us,
        bytes: msg.bytes,
        received_at: Instant::now(),
    });
}

fn pick_winner(
    latest: &[Option<LatestPacket>],
    staleness: Duration,
) -> Option<(usize, &LatestPacket)> {
    let now = Instant::now();
    latest
        .iter()
        .enumerate()
        .filter_map(|(i, opt)| opt.as_ref().map(|p| (i, p)))
        .filter(|(_, p)| now.duration_since(p.received_at) <= staleness)
        .min_by(|(_, a), (_, b)| {
            a.priority
                .cmp(&b.priority)
                .then_with(|| b.timestamp_us.cmp(&a.timestamp_us))
        })
}

fn fan_out_udp(layer: &str, outputs: &[Output], winner_idx: usize, winner: &LatestPacket) {
    for out in outputs {
        if let Output::Udp { socket, .. } = out {
            match socket.send(&winner.bytes) {
                Ok(n) => {
                    if debug_enabled() {
                        println!(
                            "[layer={}] FORWARD input#{} prio={} ts={} -> {} ({} bytes)",
                            layer,
                            winner_idx,
                            winner.priority,
                            winner.timestamp_us,
                            socket
                                .peer_addr()
                                .map(|a| a.to_string())
                                .unwrap_or_else(|_| "<unknown>".into()),
                            n
                        );
                    }
                }
                Err(e) => eprintln!(
                    "[layer={}] send to UDP output {:?} failed: {}",
                    layer,
                    socket.peer_addr().ok(),
                    e
                ),
            }
        }
    }
}

fn post_to_http_backend(url: &str, bytes: &[u8]) -> Result<Vec<u8>, String> {
    let resp = ureq::post(url)
        .set("Content-Type", APP_OCTET)
        .send_bytes(bytes)
        .map_err(|e| format!("{}", e))?;
    let mut out = Vec::new();
    resp.into_reader()
        .read_to_end(&mut out)
        .map_err(|e| format!("read body: {}", e))?;
    Ok(out)
}

