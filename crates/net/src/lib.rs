//! Symmetric transport. A [`Peer`] listens on one UDP port and can also dial
//! out from the same port; whichever side connects, the resulting [`Link`] is
//! identical. Control messages use one reliable bidirectional stream;
//! video/audio/input use unreliable QUIC datagrams (no retransmission delay).

pub mod discovery;
pub mod fec;
mod tls;

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::sync::mpsc;

use bytes::Bytes;
use quinn::{Connection, Endpoint, RecvStream, SendStream};
use tablex_proto::{Control, ProtoError};

pub use tls::{Fingerprint, Identity};

/// Largest control message accepted before the app trusts the peer.
const DEFAULT_MAX_MESSAGE: usize = 256 * 1024;
/// Handshake + Hello must complete within this time.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// Datagram send buffer. It must hold the largest single frame (a 4K
/// keyframe plus FEC can pass 2 MB): when it is full, quinn silently drops
/// the *oldest* datagrams, which would make that frame unrecoverable on every
/// retry. Video senders still keep it nearly empty between frames (see
/// [`DatagramHandle::backlog`]), so the size adds no queuing.
const DATAGRAM_SEND_BUFFER: usize = 8 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum NetError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("tls: {0}")]
    Tls(String),
    #[error("connect: {0}")]
    Connect(#[from] quinn::ConnectError),
    #[error("connection: {0}")]
    Connection(#[from] quinn::ConnectionError),
    #[error("write: {0}")]
    Write(#[from] quinn::WriteError),
    #[error("read: {0}")]
    Read(#[from] quinn::ReadExactError),
    #[error("datagram: {0}")]
    Datagram(#[from] quinn::SendDatagramError),
    #[error("protocol: {0}")]
    Proto(#[from] ProtoError),
    #[error("control message too large: {0} bytes")]
    TooLarge(usize),
    #[error("endpoint closed")]
    Closed,
    #[error("timed out")]
    Timeout,
    #[error("peer is not reading its control messages")]
    Congested,
}

/// Control messages waiting to be written before the peer counts as stuck.
const SEND_QUEUE: usize = 4096;
/// Bulk content (clipboard images) goes out in pieces of this size, spaced
/// by about one round trip, so it never fills the network queues that
/// keyboard, mouse and video share.
const BULK_CHUNK: usize = 64 * 1024;
const BULK_PAUSE_MIN: Duration = Duration::from_millis(4);
const BULK_PAUSE_MAX: Duration = Duration::from_millis(50);

#[derive(Clone)]
pub struct Peer {
    endpoint: Endpoint,
    fingerprint: Fingerprint,
}

impl Peer {
    /// Binds the UDP socket used for both incoming and outgoing connections.
    /// `identity` should be persisted by the app so the device code is stable.
    pub fn bind(addr: SocketAddr, identity: &Identity) -> Result<Self, NetError> {
        let fingerprint = identity.fingerprint;
        let mut endpoint = Endpoint::server(identity.server_config(transport())?, addr)?;
        endpoint.set_default_client_config(identity.client_config(transport())?);
        Ok(Self {
            endpoint,
            fingerprint,
        })
    }

    pub fn local_addr(&self) -> Result<SocketAddr, NetError> {
        Ok(self.endpoint.local_addr()?)
    }

    /// This peer's certificate fingerprint, shown in the UI for pairing.
    pub fn fingerprint(&self) -> Fingerprint {
        self.fingerprint
    }

    /// Dials another peer and sends `hello` as the first control message.
    pub async fn connect(&self, addr: SocketAddr, hello: &Control) -> Result<Link, NetError> {
        tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
            let conn = self.endpoint.connect(addr, tls::SERVER_NAME)?.await?;
            let (send, recv) = conn.open_bi().await?;
            let mut link = Link::new(conn, send, recv);
            // The stream only becomes visible to the other side once data is sent.
            link.send(hello).await?;
            Ok(link)
        })
        .await
        .map_err(|_| NetError::Timeout)?
    }

    /// Waits for the next incoming connection and replies with `hello` once
    /// the control stream opens.
    /// Handshakes are bounded by a timeout so a silent peer cannot hold it.
    pub async fn accept(&self, hello: &Control) -> Result<Link, NetError> {
        let incoming = self.endpoint.accept().await.ok_or(NetError::Closed)?;
        Self::finish_accept(incoming, hello).await
    }

    /// Waits for the next incoming connection attempt (without handshaking).
    pub async fn incoming(&self) -> Option<quinn::Incoming> {
        self.endpoint.accept().await
    }

    /// Completes an incoming connection from [`Peer::incoming`].
    pub async fn finish_accept(
        incoming: quinn::Incoming,
        hello: &Control,
    ) -> Result<Link, NetError> {
        tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
            let conn = incoming.await?;
            let (send, recv) = conn.accept_bi().await?;
            let mut link = Link::new(conn, send, recv);
            link.send(hello).await?;
            Ok(link)
        })
        .await
        .map_err(|_| NetError::Timeout)?
    }

    pub fn close(&self) {
        self.endpoint.close(0u32.into(), b"bye");
    }

    /// Closes every connection and waits (up to `timeout`) until the peers
    /// were told, so they end their sessions now instead of timing out.
    pub async fn shutdown(&self, timeout: Duration) {
        self.close();
        let _ = tokio::time::timeout(timeout, self.endpoint.wait_idle()).await;
    }
}

fn transport() -> Arc<quinn::TransportConfig> {
    let mut t = quinn::TransportConfig::default();
    t.keep_alive_interval(Some(Duration::from_secs(2)));
    t.max_idle_timeout(Some(Duration::from_secs(6).try_into().unwrap()));
    // Datagrams are congestion controlled too. The large initial window lets
    // the first keyframe out at once on a LAN. (quinn's BBR would react to
    // queuing delay, but it is marked experimental; senders already avoid
    // queues by skipping frames while the send buffer is not empty.)
    let mut cc = quinn::congestion::CubicConfig::default();
    cc.initial_window(4 * 1024 * 1024);
    t.congestion_controller_factory(Arc::new(cc));
    t.datagram_receive_buffer_size(Some(8 * 1024 * 1024));
    t.datagram_send_buffer_size(DATAGRAM_SEND_BUFFER);
    t.initial_mtu(1400);
    Arc::new(t)
}

/// A connection to another peer. The same type on both ends.
pub struct Link {
    conn: Connection,
    /// Writer task input: framed messages. Sending never waits on the peer.
    out: mpsc::Sender<Vec<u8>>,
    /// Newest pointer position kept back while the queue is filling up.
    held_pointer: Option<Vec<u8>>,
    /// Bulk writer input (encoded messages), see [`Link::send_bulk`].
    /// `None` cancels the one in progress.
    bulk: mpsc::UnboundedSender<Option<Vec<u8>>>,
    /// Reader task output. Receiving from a channel is cancel-safe, so
    /// `recv` can sit in a `select!` without ever losing half a message.
    incoming: mpsc::Receiver<Result<Control, NetError>>,
    max_message: Arc<AtomicUsize>,
}

impl Link {
    fn new(conn: Connection, mut send: SendStream, mut recv: RecvStream) -> Self {
        let max_message = Arc::new(AtomicUsize::new(DEFAULT_MAX_MESSAGE));
        let (out, mut out_rx) = mpsc::channel::<Vec<u8>>(SEND_QUEUE);
        tokio::spawn(async move {
            while let Some(frame) = out_rx.recv().await {
                if send.write_all(&frame).await.is_err() {
                    break;
                }
            }
        });
        let (in_tx, incoming) = mpsc::channel(64);
        let (bulk, bulk_rx) = mpsc::unbounded_channel();
        tokio::spawn(write_bulk(conn.clone(), bulk_rx));
        tokio::spawn(read_bulk(conn.clone(), in_tx.clone(), max_message.clone()));
        let max = max_message.clone();
        tokio::spawn(async move {
            loop {
                let msg = read_message(&mut recv, &max).await;
                let failed = msg.is_err();
                if in_tx.send(msg).await.is_err() || failed {
                    break;
                }
            }
        });
        Self {
            conn,
            out,
            held_pointer: None,
            bulk,
            incoming,
            max_message,
        }
    }

    /// Raises (or lowers) the largest accepted control message, e.g. once a
    /// session with this peer is active (clipboard images).
    pub fn set_max_message(&mut self, bytes: usize) {
        self.max_message.store(bytes, Ordering::Relaxed);
    }

    pub fn remote_addr(&self) -> SocketAddr {
        self.conn.remote_address()
    }

    /// Fingerprint of the remote certificate (trust-on-first-use pairing).
    pub fn remote_fingerprint(&self) -> Option<Fingerprint> {
        tls::remote_fingerprint(&self.conn)
    }

    pub fn rtt(&self) -> Duration {
        self.conn.rtt()
    }

    /// Queues a control message (length-prefixed postcard). Never waits on
    /// the peer: if it stopped reading, this fails with [`NetError::Congested`].
    pub async fn send(&mut self, msg: &Control) -> Result<(), NetError> {
        let body = tablex_proto::encode(msg)?;
        let len = u32::try_from(body.len()).map_err(|_| NetError::TooLarge(body.len()))?;
        // One buffer: the length never travels without its body.
        let mut frame = Vec::with_capacity(4 + body.len());
        frame.extend_from_slice(&len.to_le_bytes());
        frame.extend_from_slice(&body);
        // The network stalled: pointer positions must not take the room of
        // keys and clicks (a lost key release leaves the key stuck). Only the
        // newest is kept, and goes out ahead of whatever comes next.
        let pointer = matches!(
            msg,
            Control::Input(tablex_proto::InputEvent::MouseAbs { .. })
        );
        if pointer && self.out.capacity() < SEND_QUEUE / 2 {
            self.held_pointer = Some(frame);
            return Ok(());
        }
        let held = self.held_pointer.take();
        if let Some(held) = held.filter(|_| !pointer) {
            self.queue(held)?;
        }
        self.queue(frame)
    }

    fn queue(&self, frame: Vec<u8>) -> Result<(), NetError> {
        self.out.try_send(frame).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => NetError::Congested,
            mpsc::error::TrySendError::Closed(_) => NetError::Closed,
        })
    }

    /// Queues a large message on a stream of its own, behind everything
    /// else: a clipboard image must not hold back keys and clicks. If several
    /// are waiting only the newest is sent. Delivered by [`Link::recv`]; the
    /// other side ignores it when it is over its limit.
    pub fn send_bulk(&self, msg: &Control) -> Result<(), NetError> {
        let body = tablex_proto::encode(msg)?;
        self.bulk.send(Some(body)).map_err(|_| NetError::Closed)
    }

    /// Sends clipboard content. Small content (nearly all text) stays in
    /// order with the keys, so a Ctrl+V right after pastes it; it also
    /// cancels an older image still on its way, which would replace it.
    pub async fn send_clipboard(&mut self, msg: &Control) -> Result<(), NetError> {
        let small = match msg {
            Control::Clipboard(tablex_proto::ClipboardData::Text(t)) => t.len() <= BULK_CHUNK,
            _ => false,
        };
        if !small {
            return self.send_bulk(msg);
        }
        self.bulk.send(None).map_err(|_| NetError::Closed)?;
        self.send(msg).await
    }

    /// Next control message. Cancel-safe.
    pub async fn recv(&mut self) -> Result<Control, NetError> {
        self.incoming.recv().await.unwrap_or(Err(NetError::Closed))
    }

    /// Largest datagram payload currently sendable (path MTU dependent).
    pub fn max_datagram(&self) -> Option<usize> {
        self.conn.max_datagram_size()
    }

    /// Sends an unreliable datagram. Never blocks.
    pub fn send_datagram(&self, data: Bytes) -> Result<(), NetError> {
        Ok(self.conn.send_datagram(data)?)
    }

    pub async fn recv_datagram(&self) -> Result<Bytes, NetError> {
        Ok(self.conn.read_datagram().await?)
    }

    /// A cheap handle for media threads that only use datagrams.
    pub fn datagrams(&self) -> DatagramHandle {
        DatagramHandle(self.conn.clone())
    }

    pub fn close(&self) {
        self.conn.close(0u32.into(), b"stop");
    }
}

