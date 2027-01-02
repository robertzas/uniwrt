//! The receiver: syslog over UDP and TCP, each message parsed and handed on with its sender's
//! address. It never makes a sender wait: a sender over its rate, or a full queue, loses the
//! message, and the losses are counted. dnsmasq's query log (`uniwrt_model::dns_queries`) has a
//! rate of its own and at most half the queue, so a busy network's queries can't crowd out the
//! other messages.

use std::{
    collections::HashMap,
    io,
    net::{IpAddr, SocketAddr},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use tokio::{
    io::AsyncReadExt,
    net::{TcpListener, TcpStream, UdpSocket},
    sync::{Semaphore, mpsc, watch},
    task::JoinHandle,
    time::Instant,
};
use tracing::{debug, warn};
use uniwrt_core::{Clock, Timestamp};
use uniwrt_model::dns_queries;

use crate::{Framer, Message, parse};

#[derive(Debug, Clone)]
pub struct ReceiverConfig {
    /// Where to listen for UDP; `None` for not at all.
    pub udp: Option<SocketAddr>,
    /// Where to listen for TCP; `None` for not at all.
    pub tcp: Option<SocketAddr>,
    /// TCP connections at once; more are closed as they come.
    pub max_connections: usize,
    /// TCP connections from one sender address at once; more are closed as they come.
    pub max_connections_per_peer: usize,
    /// How long a TCP connection may go without a byte before it is closed.
    pub idle_timeout: Duration,
    /// Messages per second a sender may send on average, and in a burst.
    pub rate: u32,
    pub burst: u32,
    /// The same for the lines of dnsmasq's query log, counted apart.
    pub query_rate: u32,
    pub query_burst: u32,
    /// Messages waiting for the consumer; more are dropped.
    pub queue: usize,
}

impl Default for ReceiverConfig {
    fn default() -> Self {
        let any = SocketAddr::from(([0, 0, 0, 0], 5514));
        Self {
            udp: Some(any),
            tcp: Some(any),
            max_connections: 64,
            max_connections_per_peer: 4,
            idle_timeout: Duration::from_mins(5),
            rate: 200,
            burst: 2_000,
            query_rate: 1_000,
            query_burst: 10_000,
            queue: 4_096,
        }
    }
}

/// What the receiver hands on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Received {
    Message {
        peer: IpAddr,
        /// When it arrived, on the controller's clock.
        at: Timestamp,
        /// Whether it came over TCP (the sender says when it stops).
        tcp: bool,
        /// The TCP connection it came over, when `tcp`.
        connection: Option<u64>,
        message: Message,
    },
    /// A TCP sender disconnected; `open` is how many of its other TCP connections are still
    /// open (they can be silent, so the controller must not hand the log back to the agent).
    Closed {
        peer: IpAddr,
        connection: u64,
        open: usize,
    },
}

/// Listens until stopped.
#[derive(Debug)]
pub struct Receiver {
    udp: Option<SocketAddr>,
    tcp: Option<SocketAddr>,
    stop: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
    dropped: Arc<AtomicU64>,
    #[cfg(test)]
    hooks: Arc<Hooks>,
}

/// Counters and switches only tests use.
#[cfg(test)]
#[derive(Debug, Default)]
struct Hooks {
    parse_calls: AtomicU64,
    pre_scan_bytes: AtomicU64,
    panics: AtomicU64,
    panic_next: std::sync::atomic::AtomicBool,
}

/// Shared by the listeners.
struct Shared {
    tx: mpsc::Sender<Received>,
    clock: Arc<dyn Clock>,
    limiter: Mutex<Limiter>,
    queries: Mutex<Limiter>,
    dropped: Arc<AtomicU64>,
    /// How long a TCP connection may go without a byte.
    idle_timeout: Duration,
    /// The next TCP connection's id.
    next_connection: AtomicU64,
    /// When the last warning about drops went out.
    warned: Mutex<Option<Instant>>,
    #[cfg(test)]
    hooks: Arc<Hooks>,
}

/// How often drops are reported in the log at most.
const WARN_EVERY: Duration = Duration::from_mins(1);

impl Receiver {
    /// Binds the listeners `config` names, and returns the messages as they arrive.
    pub async fn bind(
        config: &ReceiverConfig,
        clock: Arc<dyn Clock>,
    ) -> io::Result<(Self, mpsc::Receiver<Received>)> {
        let (tx, rx) = mpsc::channel(config.queue.max(1));
        let dropped = Arc::new(AtomicU64::new(0));
        #[cfg(test)]
        let hooks = Arc::new(Hooks::default());
        let shared = Arc::new(Shared {
            tx,
            clock,
            limiter: Mutex::new(Limiter::new(config.rate, config.burst)),
            queries: Mutex::new(Limiter::new(config.query_rate, config.query_burst)),
            dropped: Arc::clone(&dropped),
            idle_timeout: config.idle_timeout,
            next_connection: AtomicU64::new(1),
            warned: Mutex::new(None),
            #[cfg(test)]
            hooks: Arc::clone(&hooks),
        });
        let (stop, stopped) = watch::channel(false);
        let mut tasks = Vec::new();
        let mut udp_addr = None;
        if let Some(addr) = config.udp {
            let socket = UdpSocket::bind(addr).await?;
            udp_addr = Some(socket.local_addr()?);
            tasks.push(tokio::spawn(udp(
                socket,
                Arc::clone(&shared),
                stopped.clone(),
            )));
        }
        let mut tcp_addr = None;
        if let Some(addr) = config.tcp {
            let listener = TcpListener::bind(addr).await?;
            tcp_addr = Some(listener.local_addr()?);
            let slots = Arc::new(Semaphore::new(config.max_connections));
            tasks.push(tokio::spawn(tcp(
                listener,
                slots,
                config.max_connections_per_peer.max(1),
                shared,
                stopped,
            )));
        }
        Ok((
            Self {
                udp: udp_addr,
                tcp: tcp_addr,
                stop,
                tasks,
                dropped,
                #[cfg(test)]
                hooks,
            },
            rx,
        ))
    }

