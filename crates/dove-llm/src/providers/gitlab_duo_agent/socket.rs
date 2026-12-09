//! The workflow WebSocket: a blocking client whose reads wait at most a
//! given time, so a turn can watch its abort signal and idle deadline.

use std::{io, net::TcpStream, time::Duration};

use anyhow::Context as _;
use tungstenite::{
    Message, WebSocket,
    client::IntoClientRequest as _,
    http::{HeaderName, HeaderValue},
    stream::MaybeTlsStream,
};

/// What one read brought.
#[derive(Debug, PartialEq)]
pub(crate) enum Frame {
    Text(String),
    /// The server (or the connection) closed: the close code and reason.
    Closed {
        code: u16,
        reason: String,
    },
}

pub(crate) trait Socket: Send {
    fn send(&mut self, text: &str) -> anyhow::Result<()>;
    /// The next frame, or `None` when nothing came within `wait`.
    fn recv(&mut self, wait: Duration) -> anyhow::Result<Option<Frame>>;
    fn close(&mut self);
}

/// Opens a socket to `url` with `headers`.
pub(crate) type Connector = dyn Fn(&str, &[(String, String)]) -> anyhow::Result<Box<dyn Socket>> + Send + Sync;

/// The real connector: `ws://` or `wss://` (rustls) through tungstenite.
pub(crate) fn connect(url: &str, headers: &[(String, String)]) -> anyhow::Result<Box<dyn Socket>> {
    let mut request = url.into_client_request().with_context(|| format!("GitLab Duo Workflow WebSocket URL {url}"))?;
    for (name, value) in headers {
        request.headers_mut().insert(HeaderName::from_bytes(name.as_bytes())?, HeaderValue::from_str(value)?);
    }
    let (socket, _) = tungstenite::connect(request).map_err(|err| match err {
        tungstenite::Error::Http(response) => {
            let body = response.body().as_deref().map(String::from_utf8_lossy).unwrap_or_default().into_owned();
            anyhow::anyhow!("GitLab Duo Workflow WebSocket refused with HTTP {}: {}", response.status().as_u16(), body.trim())
        }
        other => anyhow::anyhow!("GitLab Duo Workflow WebSocket error: {other}"),
    })?;
    Ok(Box::new(Tungstenite { socket }))
}

struct Tungstenite {
    socket: WebSocket<MaybeTlsStream<TcpStream>>,
}

impl Tungstenite {
    fn set_read_timeout(&mut self, wait: Duration) {
        let wait = Some(wait.max(Duration::from_millis(1)));
        let _ = match self.socket.get_mut() {
            MaybeTlsStream::Plain(stream) => stream.set_read_timeout(wait),
            MaybeTlsStream::Rustls(stream) => stream.sock.set_read_timeout(wait),
            _ => Ok(()),
        };
    }
}

impl Socket for Tungstenite {
    fn send(&mut self, text: &str) -> anyhow::Result<()> {
        self.socket.send(Message::text(text)).context("GitLab Duo Workflow WebSocket send")
    }

    fn recv(&mut self, wait: Duration) -> anyhow::Result<Option<Frame>> {
        self.set_read_timeout(wait);
        loop {
            match self.socket.read() {
                Ok(Message::Text(text)) => return Ok(Some(Frame::Text(text.as_str().to_owned()))),
                Ok(Message::Binary(bytes)) => return Ok(Some(Frame::Text(String::from_utf8_lossy(&bytes).into_owned()))),
                Ok(Message::Close(frame)) => {
                    let (code, reason) =
                        frame.map_or((1005, String::new()), |frame| (u16::from(frame.code), frame.reason.as_str().to_owned()));
                    return Ok(Some(Frame::Closed { code, reason }));
                }
                // Pings are answered inside tungstenite on the next read/write.
                Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_)) => continue,
                Err(tungstenite::Error::Io(err)) if matches!(err.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                    return Ok(None);
                }
                Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                    return Ok(Some(Frame::Closed { code: 1006, reason: String::new() }));
                }
                Err(err) => return Err(anyhow::anyhow!("GitLab Duo Workflow WebSocket error: {err}")),
            }
        }
    }

    fn close(&mut self) {
        let _ = self.socket.close(None);
        let _ = self.socket.flush();
    }
}