#[derive(Clone)]
pub struct DatagramHandle(Connection);

impl DatagramHandle {
    pub fn send(&self, data: Bytes) -> Result<(), NetError> {
        Ok(self.0.send_datagram(data)?)
    }
    pub async fn recv(&self) -> Result<Bytes, NetError> {
        Ok(self.0.read_datagram().await?)
    }

    /// Bytes waiting in the datagram send buffer (not yet allowed on the
    /// wire by congestion control). Video senders skip frames while this is
    /// high instead of queuing stale ones.
    pub fn backlog(&self) -> usize {
        DATAGRAM_SEND_BUFFER.saturating_sub(self.0.datagram_send_buffer_space())
    }

    /// The connection ended (normal end of a session, not an error).
    pub fn is_closed(&self) -> bool {
        self.0.close_reason().is_some()
    }
}

/// Sends bulk messages one at a time (each on its own stream, so the other
/// side gets them in order), skipping to the newest one waiting.
async fn write_bulk(conn: Connection, mut rx: mpsc::UnboundedReceiver<Option<Vec<u8>>>) {
    let mut next = rx.recv().await;
    while let Some(mut item) = next {
        while let Ok(newer) = rx.try_recv() {
            item = newer;
        }
        let Some(body) = item else {
            next = rx.recv().await;
            continue;
        };
        let Ok(mut stream) = conn.open_uni().await else {
            return;
        };
        let _ = stream.set_priority(-1);
        let send = async {
            for chunk in body.chunks(BULK_CHUNK) {
                if stream.write_all(chunk).await.is_err() {
                    break; // refused by the other side, or the link is gone
                }
                let pause = conn.rtt().clamp(BULK_PAUSE_MIN, BULK_PAUSE_MAX);
                tokio::time::sleep(pause).await;
            }
            let _ = stream.finish();
            let _ = stream.stopped().await;
        };
        let newer = tokio::select! {
            () = send => None,
            newer = rx.recv() => Some(newer),
        };
        next = match newer {
            // Something newer was copied: this one is worth nothing now.
            Some(newer) => {
                let _ = stream.reset(0u32.into());
                newer
            }
            None => rx.recv().await,
        };
    }
}

