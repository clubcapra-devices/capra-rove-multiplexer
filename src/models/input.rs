use std::net::{SocketAddr, UdpSocket};

pub enum Input {
    Udp {
        socket: UdpSocket,
        priority: u16,
        protobuf: String,
        layer: String,
    },
    Http {
        bind: SocketAddr,
        path: String,
        priority: u16,
        protobuf: String,
        layer: String,
    },
}

impl Input {
    pub fn priority(&self) -> u16 {
        match self {
            Input::Udp { priority, .. } | Input::Http { priority, .. } => *priority,
        }
    }
    pub fn protobuf(&self) -> &str {
        match self {
            Input::Udp { protobuf, .. } | Input::Http { protobuf, .. } => protobuf,
        }
    }
    pub fn layer(&self) -> &str {
        match self {
            Input::Udp { layer, .. } | Input::Http { layer, .. } => layer,
        }
    }
    pub fn describe(&self) -> String {
        match self {
            Input::Udp { socket, .. } => socket
                .local_addr()
                .map(|a| format!("udp://{}", a))
                .unwrap_or_else(|_| "udp://<unknown>".into()),
            Input::Http { bind, path, .. } => format!("http://{}{}", bind, path),
        }
    }
}