    pub fn udp_addr(&self) -> Option<SocketAddr> {
        self.udp
    }

    pub fn tcp_addr(&self) -> Option<SocketAddr> {
        self.tcp
    }

    /// Messages lost so far: over a sender's rate, or to a full queue.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    fn parse_calls(&self) -> u64 {
        self.hooks.parse_calls.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    fn pre_scan_bytes(&self) -> u64 {
        self.hooks.pre_scan_bytes.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    fn panic_count(&self) -> u64 {
        self.hooks.panics.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    fn panic_next_connection(&self) {
        self.hooks.panic_next.store(true, Ordering::SeqCst);
    }

    /// Stops listening and closes the connections.
    pub async fn stop(mut self) {
        let _ = self.stop.send(true);
        for task in &mut self.tasks {
            let _ = task.await;
        }
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

impl Shared {
    fn limiter_for(&self, query: bool) -> &Mutex<Limiter> {
        if query { &self.queries } else { &self.limiter }
    }

    fn deliver(&self, peer: IpAddr, tcp: bool, connection: Option<u64>, bytes: &[u8]) {
        // Cheap checks before parsing: a full queue cannot place anything, so reject it before
        // touching the payload at all.
        if self.tx.capacity() == 0 {
            self.drop_one(peer);
            return;
        }
        let now = Instant::now();
        // Only a short prefix is looked at: syslog headers and the query log's leading words fit
        // there, and a false guess is corrected by the second limiter check after parsing. A
        // sender over the rate of the class the prefix looks like cannot place anything, so
        // single-class floods are still rejected before the syslog parser runs.
        let raw = &bytes[..bytes.len().min(PRE_SCAN)];
        let mut end = raw.len();
        while end > 0 && matches!(raw[end - 1], b'\n' | b'\r' | 0) {
            end -= 1;
        }
        let prefix = &raw[..end];
        #[cfg(test)]
        self.hooks
            .pre_scan_bytes
            .fetch_add(raw.len() as u64, Ordering::Relaxed);
        let guessed = looks_like_query(prefix)
            || (bytes.len() > PRE_SCAN && looks_like_query_prefix_cut(prefix));
        if !self
            .limiter_for(guessed)
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .allow(peer, now)
        {
            self.drop_one(peer);
            return;
        }
        #[cfg(test)]
        self.hooks.parse_calls.fetch_add(1, Ordering::Relaxed);
        let at = self.clock.now();
        let Some(message) = parse(bytes, at) else {
            return;
        };
        let entry = &message.entry;
        let query = dns_queries::parse(entry.program.as_deref(), &entry.message).is_some();
        if query != guessed
            && !self
                .limiter_for(query)
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .allow(peer, now)
        {
            self.drop_one(peer);
            return;
        }
        // The query log leaves the other half of the queue to everything else.
        let room = !query || self.tx.capacity() > self.tx.max_capacity() / 2;
        let sent = room
            && self
                .tx
                .try_send(Received::Message {
                    peer,
                    at,
                    tcp,
                    connection,
                    message,
                })
                .is_ok();
        if !sent {
            self.drop_one(peer);
        }
    }

    fn drop_one(&self, peer: IpAddr) {
        let total = self.dropped.fetch_add(1, Ordering::Relaxed) + 1;
        let mut warned = self.warned.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        if warned.is_none_or(|at| now.duration_since(at) >= WARN_EVERY) {
            *warned = Some(now);
            warn!(%peer, total, "syslog messages dropped: a sender over its rate, or too many to store");
        }
    }
}

/// The most bytes of a datagram the pre-parse query guess inspects.
const PRE_SCAN: usize = 512;

/// The months of RFC 3164 timestamps, as bytes.
const MONTHS: [&[u8]; 12] = [
    b"Jan", b"Feb", b"Mar", b"Apr", b"May", b"Jun", b"Jul", b"Aug", b"Sep", b"Oct", b"Nov", b"Dec",
];

/// A cheap pre-parse guess at whether a raw syslog message is one of dnsmasq's query-log lines.
/// It reads the syslog prefix for the program tag (only `dnsmasq` logs a query log) and the
/// message's leading format, mirroring `uniwrt_model::dns_queries::parse`'s line shapes. A false
/// guess still goes through the real check after parsing; another class spends its own token
/// afterwards, so a sender can never consume the wrong budget forever.
fn looks_like_query(bytes: &[u8]) -> bool {
    let (program, message) = syslog_program_and_message(bytes);
    program.is_some_and(|program| program == b"dnsmasq") && looks_like_query_line(message)
}

/// Splits the syslog framing enough to find the program tag and its message, mirroring the
/// syslog parser (RFC 5424, else RFC 3164 as logd sends it) without allocating.
fn syslog_program_and_message(bytes: &[u8]) -> (Option<&[u8]>, &[u8]) {
    let rest = strip_priority(bytes);
    if let Some(body) = rest.strip_prefix(b"1 ")
        && let Some(parsed) = rfc5424_prefix(body)
    {
        return parsed;
    }
    // A malformed RFC 5424 header falls back to RFC 3164 in the parser too.
    rfc3164_prefix(rest)
}

fn strip_priority(bytes: &[u8]) -> &[u8] {
    if let Some(rest) = bytes.strip_prefix(b"<")
        && let Some(end) = rest.iter().position(|&byte| byte == b'>')
    {
        let digits = &rest[..end];
        if !digits.is_empty()
            && digits.len() <= 3
            && digits.iter().all(u8::is_ascii_digit)
            && std::str::from_utf8(digits)
                .ok()
                .and_then(|digits| digits.parse::<u8>().ok())
                .is_some_and(|priority| priority <= 191)
        {
            return &rest[end + 1..];
        }
    }
    bytes
}

fn rfc5424_prefix(rest: &[u8]) -> Option<(Option<&[u8]>, &[u8])> {
    let mut fields = rest;
    let mut tokens: [&[u8]; 5] = [&[]; 5];
    for slot in &mut tokens {
        let (field, after) = split_once_space(fields)?;
        *slot = field;
        fields = after;
    }
    let app = tokens[2];
    let rest = skip_structured_data_bytes(fields)?;
    let message = rest.strip_prefix(b" ").unwrap_or(rest);
    let message = message.strip_prefix(b"\xef\xbb\xbf").unwrap_or(message);
    let program = (app != b"-" && !app.is_empty()).then_some(app);
    Some((program, message))
}

fn skip_structured_data_bytes(text: &[u8]) -> Option<&[u8]> {
    if let Some(rest) = text.strip_prefix(b"-") {
        return Some(rest);
    }
    let original = text;
    let mut rest = text;
    while let Some(element) = rest.strip_prefix(b"[") {
        let mut quoted = false;
        let mut escaped = false;
        let mut end = None;
        for (at, &byte) in element.iter().enumerate() {
            if escaped {
                escaped = false;
                continue;
            }
            match byte {
                b'\\' if quoted => escaped = true,
                b'"' => quoted = !quoted,
                b']' if !quoted => {
                    end = Some(at);
                    break;
                }
                _ => {}
            }
        }
        rest = &element[end? + 1..];
    }
    (rest.len() < original.len()).then_some(rest)
}

fn rfc3164_prefix(mut rest: &[u8]) -> (Option<&[u8]>, &[u8]) {
    if let Some(after) = bsd_stamp_bytes(rest) {
        rest = after;
    }
    if let Some(after) = logd_stamp_bytes(rest) {
        rest = after;
    }
    if let Some((word, after)) = split_once_space(rest)
        && !word.is_empty()
        && word.last() != Some(&b':')
        && !word.contains(&b'[')
        && word
            .iter()
            .all(|&byte| byte.is_ascii_alphanumeric() || b".-_:".contains(&byte))
        && !after.is_empty()
    {
        rest = after;
    }
    split_tag_bytes(rest)
}

fn bsd_stamp_bytes(text: &[u8]) -> Option<&[u8]> {
    let b = text.get(..16)?;
    let digits = |range: std::ops::Range<usize>| b[range].iter().all(u8::is_ascii_digit);
    let ok = MONTHS.iter().any(|month| *month == &b[..3])
        && b[3] == b' '
        && (b[4] == b' ' || b[4].is_ascii_digit())
        && b[5].is_ascii_digit()
        && b[6] == b' '
        && digits(7..9)
        && b[9] == b':'
        && digits(10..12)
        && b[12] == b':'
        && digits(13..15)
        && b[15] == b' ';
    ok.then(|| &text[16..])
}

fn logd_stamp_bytes(text: &[u8]) -> Option<&[u8]> {
    let rest = text.strip_prefix(b"[")?;
    let end = rest.windows(2).position(|window| window == b"] ")?;
    let stamp = &rest[..end];
    let dot = stamp.iter().position(|&byte| byte == b'.')?;
    let (secs, ms) = stamp.split_at(dot);
    let ms = &ms[1..];
    if secs.is_empty()
        || ms.len() != 3
        || !secs.iter().all(u8::is_ascii_digit)
        || !ms.iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    Some(&rest[end + 2..])
}

fn split_tag_bytes(rest: &[u8]) -> (Option<&[u8]>, &[u8]) {
    let end = rest
        .iter()
        .position(|&byte| byte == b':' || byte == b'[' || byte.is_ascii_whitespace())
        .unwrap_or(rest.len());
    let name = &rest[..end];
    let mut after = &rest[end..];
    if let Some(body) = after.strip_prefix(b"[") {
        let Some(close) = body.iter().position(|&byte| byte == b']') else {
            return (None, rest);
        };
        let pid = &body[..close];
        if std::str::from_utf8(pid)
            .ok()
            .and_then(|pid| pid.parse::<u32>().ok())
            .is_none()
        {
            return (None, rest);
        }
        after = &body[close + 1..];
    }
    let Some(text) = after.strip_prefix(b":") else {
        return (None, rest);
    };
    if name.is_empty() || (!text.is_empty() && text[0] != b' ') {
        return (None, rest);
    }
    let mut text = text;
    while text.first().is_some_and(u8::is_ascii_whitespace) {
        text = &text[1..];
    }
    (Some(name), text)
}

fn split_once_space(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let at = bytes.iter().position(|&byte| byte == b' ')?;
    Some((&bytes[..at], &bytes[at + 1..]))
}

/// Whether a dnsmasq message's leading words are a query-log line, as the model's parser reads
/// them: the extra form's `<serial> <address>/<port> ` prefix, or a query/answer/other line's
/// leading shape (`query[...]`, `forwarded … to`, `cached … is`, `config … is`, `DHCP … is`, a
/// path answer `/etc/hosts … is …`, or reply/validation/set/DNSSEC lines).
fn looks_like_query_line(message: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(message) else {
        return false;
    };
    let (serial, message) = match extra_prefix(text) {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let mut words = message.split(' ');
    let Some(first) = words.next() else {
        return false;
    };
    if first
        .strip_prefix("query[")
        .and_then(|qtype| qtype.strip_suffix(']'))
        .is_some()
    {
        let (Some(_name), Some(from), Some(ip)) = (words.next(), words.next(), words.next()) else {
            return false;
        };
        if from != "from" {
            return serial;
        }
        return serial || ip.parse::<std::net::IpAddr>().is_ok();
    }
    let name = words.next();
    let verb = words.next();
    let _value = words.next();
    let answer = match first {
        "forwarded" => verb == Some("to"),
        "cached" | "cached-stale" | "config" | "DHCP" => verb == Some("is"),
        path if path.starts_with('/') => verb == Some("is"),
        _ => false,
    };
    if answer && name.is_some() {
        return true;
    }
    serial
        || matches!(first, "reply" | "validation" | "ipset" | "nftset")
        || first.starts_with("dnssec-query[")
        || first.starts_with("dnssec-retry[")
}

/// Whether a pre-scan prefix cut at `PRE_SCAN` still looks like a query line (its tail, such as
/// the IP, may be beyond the prefix; the post-parse limiter check corrects a false guess).
fn looks_like_query_prefix_cut(prefix: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(prefix) else {
        return false;
    };
    let message = extra_prefix(text).unwrap_or(text);
    let first = message.split(' ').next().unwrap_or("");
    if let Some(qtype) = first.strip_prefix("query[") {
        return !qtype.contains(' ') && (qtype.ends_with(']') || !qtype.contains(']'));
    }
    matches!(
        first,
        "forwarded"
            | "cached"
            | "cached-stale"
            | "config"
            | "DHCP"
            | "reply"
            | "validation"
            | "ipset"
            | "nftset"
    ) || first.starts_with("dnssec-query[")
        || first.starts_with("dnssec-retry[")
        || first.starts_with('/')
}

/// The query log's extra form: `<serial> <address>/<port> ` rest.
fn extra_prefix(text: &str) -> Option<&str> {
    let (serial, rest) = text.split_once(' ')?;
    let (client, rest) = rest.split_once(' ')?;
    let (address, port) = client.rsplit_once('/')?;
    serial.parse::<u64>().ok()?;
    port.parse::<u16>().ok()?;
    address.parse::<std::net::IpAddr>().ok()?;
    Some(rest)
}

async fn udp(socket: UdpSocket, shared: Arc<Shared>, mut stopped: watch::Receiver<bool>) {
    let mut buf = vec![0; 65_536];
    loop {
        tokio::select! {
            got = socket.recv_from(&mut buf) => match got {
                Ok((len, from)) => shared.deliver(from.ip().to_canonical(), false, None, &buf[..len]),
                Err(err) => debug!(%err, "syslog UDP receive failed"),
            },
            _ = stopped.changed() => return,
        }
    }
}

/// Decrements a peer's open connection count when its task ends, panics, or is aborted.
struct PeerSlot {
    peer: IpAddr,
    per_peer: Arc<Mutex<HashMap<IpAddr, usize>>>,
}

impl Drop for PeerSlot {
    fn drop(&mut self) {
        let mut per_peer = self.per_peer.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = per_peer.get_mut(&self.peer) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                per_peer.remove(&self.peer);
            }
        }
    }
}

async fn tcp(
    listener: TcpListener,
    slots: Arc<Semaphore>,
    max_per_peer: usize,
    shared: Arc<Shared>,
    mut stopped: watch::Receiver<bool>,
) {
    let mut connections = tokio::task::JoinSet::new();
    let per_peer = Arc::new(Mutex::new(HashMap::new()));
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, from)) => {
                    let peer = from.ip().to_canonical();
                    let Ok(permit) = Arc::clone(&slots).try_acquire_owned() else {
                        debug!(%from, "syslog TCP connection refused: too many");
                        continue;
                    };
                    {
                        let mut counts = per_peer
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        let count = counts.entry(peer).or_default();
                        if *count >= max_per_peer {
                            debug!(%from, "syslog TCP connection refused: too many from this sender");
                            continue;
                        }
                        *count += 1;
                    }
                    let slot = PeerSlot {
                        peer,
                        per_peer: Arc::clone(&per_peer),
                    };
                    let connection_id = shared.next_connection.fetch_add(1, Ordering::Relaxed);
                    let shared = Arc::clone(&shared);
                    let stopped = stopped.clone();
                    let per_peer = Arc::clone(&per_peer);
                    connections.spawn(async move {
                        let _permit = permit;
                        let _slot = slot;
                        connection(stream, peer, connection_id, &shared, stopped, &per_peer).await;
                    });
                }
                Err(err) => {
                    debug!(%err, "syslog TCP accept failed");
                    // Out of descriptors, say: let some close.
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            },
            joined = connections.join_next(), if !connections.is_empty() => match joined {
                Some(Ok(())) | None => {}
                Some(Err(err)) => debug!(%err, "a syslog TCP connection task failed"),
            },
            _ = stopped.changed() => break,
        }
    }
    connections.shutdown().await;
}