/// Receives bulk messages. Only clipboard content may come this way, and a
/// bad or oversized one is dropped without ending the connection.
async fn read_bulk(
    conn: Connection,
    out: mpsc::Sender<Result<Control, NetError>>,
    max: Arc<AtomicUsize>,
) {
    while let Ok(mut stream) = conn.accept_uni().await {
        let body = match stream.read_to_end(max.load(Ordering::Relaxed)).await {
            Ok(body) => body,
            Err(e) => {
                tracing::warn!("clipboard content from the other side ignored: {e}");
                continue;
            }
        };
        match tablex_proto::decode::<Control>(&body) {
            Ok(msg @ Control::Clipboard(_)) => {
                if out.send(Ok(msg)).await.is_err() {
                    return;
                }
            }
            Ok(_) => tracing::warn!("unexpected bulk message ignored"),
            Err(e) => tracing::warn!("malformed bulk message ignored: {e}"),
        }
    }
}

async fn read_message(recv: &mut RecvStream, max: &AtomicUsize) -> Result<Control, NetError> {
    let mut len = [0u8; 4];
    recv.read_exact(&mut len).await?;
    let len = u32::from_le_bytes(len) as usize;
    // Read now, not when the wait began: the limit rises when a session starts.
    if len > max.load(Ordering::Relaxed) {
        return Err(NetError::TooLarge(len));
    }
    let mut body = vec![0u8; len];
    recv.read_exact(&mut body).await?;
    Ok(tablex_proto::decode(&body)?)
}
