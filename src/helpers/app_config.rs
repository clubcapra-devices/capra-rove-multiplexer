use serde::Deserialize;
use std::collections::HashMap;
use std::error::Error;
use std::fs;
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::time::Duration;

use crate::models::input::Input;
use crate::models::output::Output;

#[derive(Deserialize)]
struct ConfigTable {
    #[serde(default)]
    config: Vec<GlobalSettings>,
    #[serde(default)]
    layers: Vec<RawLayerOverride>,
    #[serde(default)]
    inputs: Vec<RawInput>,
    #[serde(default)]
    outputs: Vec<RawOutput>,
}

#[derive(Deserialize)]
struct GlobalSettings {
    path_to_protobuf: String,
    #[serde(default = "default_emit_interval_ms")]
    emit_interval_ms: u64,
    #[serde(default = "default_staleness_ms")]
    staleness_ms: u64,
}

#[derive(Deserialize)]
struct RawLayerOverride {
    name: String,
    emit_interval_ms: Option<u64>,
    staleness_ms: Option<u64>,
}

fn default_emit_interval_ms() -> u64 {
    10
}
fn default_staleness_ms() -> u64 {
    500
}
fn default_layer() -> String {
    "default".to_string()
}
fn default_transport() -> String {
    "udp".to_string()
}

#[derive(Deserialize)]
struct RawInput {
    address: String,
    priority: u16,
    protobuf: String,
    #[serde(default = "default_layer")]
    layer: String,
    #[serde(default = "default_transport")]
    transport: String,
    #[serde(default)]
    path: Option<String>,
}

#[derive(Deserialize)]
struct RawOutput {
    address: String,
    protobuf: String,
    #[serde(default = "default_layer")]
    layer: String,
    #[serde(default = "default_transport")]
    transport: String,
    #[serde(default)]
    path: Option<String>,
}

pub struct LayerConfig {
    pub name: String,
    pub emit_interval: Duration,
    pub staleness: Duration,
    pub inputs: Vec<Input>,
    pub outputs: Vec<Output>,
}

pub struct AppConfig {
    pub path_to_protobuf: String,
    pub emit_interval: Duration,
    pub staleness: Duration,
    pub layers: Vec<LayerConfig>,
}

impl AppConfig {
    pub fn new(file_path: &str) -> Result<Self, Box<dyn Error>> {
        let content = fs::read_to_string(file_path)?;
        let raw: ConfigTable = toml::from_str(&content)?;

        let (path_to_protobuf, emit_interval_ms, staleness_ms) = raw
            .config
            .into_iter()
            .next()
            .map(|c| (c.path_to_protobuf, c.emit_interval_ms, c.staleness_ms))
            .unwrap_or_else(|| {
                (
                    String::new(),
                    default_emit_interval_ms(),
                    default_staleness_ms(),
                )
            });

        let overrides: HashMap<String, RawLayerOverride> = raw
            .layers
            .into_iter()
            .map(|l| (l.name.clone(), l))
            .collect();

        // Group inputs and outputs by layer name, preserving config order so
        // priority ties break deterministically.
        let mut by_layer: HashMap<String, (Vec<Input>, Vec<Output>)> = HashMap::new();
        let mut layer_order: Vec<String> = Vec::new();

        for r in raw.inputs {
            let layer_name = r.layer.clone();
            let input = bind_input(r)?;
            let entry = by_layer
                .entry(layer_name.clone())
                .or_insert_with(|| (Vec::new(), Vec::new()));
            if entry.0.is_empty() && entry.1.is_empty() {
                layer_order.push(layer_name);
            }
            entry.0.push(input);
        }
        for r in raw.outputs {
            let layer_name = r.layer.clone();
            let output = bind_output(r)?;
            let entry = by_layer
                .entry(layer_name.clone())
                .or_insert_with(|| (Vec::new(), Vec::new()));
            if entry.0.is_empty() && entry.1.is_empty() {
                layer_order.push(layer_name);
            }
            entry.1.push(output);
        }

        let mut layers = Vec::with_capacity(layer_order.len());
        for name in layer_order {
            let (mut inputs, outputs) = by_layer.remove(&name).unwrap();
            // Lowest priority number first: priority=1 beats priority=3.
            inputs.sort_by(|a, b| a.priority().cmp(&b.priority()));

            // At most one HTTP output per layer — that's the one whose reply
            // is returned to HTTP callers.
            let http_out_count = outputs
                .iter()
                .filter(|o| matches!(o, Output::Http { .. }))
                .count();
            if http_out_count > 1 {
                return Err(format!(
                    "layer '{}' has {} HTTP outputs; at most one is allowed (it sources the reply for HTTP callers)",
                    name, http_out_count
                )
                .into());
            }

            let ov = overrides.get(&name);
            let layer_emit = ov
                .and_then(|o| o.emit_interval_ms)
                .unwrap_or(emit_interval_ms);
            let layer_stale = ov.and_then(|o| o.staleness_ms).unwrap_or(staleness_ms);

            layers.push(LayerConfig {
                name,
                emit_interval: Duration::from_millis(layer_emit),
                staleness: Duration::from_millis(layer_stale),
                inputs,
                outputs,
            });
        }

        Ok(Self {
            path_to_protobuf,
            emit_interval: Duration::from_millis(emit_interval_ms),
            staleness: Duration::from_millis(staleness_ms),
            layers,
        })
    }
}