async fn connection(
    mut stream: TcpStream,
    peer: IpAddr,
    connection: u64,
    shared: &Shared,
    mut stopped: watch::Receiver<bool>,
    per_peer: &Arc<Mutex<HashMap<IpAddr, usize>>>,
) {
    #[cfg(test)]
    if shared.hooks.panic_next.swap(false, Ordering::SeqCst) {
        shared.hooks.panics.fetch_add(1, Ordering::SeqCst);
        panic!("test: a syslog connection task panics");
    }
    let mut framer = Framer::new();
    let mut buf = vec![0; 16 * 1024];
    loop {
        let read = tokio::time::timeout(shared.idle_timeout, stream.read(&mut buf));
        tokio::select! {
            read = read => match read {
                Err(_) | Ok(Ok(0) | Err(_)) => break,
                Ok(Ok(len)) => {
                    for frame in framer.push(&buf[..len]) {
                        shared.deliver(peer, true, Some(connection), &frame);
                    }
                }
            },
            _ = stopped.changed() => return,
        }
    }
    // Closing the connection is not a message that may be dropped by a full queue: waiting
    // for room is fine here (the connection is done reading), and the engine must learn that
    // the sender stopped or it keeps waiting for it.
    let open = per_peer
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&peer)
        .copied()
        .unwrap_or(1)
        .saturating_sub(1);
    if let Err(err) = shared
        .tx
        .send(Received::Closed {
            peer,
            connection,
            open,
        })
        .await
    {
        debug!(%peer, %err, "cannot report a closed syslog connection");
    }
}

