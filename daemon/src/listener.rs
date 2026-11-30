//! Waits on the Wi-Fi for the phone's browser to bring the code of a sign-in.

use std::{net::SocketAddr, sync::Arc, time::Duration};

use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{TcpListener, TcpStream},
    sync::{Semaphore, mpsc},
    time::timeout,
};

const HEAD_LIMIT: usize = 4096;
const CONNECTIONS: usize = 4;
const CONNECTION_LIMIT: Duration = Duration::from_secs(5);
const CODE_LIMIT: usize = 256;

const PAGE: &str = "<!doctype html><meta charset=utf-8>\
<meta name=viewport content=\"width=device-width\"><title>Assist</title>\
<body style=\"font:1.2em sans-serif;text-align:center;margin-top:30vh\">Look at the watch.";

pub struct Listener {
    socket: TcpListener,
    state: String,
}

impl Listener {
    pub async fn bind(address: SocketAddr, state: String) -> std::io::Result<Self> {
        Ok(Self {
            socket: TcpListener::bind(address).await?,
            state,
        })
    }

    pub fn address(&self) -> std::io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    /// The code that came with the right state. Everything else is answered
    /// with 404 and changes nothing.
    pub async fn code(self) -> std::io::Result<String> {
        let (found, mut codes) = mpsc::channel(1);
        let state: Arc<str> = self.state.into();
        let room = Arc::new(Semaphore::new(CONNECTIONS));
        loop {
            tokio::select! {
                Some(code) = codes.recv() => return Ok(code),
                accepted = self.socket.accept() => {
                    let (stream, _) = match accepted {
                        Ok(accepted) => accepted,
                        Err(error) => {
                            log::info!("sign-in: {error}");
                            tokio::time::sleep(Duration::from_millis(100)).await;
                            continue;
                        }
                    };
                    let Ok(place) = room.clone().try_acquire_owned() else {
                        continue;
                    };
                    let (found, state) = (found.clone(), state.clone());
                    tokio::spawn(async move {
                        let _place = place;
                        let _ = timeout(CONNECTION_LIMIT, serve(stream, &state, found)).await;
                    });
                }
            }
        }
    }
}

async fn serve(
    mut stream: TcpStream,
    state: &str,
    found: mpsc::Sender<String>,
) -> std::io::Result<()> {
    let mut head = Vec::new();
    while !head.windows(4).any(|end| end == b"\r\n\r\n") {
        if head.len() >= HEAD_LIMIT {
            return Ok(());
        }
        let mut part = [0; 1024];
        match stream.read(&mut part).await? {
            0 => return Ok(()),
            length => head.extend_from_slice(&part[..length]),
        }
    }
    let code = code_of(&head, state);
    let (status, page) = if code.is_some() {
        ("200 OK", PAGE)
    } else {
        ("404 Not Found", "")
    };
    let answer = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\n\
         Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'\r\n\
         X-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n{page}",
        page.len()
    );
    let _ = stream.write_all(answer.as_bytes()).await;
    let _ = stream.shutdown().await;
    if let Some(code) = code {
        // Only the first one counts.
        let _ = found.try_send(code);
    }
    Ok(())
}

fn code_of(head: &[u8], state: &str) -> Option<String> {
    let line = std::str::from_utf8(head.split(|byte| *byte == b'\r').next()?).ok()?;
    let target = line.strip_prefix("GET ")?.strip_suffix(" HTTP/1.1")?;
    let query = target.strip_prefix("/cb?")?;
    let (mut code, mut given) = (None, None);
    for pair in query.split('&') {
        let (name, value) = pair.split_once('=')?;
        let place = match name {
            "code" => &mut code,
            "state" => &mut given,
            _ => continue,
        };
        // Neither may come twice.
        if place.replace(value).is_some() {
            return None;
        }
    }
    let code = code.filter(|code| {
        (1..=CODE_LIMIT).contains(&code.len())
            && code
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-._~".contains(&byte))
    })?;
    same(given?.as_bytes(), state.as_bytes()).then(|| code.to_string())
}

/// Takes the same time wherever the difference is.
fn same(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len() && left.iter().zip(right).fold(0, |all, (a, b)| all | (a ^ b)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn ask(address: SocketAddr, request: &str) -> String {
        let mut stream = TcpStream::connect(address).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut answer = String::new();
        let _ = stream.read_to_string(&mut answer).await;
        answer
    }

    #[tokio::test]
    async fn only_the_code_with_the_state() {
        let listener = Listener::bind("127.0.0.1:0".parse().unwrap(), "right".into())
            .await
            .unwrap();
        let address = listener.address().unwrap();
        let waiting = tokio::spawn(listener.code());
        for wrong in [
            "GET /cb?code=abc&state=wrong HTTP/1.1\r\n\r\n",
            "GET /cb?code=abc&state=righ HTTP/1.1\r\n\r\n",
            "GET /cb?code=abc HTTP/1.1\r\n\r\n",
            "GET /cb?state=right HTTP/1.1\r\n\r\n",
            "GET /cb?code=&state=right HTTP/1.1\r\n\r\n",
            "GET /cb?code=a%0a&state=right HTTP/1.1\r\n\r\n",
            "GET /cb?code=abc&code=abd&state=right HTTP/1.1\r\n\r\n",
            "GET /cb?code=abc&state=right&state=right HTTP/1.1\r\n\r\n",
            "GET /?code=abc&state=right HTTP/1.1\r\n\r\n",
            "POST /cb?code=abc&state=right HTTP/1.1\r\n\r\n",
            "nonsense\r\n\r\n",
        ] {
            assert!(
                ask(address, wrong).await.starts_with("HTTP/1.1 404"),
                "{wrong:?}"
            );
        }
        assert!(!waiting.is_finished());
        let answer = ask(
            address,
            "GET /cb?code=abc&state=right&storeToken=true HTTP/1.1\r\nHost: x\r\n\r\n",
        )
        .await;
        assert!(answer.starts_with("HTTP/1.1 200"));
        assert!(answer.contains("no-store") && !answer.contains("abc"));
        assert_eq!(waiting.await.unwrap().unwrap(), "abc");
    }

    #[tokio::test]
    async fn too_long_and_too_many_are_dropped() {
        let listener = Listener::bind("127.0.0.1:0".parse().unwrap(), "right".into())
            .await
            .unwrap();
        let address = listener.address().unwrap();
        let waiting = tokio::spawn(listener.code());
        let long = format!(
            "GET /cb?code={}&state=right HTTP/1.1\r\n\r\n",
            "a".repeat(HEAD_LIMIT * 2)
        );
        assert!(!ask(address, &long).await.contains("200"));
        let mut open = Vec::new();
        for _ in 0..CONNECTIONS {
            open.push(TcpStream::connect(address).await.unwrap());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        let request = "GET /cb?code=abc&state=right HTTP/1.1\r\n\r\n";
        assert_eq!(ask(address, request).await, "");
        drop(open);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(ask(address, request).await.contains("200"));
        assert_eq!(waiting.await.unwrap().unwrap(), "abc");
    }
}