fn bind_input(raw: RawInput) -> Result<Input, Box<dyn Error>> {
    match raw.transport.as_str() {
        "udp" => {
            let socket = UdpSocket::bind(&raw.address)
                .map_err(|e| format!("failed to bind UDP input {}: {}", raw.address, e))?;
            Ok(Input::Udp {
                socket,
                priority: raw.priority,
                protobuf: raw.protobuf,
                layer: raw.layer,
            })
        }
        "http" => {
            let path = raw
                .path
                .ok_or_else(|| format!("HTTP input {} requires a 'path' field", raw.address))?;
            if !path.starts_with('/') {
                return Err(format!(
                    "HTTP input {}: path '{}' must start with '/'",
                    raw.address, path
                )
                .into());
            }
            let bind: SocketAddr = raw
                .address
                .to_socket_addrs()
                .map_err(|e| format!("HTTP input {}: bad address: {}", raw.address, e))?
                .next()
                .ok_or_else(|| format!("HTTP input {}: address resolved to nothing", raw.address))?;
            Ok(Input::Http {
                bind,
                path,
                priority: raw.priority,
                protobuf: raw.protobuf,
                layer: raw.layer,
            })
        }
        other => Err(format!("input '{}': unknown transport '{}'", raw.address, other).into()),
    }
}

fn bind_output(raw: RawOutput) -> Result<Output, Box<dyn Error>> {
    match raw.transport.as_str() {
        "udp" => {
            let socket = UdpSocket::bind("0.0.0.0:0")
                .map_err(|e| format!("failed to bind output ephemeral socket: {}", e))?;
            socket
                .connect(&raw.address)
                .map_err(|e| format!("failed to connect output to {}: {}", raw.address, e))?;
            Ok(Output::Udp {
                socket,
                protobuf: raw.protobuf,
                layer: raw.layer,
            })
        }
        "http" => {
            let path = raw
                .path
                .ok_or_else(|| format!("HTTP output {} requires a 'path' field", raw.address))?;
            if !path.starts_with('/') {
                return Err(format!(
                    "HTTP output {}: path '{}' must start with '/'",
                    raw.address, path
                )
                .into());
            }
            // Accept "host:port" or a full "http(s)://..." URL in `address`.
            let url = if raw.address.starts_with("http://") || raw.address.starts_with("https://")
            {
                format!("{}{}", raw.address.trim_end_matches('/'), path)
            } else {
                format!("http://{}{}", raw.address, path)
            };
            Ok(Output::Http {
                url,
                protobuf: raw.protobuf,
                layer: raw.layer,
            })
        }
        other => Err(format!("output '{}': unknown transport '{}'", raw.address, other).into()),
    }
}