/// A token bucket per sender.
#[derive(Debug)]
struct Limiter {
    rate: f64,
    burst: f64,
    buckets: HashMap<IpAddr, Bucket>,
    next_seq: u64,
}

#[derive(Debug)]
struct Bucket {
    tokens: f64,
    at: Instant,
    seq: u64,
}

/// Senders tracked before the idle ones are forgotten.
const MAX_SENDERS: usize = 1_024;

impl Limiter {
    fn new(rate: u32, burst: u32) -> Self {
        Self {
            rate: f64::from(rate),
            burst: f64::from(burst.max(1)),
            buckets: HashMap::new(),
            next_seq: 0,
        }
    }

    #[cfg(test)]
    fn tokens(&self, tokens: f64, at: Instant, now: Instant) -> f64 {
        (tokens + now.saturating_duration_since(at).as_secs_f64() * self.rate).min(self.burst)
    }

    /// Whether `peer` has a token now, without spending one.
    #[cfg(test)]
    fn has_token(&self, peer: IpAddr, now: Instant) -> bool {
        match self.buckets.get(&peer) {
            Some(bucket) => self.tokens(bucket.tokens, bucket.at, now) >= 1.0,
            None => self.burst >= 1.0,
        }
    }

    fn allow(&mut self, peer: IpAddr, now: Instant) -> bool {
        if !self.buckets.contains_key(&peer) && self.buckets.len() >= MAX_SENDERS {
            // Forget buckets that have refilled to full: they no longer limit anyone.
            let (rate, burst) = (self.rate, self.burst);
            self.buckets.retain(|_, bucket| {
                bucket.tokens + now.saturating_duration_since(bucket.at).as_secs_f64() * rate
                    < burst
            });
            // Still full: evict the least recently active sender, keeping the map bounded (LRU).
            if self.buckets.len() >= MAX_SENDERS
                && let Some(oldest) = self
                    .buckets
                    .iter()
                    .min_by_key(|(_, bucket)| (bucket.at, bucket.seq))
                    .map(|(peer, _)| *peer)
            {
                self.buckets.remove(&oldest);
            }
        }
        let (rate, burst) = (self.rate, self.burst);
        let seq = self.next_seq;
        let is_new = !self.buckets.contains_key(&peer);
        if is_new {
            self.next_seq = self.next_seq.wrapping_add(1);
        }
        let bucket = self.buckets.entry(peer).or_insert(Bucket {
            tokens: burst,
            at: now,
            seq,
        });
        if !is_new && bucket.at < now {
            bucket.seq = seq;
            self.next_seq = self.next_seq.wrapping_add(1);
        }
        bucket.tokens = (bucket.tokens
            + now.saturating_duration_since(bucket.at).as_secs_f64() * rate)
            .min(burst);
        bucket.at = now;
        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.buckets.len()
    }
}

