use std::net::UdpSocket;

pub enum Output {
    Udp {
        socket: UdpSocket,
        protobuf: String,
        layer: String,
    },
    Http {
        url: String,
        protobuf: String,
        layer: String,
    },
}

impl Output {
    pub fn protobuf(&self) -> &str {
        match self {
            Output::Udp { protobuf, .. } | Output::Http { protobuf, .. } => protobuf,
        }
    }
    pub fn layer(&self) -> &str {
        match self {
            Output::Udp { layer, .. } | Output::Http { layer, .. } => layer,
        }
    }
    pub fn describe(&self) -> String {
        match self {
            Output::Udp { socket, .. } => socket
                .peer_addr()
                .map(|a| format!("udp://{}", a))
                .unwrap_or_else(|_| "udp://<unknown>".into()),
            Output::Http { url, .. } => url.clone(),
        }
    }
}
