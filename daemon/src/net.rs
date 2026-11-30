//! Connections to Home Assistant: TLS that is always verified, plain HTTP
//! requests and the stream below the websocket.

use std::{io, sync::Arc, time::Duration};

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::{Method, Request, Response, body::Incoming};
use hyper_util::rt::TokioIo;
use rustls::{ClientConfig, RootCertStore, pki_types::ServerName};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    time::timeout,
};
use tokio_rustls::TlsConnector;

use crate::{origin::Origin, problem::Problem};

/// Nothing Home Assistant answers to these requests is larger.
const ANSWER_LIMIT: usize = 64 * 1024;

pub trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}

#[derive(Clone)]
pub struct Net {
    tls: TlsConnector,
    limit: Duration,
}

impl Net {
    pub fn new(limit: Duration) -> Self {
        let mut roots = RootCertStore::empty();
        let found = rustls_native_certs::load_native_certs();
        for error in &found.errors {
            log::warn!("certificates: {error}");
        }
        roots.add_parsable_certificates(found.certs);
        Self::with_roots(roots, limit)
    }

    pub fn with_roots(roots: RootCertStore, limit: Duration) -> Self {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("ring has the default versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Self {
            tls: TlsConnector::from(Arc::new(config)),
            limit,
        }
    }

    pub async fn open(&self, origin: &Origin) -> Result<Box<dyn Stream>, Problem> {
        let open = async {
            let tcp = TcpStream::connect((origin.host.as_str(), origin.port))
                .await
                .map_err(|error| offline("connect", &error))?;
            let _ = tcp.set_nodelay(true);
            if !origin.secure() {
                return Ok(Box::new(tcp) as Box<dyn Stream>);
            }
            let name = ServerName::try_from(origin.host.clone()).map_err(|_| Problem::Protocol)?;
            match self.tls.connect(name, tcp).await {
                Ok(stream) => Ok(Box::new(stream) as Box<dyn Stream>),
                Err(error) if is_certificate(&error) => {
                    log::warn!("tls: {error}");
                    Err(Problem::Certificate)
                }
                Err(error) => Err(offline("tls", &error)),
            }
        };
        timeout(self.limit, open)
            .await
            .map_err(|_| Problem::Offline)?
    }

    pub async fn get(&self, origin: &Origin, path: &str) -> Result<Response<Incoming>, Problem> {
        self.send(origin, Method::GET, path, None).await
    }

    /// Posts a form; gives the status and the answer.
    pub async fn post(
        &self,
        origin: &Origin,
        path: &str,
        form: &[(&str, &str)],
    ) -> Result<(u16, Vec<u8>), Problem> {
        let body = form
            .iter()
            .map(|(name, value)| format!("{name}={}", escape(value)))
            .collect::<Vec<_>>()
            .join("&");
        let exchange = async {
            let mut answer = self.send(origin, Method::POST, path, Some(body)).await?;
            let mut data = Vec::new();
            while let Some(frame) = answer.frame().await {
                if let Ok(part) = frame
                    .map_err(|error| offline("answer", &error))?
                    .into_data()
                {
                    data.extend_from_slice(&part);
                }
                if data.len() > ANSWER_LIMIT {
                    return Err(Problem::Protocol);
                }
            }
            Ok((answer.status().as_u16(), data))
        };
        timeout(self.limit * 2, exchange)
            .await
            .map_err(|_| Problem::Timeout)?
    }

    async fn send(
        &self,
        origin: &Origin,
        method: Method,
        path: &str,
        form: Option<String>,
    ) -> Result<Response<Incoming>, Problem> {
        let stream = self.open(origin).await?;
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|error| offline("http", &error))?;
        // Ends with the answer, or when that is dropped.
        tokio::spawn(async move {
            let _ = connection.await;
        });
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("host", origin.name());
        if form.is_some() {
            request = request.header("content-type", "application/x-www-form-urlencoded");
        }
        let request = request
            .body(Full::new(Bytes::from(form.unwrap_or_default())))
            .map_err(|_| Problem::Protocol)?;
        sender
            .send_request(request)
            .await
            .map_err(|error| offline("http", &error))
    }
}

fn offline(what: &str, error: &dyn std::error::Error) -> Problem {
    log::info!("{what}: {error}");
    Problem::Offline
}

fn is_certificate(error: &io::Error) -> bool {
    error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>())
        .is_some_and(|error| matches!(error, rustls::Error::InvalidCertificate(_)))
}

/// Percent encoding of everything that is not unreserved.
pub fn escape(text: &str) -> String {
    text.bytes().fold(String::new(), |mut out, byte| {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte.into())
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
        out
    })
}

#[cfg(test)]
mod tests {
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;

    use super::*;

    #[tokio::test]
    async fn a_certificate_nobody_signed_is_refused_and_a_trusted_one_is_not() {
        let made = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let key =
            rustls::pki_types::PrivateKeyDer::try_from(made.signing_key.serialize_der()).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let server = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![made.cert.der().clone()], key)
            .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(server));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let (tcp, _) = listener.accept().await.unwrap();
                let _ = acceptor.accept(tcp).await;
            }
        });
        let origin = Origin {
            host: "localhost".into(),
            port,
            plain: false,
        };
        let limit = Duration::from_secs(5);
        let stranger = Net::with_roots(RootCertStore::empty(), limit);
        assert_eq!(
            stranger.open(&origin).await.err(),
            Some(Problem::Certificate)
        );
        let mut roots = RootCertStore::empty();
        roots.add(made.cert.der().clone()).unwrap();
        let friend = Net::with_roots(roots, limit);
        assert!(friend.open(&origin).await.is_ok());
        let elsewhere = Origin {
            host: "127.0.0.1".into(),
            ..origin
        };
        assert_eq!(
            friend.open(&elsewhere).await.err(),
            Some(Problem::Certificate)
        );
    }

    #[test]
    fn escapes() {
        assert_eq!(escape("http://a:1/ą"), "http%3A%2F%2Fa%3A1%2F%C4%85");
    }
}