#[cfg(test)]
mod tests {
    use std::{fmt::Write as _, net::IpAddr, sync::Arc, time::Duration};

    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpStream, UdpSocket},
        time::Instant,
    };
    use uniwrt_core::{ManualClock, Timestamp};

    use super::{Limiter, Received, Receiver, ReceiverConfig};

    fn config() -> ReceiverConfig {
        let local = "127.0.0.1:0".parse().ok();
        ReceiverConfig {
            udp: local,
            tcp: local,
            ..ReceiverConfig::default()
        }
    }

    async fn next(rx: &mut tokio::sync::mpsc::Receiver<Received>) -> Received {
        tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap()
    }

    #[tokio::test]
    async fn udp_and_tcp_messages_arrive_with_their_sender() {
        let at = Timestamp::from_unix_ms(1_800_000_000_000);
        let (receiver, mut rx) = Receiver::bind(&config(), Arc::new(ManualClock::new(at)))
            .await
            .unwrap();
        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        udp.send_to(
            b"<30>Oct 29 03:40:30 hostapd: hello",
            receiver.udp_addr().unwrap(),
        )
        .await
        .unwrap();
        let Received::Message {
            peer,
            at: got,
            tcp,
            message,
            ..
        } = next(&mut rx).await
        else {
            panic!("a message first");
        };
        assert_eq!(peer, IpAddr::from([127, 0, 0, 1]));
        assert_eq!((got, tcp), (at, false));
        assert_eq!(message.entry.message, "hello");

        let mut stream = TcpStream::connect(receiver.tcp_addr().unwrap())
            .await
            .unwrap();
        stream
            .write_all(b"<13>a: one\n10 <13>b: two")
            .await
            .unwrap();
        let mut expected = None;
        for text in ["one", "two"] {
            let Received::Message {
                tcp,
                connection: got,
                message,
                ..
            } = next(&mut rx).await
            else {
                panic!("a message");
            };
            assert!(tcp);
            assert_eq!(message.entry.message, text);
            let id = got.expect("a TCP connection id");
            if let Some(other) = expected {
                assert_eq!(other, id);
            }
            expected = Some(id);
        }
        drop(stream);
        assert_eq!(
            next(&mut rx).await,
            Received::Closed {
                peer: IpAddr::from([127, 0, 0, 1]),
                connection: expected.unwrap(),
                open: 0,
            }
        );
        assert_eq!(receiver.dropped(), 0);
        receiver.stop().await;
    }

    #[tokio::test]
    async fn a_full_queue_drops_and_counts() {
        let config = ReceiverConfig {
            queue: 2,
            ..config()
        };
        let (receiver, mut rx) = Receiver::bind(
            &config,
            Arc::new(ManualClock::new(Timestamp::from_unix_ms(0))),
        )
        .await
        .unwrap();
        let mut stream = TcpStream::connect(receiver.tcp_addr().unwrap())
            .await
            .unwrap();
        stream
            .write_all(b"<13>1\n<13>2\n<13>3\n<13>4\n")
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while receiver.dropped() < 2 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert!(matches!(next(&mut rx).await, Received::Message { .. }));
        receiver.stop().await;
    }

    #[tokio::test]
    async fn a_full_queue_still_delivers_the_connection_close() {
        let config = ReceiverConfig {
            queue: 1,
            ..config()
        };
        let (receiver, mut rx) = Receiver::bind(
            &config,
            Arc::new(ManualClock::new(Timestamp::from_unix_ms(0))),
        )
        .await
        .unwrap();
        let mut stream = TcpStream::connect(receiver.tcp_addr().unwrap())
            .await
            .unwrap();
        // One message fills the queue; the next is dropped and the sender then closes.
        stream.write_all(b"<13>a: one\n<13>a: two\n").await.unwrap();
        drop(stream);
        let Received::Message { message, .. } = next(&mut rx).await else {
            panic!("the first message");
        };
        assert_eq!(message.entry.message, "one");
        let closed = tokio::time::timeout(Duration::from_secs(5), next(&mut rx))
            .await
            .expect("the close arrives once the queue has room");
        assert!(
            matches!(closed, Received::Closed { .. }),
            "a close after the message: {closed:?}"
        );
        receiver.stop().await;
    }

    #[tokio::test]
    async fn the_query_log_leaves_room_for_other_messages() {
        let config = ReceiverConfig {
            queue: 8,
            query_burst: 100,
            ..config()
        };
        let (receiver, mut rx) = Receiver::bind(
            &config,
            Arc::new(ManualClock::new(Timestamp::from_unix_ms(0))),
        )
        .await
        .unwrap();
        let mut stream = TcpStream::connect(receiver.tcp_addr().unwrap())
            .await
            .unwrap();
        let mut flood = String::new();
        for serial in 1..=20 {
            writeln!(
                flood,
                "<30>dnsmasq[9]: {serial} 10.0.0.2/1 query[A] a.example from 10.0.0.2"
            )
            .unwrap();
        }
        flood.push_str("<30>netifd: Interface 'wan' is now up\n");
        stream.write_all(flood.as_bytes()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while receiver.dropped() < 16 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let mut programs = Vec::new();
        for _ in 0..5 {
            let Received::Message { message, .. } = next(&mut rx).await else {
                panic!("a message")
            };
            programs.push(message.entry.program.unwrap_or_default());
        }
        assert_eq!(
            programs,
            ["dnsmasq", "dnsmasq", "dnsmasq", "dnsmasq", "netifd"]
        );
        assert!(rx.try_recv().is_err());
        receiver.stop().await;
    }

    #[test]
    fn senders_get_their_rate_and_burst() {
        let mut limiter = Limiter::new(10, 3);
        let a = IpAddr::from([10, 0, 0, 1]);
        let b = IpAddr::from([10, 0, 0, 2]);
        let start = Instant::now();
        let allowed = (0..5).filter(|_| limiter.allow(a, start)).count();
        assert_eq!(allowed, 3);
        // Another sender has its own bucket.
        assert!(limiter.allow(b, start));
        // 10 per second: one more after 100 ms.
        let later = start + Duration::from_millis(100);
        assert!(limiter.allow(a, later));
        assert!(!limiter.allow(a, later));
        assert!(!limiter.has_token(a, later));
        let refilled = later + Duration::from_secs(1);
        assert!(limiter.has_token(a, refilled));
    }

    #[test]
    fn the_limiter_stays_bounded_under_spoofed_senders() {
        let mut limiter = Limiter::new(200, 2_000);
        let now = Instant::now();
        // Unique senders, all within one burst window: none refills to full.
        let count = u32::try_from(super::MAX_SENDERS * 2).unwrap();
        for index in 0..count {
            let high = u8::try_from(index >> 8).unwrap();
            let low = u8::try_from(index & 0xff).unwrap();
            let peer = IpAddr::from([10, 0, high, low]);
            assert!(limiter.allow(peer, now));
        }
        assert_eq!(limiter.len(), super::MAX_SENDERS);
        // The oldest sender was evicted; the newest is still known.
        assert!(!limiter.buckets.contains_key(&IpAddr::from([10, 0, 0, 0])));
        let newest = count - 1;
        let high = u8::try_from(newest >> 8).unwrap();
        let low = u8::try_from(newest & 0xff).unwrap();
        assert!(
            limiter
                .buckets
                .contains_key(&IpAddr::from([10, 0, high, low]))
        );
    }

    #[tokio::test]
    async fn tcp_peers_have_a_connection_cap() {
        let config = ReceiverConfig {
            max_connections_per_peer: 2,
            ..config()
        };
        let (receiver, mut rx) = Receiver::bind(
            &config,
            Arc::new(ManualClock::new(Timestamp::from_unix_ms(0))),
        )
        .await
        .unwrap();
        let mut first = TcpStream::connect(receiver.tcp_addr().unwrap())
            .await
            .unwrap();
        let mut second = TcpStream::connect(receiver.tcp_addr().unwrap())
            .await
            .unwrap();
        let mut third = TcpStream::connect(receiver.tcp_addr().unwrap())
            .await
            .unwrap();
        let mut buf = [0u8; 8];
        // The third is closed by the receiver (EOF).
        let closed = tokio::time::timeout(Duration::from_secs(5), third.read(&mut buf))
            .await
            .expect("the third connection is closed");
        assert!(matches!(closed, Ok(0) | Err(_)));
        first.write_all(b"<13>a: one\n").await.unwrap();
        second.write_all(b"<13>a: two\n").await.unwrap();
        let mut texts = Vec::new();
        for _ in 0..2 {
            let Received::Message { message, .. } = next(&mut rx).await else {
                panic!("a message");
            };
            texts.push(message.entry.message);
        }
        texts.sort();
        assert_eq!(texts, ["one", "two"]);
        receiver.stop().await;
    }

    #[tokio::test]
    async fn idle_tcp_connections_are_closed() {
        let config = ReceiverConfig {
            idle_timeout: Duration::from_millis(100),
            ..config()
        };
        let (receiver, mut rx) = Receiver::bind(
            &config,
            Arc::new(ManualClock::new(Timestamp::from_unix_ms(0))),
        )
        .await
        .unwrap();
        let mut stream = TcpStream::connect(receiver.tcp_addr().unwrap())
            .await
            .unwrap();
        stream.write_all(b"<13>a: one\n").await.unwrap();
        let Received::Message { connection, .. } = next(&mut rx).await else {
            panic!("a message");
        };
        let closed = tokio::time::timeout(Duration::from_secs(5), next(&mut rx))
            .await
            .expect("the idle connection closes");
        let Received::Closed {
            connection: closed_id,
            ..
        } = closed
        else {
            panic!("closed: {closed:?}");
        };
        assert_eq!(Some(closed_id), connection);
        receiver.stop().await;
    }

    #[tokio::test]
    async fn a_single_class_flood_is_rejected_before_parsing_and_leaves_the_other_class() {
        let config = ReceiverConfig {
            rate: 1,
            burst: 2,
            query_rate: 1,
            query_burst: 2,
            queue: 32,
            ..config()
        };
        let (receiver, mut rx) = Receiver::bind(
            &config,
            Arc::new(ManualClock::new(Timestamp::from_unix_ms(0))),
        )
        .await
        .unwrap();
        let mut stream = TcpStream::connect(receiver.tcp_addr().unwrap())
            .await
            .unwrap();
        let mut flood = String::new();
        for n in 0..10 {
            writeln!(flood, "<13>a: flood {n}").unwrap();
        }
        for serial in 1..=5 {
            writeln!(
                flood,
                "<30>dnsmasq[9]: {serial} 10.0.0.2/1 query[A] q{serial}.example from 10.0.0.2"
            )
            .unwrap();
        }
        stream.write_all(flood.as_bytes()).await.unwrap();
        // Two normal messages and two queries fit their own bursts; the rest of the normal
        // flood and queries are dropped before parsing.
        let mut delivered = Vec::new();
        for _ in 0..4 {
            let Received::Message { message, .. } = next(&mut rx).await else {
                panic!("a message");
            };
            delivered.push(message.entry.message);
        }
        assert_eq!(
            delivered,
            [
                "flood 0".to_owned(),
                "flood 1".to_owned(),
                "1 10.0.0.2/1 query[A] q1.example from 10.0.0.2".to_owned(),
                "2 10.0.0.2/1 query[A] q2.example from 10.0.0.2".to_owned(),
            ]
        );
        // Wait for the flood to finish dropping; parsing ran only for the four allowed ones.
        tokio::time::timeout(Duration::from_secs(5), async {
            while receiver.dropped() < 11 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            receiver.parse_calls(),
            4,
            "the parser was not called for rejected messages"
        );
        receiver.stop().await;
    }

    #[tokio::test]
    async fn a_query_flood_does_not_spend_the_normal_messages_budget() {
        let config = ReceiverConfig {
            rate: 10,
            burst: 10,
            query_rate: 1,
            query_burst: 1,
            queue: 32,
            ..config()
        };
        let (receiver, mut rx) = Receiver::bind(
            &config,
            Arc::new(ManualClock::new(Timestamp::from_unix_ms(0))),
        )
        .await
        .unwrap();
        let mut stream = TcpStream::connect(receiver.tcp_addr().unwrap())
            .await
            .unwrap();
        let mut flood = String::new();
        for serial in 1..=10 {
            writeln!(
                flood,
                "<30>dnsmasq[9]: {serial} 10.0.0.2/1 query[A] q{serial}.example from 10.0.0.2"
            )
            .unwrap();
        }
        flood.push_str("<30>netifd: Interface 'wan' is now up\n");
        stream.write_all(flood.as_bytes()).await.unwrap();
        let mut messages = Vec::new();
        for _ in 0..2 {
            let Received::Message { message, .. } = next(&mut rx).await else {
                panic!("a message");
            };
            messages.push(message.entry.message);
        }
        assert_eq!(
            messages,
            [
                "1 10.0.0.2/1 query[A] q1.example from 10.0.0.2",
                "Interface 'wan' is now up"
            ]
        );
        assert_eq!(receiver.parse_calls(), 2);
        receiver.stop().await;
    }

    #[tokio::test]
    async fn rejected_packets_bound_the_pre_scan_and_a_full_queue_skips_it() {
        let limited = ReceiverConfig {
            rate: 1,
            burst: 1,
            query_rate: 1,
            query_burst: 1,
            queue: 4,
            ..config()
        };
        let (receiver, mut rx) = Receiver::bind(
            &limited,
            Arc::new(ManualClock::new(Timestamp::from_unix_ms(0))),
        )
        .await
        .unwrap();
        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = receiver.udp_addr().unwrap();
        let first = b"<13>a: one";
        udp.send_to(first, addr).await.unwrap();
        let Received::Message { message, .. } = next(&mut rx).await else {
            panic!("a message");
        };
        assert_eq!(message.entry.message, "one");
        let scanned = receiver.pre_scan_bytes();
        assert_eq!(scanned, first.len() as u64);
        // The sender's normal rate is spent: a maximum-size datagram is rejected after looking
        // at only the short pre-scan prefix.
        udp.send_to(&vec![b'x'; 60_000], addr).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while receiver.dropped() == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            receiver.pre_scan_bytes() - scanned,
            u64::try_from(super::PRE_SCAN).unwrap()
        );
        receiver.stop().await;

        // A full queue also rejects before the pre-scan.
        let small = ReceiverConfig {
            queue: 1,
            rate: 100,
            burst: 100,
            ..config()
        };
        let (receiver, _rx) = Receiver::bind(
            &small,
            Arc::new(ManualClock::new(Timestamp::from_unix_ms(0))),
        )
        .await
        .unwrap();
        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = receiver.udp_addr().unwrap();
        udp.send_to(b"<13>a: one", addr).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while receiver.parse_calls() == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let scanned = receiver.pre_scan_bytes();
        udp.send_to(&vec![b'x'; 60_000], addr).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while receiver.dropped() == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(receiver.pre_scan_bytes(), scanned);
        receiver.stop().await;

        // When a payload is scanned, at most PRE_SCAN bytes of it are.
        let (receiver, mut rx) = Receiver::bind(
            &ReceiverConfig {
                rate: 100,
                burst: 100,
                queue: 4,
                ..config()
            },
            Arc::new(ManualClock::new(Timestamp::from_unix_ms(0))),
        )
        .await
        .unwrap();
        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        udp.send_to(&vec![b'x'; 60_000], receiver.udp_addr().unwrap())
            .await
            .unwrap();
        assert!(matches!(next(&mut rx).await, Received::Message { .. }));
        assert_eq!(
            receiver.pre_scan_bytes(),
            u64::try_from(super::PRE_SCAN).unwrap()
        );
        receiver.stop().await;
    }

    #[test]
    fn pre_parse_classifies_query_log_lines_by_program_and_format() {
        let query = |line: &str| super::looks_like_query(line.as_bytes());
        for line in [
            "<30>dnsmasq[9]: 1 10.0.0.2/1 query[A] a.example from 10.0.0.2",
            "<30>dnsmasq[9]: 7 127.0.0.1/1 /etc/hosts localhost is 127.0.0.1",
            "<30>dnsmasq[9]: /etc/hosts localhost is 127.0.0.1",
            "<30>dnsmasq[9]: query[AAAA] example.com from 192.168.1.20",
            "<30>dnsmasq[9]: forwarded example.com to 1.1.1.1",
            "<30>dnsmasq[9]: cached example.com is 1.2.3.4",
            "<30>dnsmasq[9]: config ads.test is NXDOMAIN",
            "<30>dnsmasq[9]: DHCP laptop.lan is 192.168.1.30",
            "<30>dnsmasq[9]: reply example.com is 1.2.3.4",
            "<30>Oct 29 03:40:30 host dnsmasq[9]: 1 10.0.0.2/1 query[A] a.example from 10.0.0.2",
            "<30>Nov  1 09:05:01 [1793533501.123] ap-hall dnsmasq[9]: query[A] a.example from 10.0.0.2",
            "<30>1 2026-11-01T09:05:01Z host dnsmasq 4321 ID - query[A] a.example from 10.0.0.2",
            "<30>Oct 29 03:40:30 host dnsmasq[9]: /etc/hosts localhost is 127.0.0.1",
        ] {
            assert!(query(line), "{line}");
        }
        for line in [
            "<30>dnsmasq[9]: started, version 2.93 cachesize 150",
            "<30>dnsmasq[9]: reading /etc/hosts - 8 names",
            "<30>dnsmasq[9]: DHCPACK(br-lan) 192.168.1.20 02:00:00:00:10:01 laptop",
            "<30>dnsmasq[9]: note dnsmasq query[A] a.example from 10.0.0.2",
            "<30>dnsmasq[9]: hello /etc/hosts localhost is 127.0.0.1",
            "<13>netifd: something dnsmasq query[A] a.example from 10.0.0.2",
            "<13>odhcpd[9]: 1 10.0.0.2/1 query[A] a.example from 10.0.0.2",
            "<30>1 2026-11-01T09:05:01Z host other 4321 ID - query[A] a.example from 10.0.0.2",
            "<30>dnsmasq-dhcp[9]: DHCPACK(br-lan) 192.168.1.20 laptop",
            // The extra prefix with a query line missing its words is not a query-log line in
            // the parser either.
            "<30>dnsmasq[9]: 1 10.0.0.2/1 query[A]",
        ] {
            assert!(!query(line), "{line}");
        }
    }

    #[tokio::test]
    async fn path_answer_queries_spend_the_query_budget_and_other_programs_the_normal_budget() {
        let config = ReceiverConfig {
            rate: 10,
            burst: 10,
            query_rate: 1,
            query_burst: 1,
            queue: 32,
            ..config()
        };
        let (receiver, mut rx) = Receiver::bind(
            &config,
            Arc::new(ManualClock::new(Timestamp::from_unix_ms(0))),
        )
        .await
        .unwrap();
        let mut stream = TcpStream::connect(receiver.tcp_addr().unwrap())
            .await
            .unwrap();
        let mut flood = String::new();
        for serial in 1..=10 {
            writeln!(
                flood,
                "<30>dnsmasq[9]: {serial} 127.0.0.1/1 /etc/hosts h{serial} is 127.0.0.1"
            )
            .unwrap();
        }
        flood.push_str("<13>logger: a message mentioning dnsmasq query[A] is not a query\n");
        stream.write_all(flood.as_bytes()).await.unwrap();
        let mut messages = Vec::new();
        for _ in 0..2 {
            let Received::Message { message, .. } = next(&mut rx).await else {
                panic!("a message");
            };
            messages.push(message.entry.message);
        }
        assert_eq!(
            messages,
            [
                "1 127.0.0.1/1 /etc/hosts h1 is 127.0.0.1".to_owned(),
                "a message mentioning dnsmasq query[A] is not a query".to_owned()
            ]
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            while receiver.dropped() < 9 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            receiver.parse_calls(),
            2,
            "both rejected path queries and the false query guess were not parsed"
        );
        receiver.stop().await;
    }

    #[tokio::test]
    async fn a_panicking_connection_task_releases_its_peer_slot() {
        let config = ReceiverConfig {
            max_connections_per_peer: 1,
            ..config()
        };
        let (receiver, mut rx) = Receiver::bind(
            &config,
            Arc::new(ManualClock::new(Timestamp::from_unix_ms(0))),
        )
        .await
        .unwrap();
        receiver.panic_next_connection();
        let first = TcpStream::connect(receiver.tcp_addr().unwrap())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while receiver.panic_count() == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        drop(first);
        let mut second = TcpStream::connect(receiver.tcp_addr().unwrap())
            .await
            .unwrap();
        second.write_all(b"<13>a: after panic\n").await.unwrap();
        let Received::Message { message, .. } = next(&mut rx).await else {
            panic!("the peer may connect again");
        };
        assert_eq!(message.entry.message, "after panic");
        receiver.stop().await;
    }
}
