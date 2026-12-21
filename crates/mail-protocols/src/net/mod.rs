//! Ağ katmanı: TLS güveni (özel kök CA), proxy tünelleri, bağlantı kurucu ve
//! HTTP istemcisi.

pub mod connector;
pub mod http;
pub mod proxy;
pub mod tls;

pub use connector::{BoxedIo, Connector, Endpoint, MailIo, NetConfig, Security};
pub use http::{SharedHttpClient, USER_AGENT, http_client};
pub use proxy::{Proxy, ProxyCredentials, ProxyKind};
pub use tls::{TlsSettings, client_config, parse_pem_certificates};
