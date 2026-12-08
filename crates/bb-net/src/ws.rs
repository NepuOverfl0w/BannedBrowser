//! WebSocket client (RFC 6455): the opening handshake as Fetch §7.1 "establish a WebSocket
//! connection" asks for it, framing (§5), and the closing handshake (§7).
//!
//! [`Client::websocket`] connects and returns an established [`Socket`]; [`Socket::run`]
//! then drives it on the caller's thread, taking [`Outgoing`] commands from a channel and
//! reporting [`Event`]s, until the connection is closed. [`handshake`] runs the opening
//! handshake over any [`Transport`] (a test harness's own connection, say).

use crate::cookies::CookieContext;
use crate::{http, CancelToken, Client, Headers, NetError, NetErrorKind, NetResult, Request};
use bb_url::Url;
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::time::{Duration, Instant};

/// RFC 6455 §1.3: the GUID appended to the key for `Sec-WebSocket-Accept`.
const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
/// The largest message accepted (a bigger one fails the connection with 1009, §7.4.1).
pub const MAX_MESSAGE: usize = 256 * 1024 * 1024;
const MAX_HEAD: usize = 64 * 1024;
/// After the request is written, the connection's socket is non-blocking: Windows leaves a
/// socket whose send or receive timed out (SO_SNDTIMEO, SO_RCVTIMEO) in an indeterminate
/// state that can lose data, so no read or write here ever times out. With nothing to do,
/// the loop sleeps a little, longer the longer it stays idle, up to this.
const MAX_IDLE: Duration = Duration::from_millis(10);
/// After sending a Close frame, how long to wait for the server's (§7.1.1, §7.1.2).
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
/// After both Close frames, how long to wait for the server to close the TCP connection
/// before the client does (§7.1.1: the server should close it first).
const LINGER: Duration = Duration::from_secs(1);

const OP_CONTINUATION: u8 = 0x0;
const OP_TEXT: u8 = 0x1;
const OP_BINARY: u8 = 0x2;
const OP_CLOSE: u8 = 0x8;
const OP_PING: u8 = 0x9;
const OP_PONG: u8 = 0xA;

/// A byte stream a WebSocket runs over.
pub trait Transport: Read + Write + Send {
    /// Read and write timeouts (`None`: block).
    fn set_timeout(&self, d: Option<Duration>) -> io::Result<()>;
    /// Non-blocking mode: reads and writes that can't proceed return `WouldBlock`.
    fn set_nonblocking(&self, on: bool) -> io::Result<()>;
    /// Close the connection (both directions).
    fn shutdown(&mut self);
}

impl Transport for TcpStream {
    fn set_timeout(&self, d: Option<Duration>) -> io::Result<()> {
        self.set_read_timeout(d)?;
        self.set_write_timeout(d)
    }
    fn set_nonblocking(&self, on: bool) -> io::Result<()> {
        TcpStream::set_nonblocking(self, on)
    }
    fn shutdown(&mut self) {
        let _ = TcpStream::shutdown(self, Shutdown::Both);
    }
}

impl Transport for http::Stream {
    fn set_timeout(&self, d: Option<Duration>) -> io::Result<()> {
        self.tcp().set_read_timeout(d)?;
        self.tcp().set_write_timeout(d)
    }
    fn set_nonblocking(&self, on: bool) -> io::Result<()> {
        self.tcp().set_nonblocking(on)
    }
    fn shutdown(&mut self) {
        if let http::Stream::Tls(t) = self {
            t.conn.send_close_notify();
            let _ = t.conn.complete_io(&mut t.sock);
        }
        let _ = self.tcp().shutdown(Shutdown::Both);
    }
}

/// What to connect to, and how.
#[derive(Debug, Clone)]
pub struct Handshake {
    /// A `ws:` or `wss:` URL.
    pub url: Url,
    /// Requested subprotocols (`Sec-WebSocket-Protocol`), in order.
    pub protocols: Vec<String>,
    /// The client's serialized origin (`Origin`, Fetch §3.1 "append a request Origin header").
    pub origin: String,
    /// Who asked, for SameSite cookie rules.
    pub cookie_context: CookieContext,
    /// Deadline for the connection and opening handshake.
    pub timeout: Duration,
    pub cancel: CancelToken,
}

impl Handshake {
    pub fn new(url: Url, origin: String) -> Self {
        Handshake {
            url,
            protocols: Vec::new(),
            origin,
            cookie_context: CookieContext::default(),
            timeout: Duration::from_secs(60),
            cancel: CancelToken::new(),
        }
    }

    /// The URL with its scheme mapped to http: or https: (Fetch §7.1 step 1).
    pub fn http_url(&self) -> NetResult<Url> {
        let scheme = match self.url.scheme() {
            "ws" => "http",
            "wss" => "https",
            other => {
                return Err(NetError::new(
                    NetErrorKind::UnsupportedScheme,
                    format!("{other}: is not a WebSocket scheme"),
                ))
            }
        };
        let href = self.url.href_without_fragment();
        let rest = &href[self.url.scheme().len()..];
        Url::parse(&format!("{scheme}{rest}"))
            .map_err(|e| NetError::new(NetErrorKind::InvalidUrl, e.to_string()))
    }
}

impl Handshake {
    /// `Basic` credentials from the URL's userinfo, if it has any (Fetch §4.6 step 8.12).
    pub fn authorization(&self) -> Option<String> {
        let url = &self.url;
        if url.username().is_empty() && url.password().is_empty() {
            return None;
        }
        let dec =
            |s: &str| String::from_utf8_lossy(&bb_url::percent::percent_decode(s.as_bytes())).into_owned();
        let cred = format!("{}:{}", dec(url.username()), dec(url.password()));
        Some(format!("Basic {}", crate::proxy::base64_encode(cred.as_bytes())))
    }
}

/// The established connection's negotiated state (§4.1, the server's handshake).
#[derive(Debug, Clone, Default)]
pub struct Established {
    /// The subprotocol the server chose ("" for none).
    pub protocol: String,
    /// The extensions in use (always "": none are offered).
    pub extensions: String,
    /// The server's handshake response fields.
    pub headers: Headers,
}

/// A command for a running socket.
#[derive(Debug)]
pub enum Outgoing {
    Text(String),
    Binary(Vec<u8>),
    /// Start the closing handshake (§7.1.2) with this status code and reason.
    Close(Option<u16>, Vec<u8>),
    /// Fail the connection (§7.1.7) without a closing handshake.
    Fail,
}

/// Something that happened on a running socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A complete message (§6.2); text is valid UTF-8.
    Message { text: bool, data: Vec<u8> },
    /// This many bytes of application data (one message's) went to the network.
    Sent(usize),
    /// The server started the closing handshake (§7.1.3).
    ClosingStarted,
    /// The connection is closed (§7.1.4); always the last event. `failed`: the client had
    /// to fail it (§7.1.7).
    Closed { clean: bool, code: u16, reason: Vec<u8>, failed: bool },
}

/// `Sec-WebSocket-Accept` for a key (§4.2.2 step 5.4).
pub fn accept_for(key: &str) -> String {
    crate::proxy::base64_encode(&bb_crypto::sha1(format!("{key}{GUID}").as_bytes()))
}

/// A fresh `Sec-WebSocket-Key`: 16 random bytes, base64 (§4.1, client requirement 7).
fn new_key() -> NetResult<String> {
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce)
        .map_err(|e| NetError::new(NetErrorKind::Io, format!("no randomness: {e}")))?;
    Ok(crate::proxy::base64_encode(&nonce))
}

fn failed(message: impl Into<String>) -> NetError {
    NetError::new(NetErrorKind::Protocol, message)
}

impl Client {
    /// Connect and run the opening handshake (Fetch §7.1 "establish a WebSocket connection":
    /// credentials included, no cache, no redirects, no referrer). Cookies come from this
    /// client's jar; URL credentials become `Authorization: Basic` (Fetch §4.6 step 8.12).
    /// The response's cookies are left to [`Client::store_websocket_cookies`], so the caller
    /// stores them when it announces the connection.
    pub fn websocket(&self, req: &Handshake) -> NetResult<(Socket, Established)> {
        let http_url = req.http_url()?;
        // Fetch §2.9 port blocking applies to the http(s) request.
        if bb_url::port::is_bad_port(&http_url) {
            return Err(NetError::new(NetErrorKind::Blocked, "request blocked: restricted port"));
        }
        let mut hreq = Request::get(http_url.clone());
        hreq.timeout = req.timeout;
        hreq.cancel = req.cancel.clone();
        let deadline = Instant::now() + req.timeout;
        let (stream, _, _) = http::open_stream(self, &hreq, deadline, true)?;
        let mut extra = Headers::new();
        if let Some(c) = self.cookies.cookie_header(&http_url, &req.cookie_context) {
            extra.set("Cookie", &c);
        }
        if let Some(a) = req.authorization() {
            extra.set("Authorization", &a);
        }
        if self.config.do_not_track {
            extra.set("DNT", "1");
            extra.set("Sec-GPC", "1");
        }
        handshake(Box::new(stream), req, self.config.user_agent(), &extra, &mut |_| {})
    }

    /// Store the cookies of an established connection's handshake response (`headers`, from
    /// [`Established::headers`]).
    pub fn store_websocket_cookies(&self, req: &Handshake, headers: &Headers) {
        let Ok(http_url) = req.http_url() else { return };
        for v in headers.get_all("set-cookie") {
            self.cookies.store(&http_url, v, &req.cookie_context);
        }
    }
}

/// Run the opening handshake over `t` (RFC 6455 §4.1). `extra`: more request fields
/// (Cookie, Authorization). `on_response` sees the server's fields before they are checked
/// (cookies are stored from any response, Fetch §4.6).
pub fn handshake(
    mut t: Box<dyn Transport>,
    req: &Handshake,
    user_agent: &str,
    extra: &Headers,
    on_response: &mut dyn FnMut(&Headers),
) -> NetResult<(Socket, Established)> {
    let http_url = req.http_url()?;
    let deadline = Instant::now() + req.timeout;
    let key = new_key()?;
    let mut head = Headers::new();
    head.set("Host", &http_url.host_with_port());
    head.set("Upgrade", "websocket");
    head.set("Connection", "Upgrade");
    head.set("Sec-WebSocket-Key", &key);
    head.set("Sec-WebSocket-Version", "13");
    head.set("Origin", &req.origin);
    if !req.protocols.is_empty() {
        head.set("Sec-WebSocket-Protocol", &req.protocols.join(", "));
    }
    head.set("User-Agent", user_agent);
    // Fetch §4.6 step 8.17: cache mode "no-store".
    head.set("Pragma", "no-cache");
    head.set("Cache-Control", "no-cache");
    for (k, v) in extra.iter() {
        head.set(k, v);
    }
    let mut bytes = format!("GET {} HTTP/1.1\r\n", http_url.request_target()).into_bytes();
    for (k, v) in head.iter() {
        let value = crate::headers::encode_value(v).ok_or_else(|| failed("non-byte request header value"))?;
        bytes.extend_from_slice(k.as_bytes());
        bytes.extend_from_slice(b": ");
        bytes.extend_from_slice(&value);
        bytes.extend_from_slice(b"\r\n");
    }
    bytes.extend_from_slice(b"\r\n");
    // A write that times out fails the handshake, so its indeterminate socket isn't used.
    t.set_timeout(Some(deadline.saturating_duration_since(Instant::now()).max(MAX_IDLE)))
        .map_err(http::io_err)?;
    t.write_all(&bytes).map_err(http::io_err)?;
    t.flush().map_err(http::io_err)?;

    // Read the response head; bytes after it are already frames.
    t.set_timeout(None).map_err(http::io_err)?;
    t.set_nonblocking(true).map_err(http::io_err)?;
    let mut input = Vec::new();
    let mut chunk = [0u8; 4096];
    let end = loop {
        if let Some(i) = input.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if input.len() > MAX_HEAD {
            return Err(failed("the WebSocket handshake response is too long"));
        }
        if req.cancel.is_cancelled() {
            return Err(NetError::new(NetErrorKind::Cancelled, "cancelled"));
        }
        if Instant::now() > deadline {
            return Err(NetError::new(NetErrorKind::Timeout, "the server took too long to respond"));
        }
        match t.read(&mut chunk) {
            Ok(0) => return Err(NetError::new(NetErrorKind::Connect, "the server closed the connection")),
            Ok(n) => input.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(1)),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(http::io_err(e)),
        }
    };
    let (status, headers) =
        parse_head(&input[..end]).ok_or_else(|| failed("malformed handshake response"))?;
    on_response(&headers);
    let established = check_response(status, &headers, &key, &req.protocols)?;
    input.drain(..end);
    Ok((Socket::new(t, input), established))
}

/// The status code and fields of an HTTP/1.1 response head.
fn parse_head(head: &[u8]) -> Option<(u16, Headers)> {
    let text: String = head.iter().map(|&b| b as char).collect();
    let mut lines = text.split("\r\n");
    let status_line = lines.next()?;
    let mut parts = status_line.splitn(3, ' ');
    if !parts.next()?.starts_with("HTTP/1.") {
        return None;
    }
    let status = parts.next()?.parse().ok()?;
    let mut headers = Headers::new();
    for line in lines.filter(|l| !l.is_empty()) {
        let (name, value) = line.split_once(':')?;
        headers.append(name.trim(), value.trim_matches([' ', '\t']));
    }
    Some((status, headers))
}

/// RFC 6455 §4.1 "the client MUST validate the server's response", with Fetch §7.1's
/// subprotocol rule.
fn check_response(status: u16, h: &Headers, key: &str, protocols: &[String]) -> NetResult<Established> {
    if status != 101 {
        return Err(failed(format!("the server answered the WebSocket handshake with {status}")));
    }
    if !h.get_combined("upgrade").is_some_and(|v| v.trim().eq_ignore_ascii_case("websocket")) {
        return Err(failed("the handshake response's Upgrade is not websocket"));
    }
    if !h.has_token("connection", "upgrade") {
        return Err(failed("the handshake response's Connection has no upgrade"));
    }
    if h.get_combined("sec-websocket-accept").as_deref().map(str::trim) != Some(accept_for(key).as_str()) {
        return Err(failed("the handshake response's Sec-WebSocket-Accept is wrong"));
    }
    // No extensions are offered, so any in the response fails the connection.
    if h.get_combined("sec-websocket-extensions").is_some_and(|v| !v.trim().is_empty()) {
        return Err(failed("the server chose an extension that was not offered"));
    }
    let protocol = h.get_combined("sec-websocket-protocol").map(|v| v.trim().to_string());
    match &protocol {
        Some(p) if !p.is_empty() && !protocols.iter().any(|q| q == p) => {
            return Err(failed(format!("the server chose subprotocol {p:?}, which was not offered")))
        }
        None if !protocols.is_empty() => {
            return Err(failed("the server chose none of the offered subprotocols"))
        }
        Some(p) if p.is_empty() && !protocols.is_empty() => {
            return Err(failed("the server chose none of the offered subprotocols"))
        }
        _ => {}
    }
    Ok(Established { protocol: protocol.unwrap_or_default(), extensions: String::new(), headers: h.clone() })
}

/// One frame as received (§5.2).
#[derive(Debug, PartialEq, Eq)]
struct Frame {
    fin: bool,
    opcode: u8,
    payload: Vec<u8>,
}

/// Parse a server frame from the start of `buf`: `Ok(None)` if more bytes are needed,
/// `Err(code)` if the frame breaks the protocol (the status code to fail with).
fn parse_frame(buf: &[u8]) -> Result<Option<(Frame, usize)>, u16> {
    if buf.len() < 2 {
        return Ok(None);
    }
    let fin = buf[0] & 0x80 != 0;
    // §5.2: RSV1-3 must be 0 without a negotiated extension.
    if buf[0] & 0x70 != 0 {
        return Err(1002);
    }
    let opcode = buf[0] & 0x0f;
    // §5.1: a client must close the connection on a masked frame from the server.
    if buf[1] & 0x80 != 0 {
        return Err(1002);
    }
    let (len, header) = match buf[1] & 0x7f {
        126 => {
            if buf.len() < 4 {
                return Ok(None);
            }
            (u16::from_be_bytes([buf[2], buf[3]]) as u64, 4)
        }
        127 => {
            if buf.len() < 10 {
                return Ok(None);
            }
            let mut b = [0u8; 8];
            b.copy_from_slice(&buf[2..10]);
            let n = u64::from_be_bytes(b);
            // §5.2: the most significant bit must be 0.
            if n >> 63 != 0 {
                return Err(1002);
            }
            (n, 10)
        }
        n => (n as u64, 2),
    };
    // §5.5: control frames have payloads of at most 125 bytes and are not fragmented.
    if opcode & 0x8 != 0 && (len > 125 || !fin) {
        return Err(1002);
    }
    if len > MAX_MESSAGE as u64 {
        return Err(1009);
    }
    let len = len as usize;
    if buf.len() < header + len {
        return Ok(None);
    }
    Ok(Some((Frame { fin, opcode, payload: buf[header..header + len].to_vec() }, header + len)))
}

/// A client frame: final, masked with `mask` (§5.3).
fn encode_frame(opcode: u8, payload: &[u8], mask: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push(0x80 | opcode);
    match payload.len() {
        n @ 0..=125 => out.push(0x80 | n as u8),
        n @ 126..=0xffff => {
            out.push(0x80 | 126);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            out.push(0x80 | 127);
            out.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    out.extend_from_slice(&mask);
    out.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    out
}

/// §7.4: status codes a Close frame may carry (1012–1014 are registered since).
fn valid_received_code(code: u16) -> bool {
    matches!(code, 1000..=1003 | 1007..=1014 | 3000..=4999)
}

/// An established WebSocket connection.
pub struct Socket {
    t: Box<dyn Transport>,
    /// Received bytes not yet parsed into frames.
    input: Vec<u8>,
    /// Frame bytes queued for the network, and how many of them were written.
    out: Vec<u8>,
    out_pos: usize,
    /// Totals of bytes queued and written, and for each queued message, the total after
    /// its frame and its payload size (to report [`Event::Sent`]).
    queued: u64,
    written: u64,
    marks: VecDeque<(u64, usize)>,
    /// A fragmented message being received: its opcode and data so far.
    message: Option<(u8, Vec<u8>)>,
    sent_close: bool,
    received_close: Option<(u16, Vec<u8>)>,
    deadline: Option<Instant>,
}

impl Socket {
    fn new(t: Box<dyn Transport>, input: Vec<u8>) -> Self {
        Socket {
            t,
            input,
            out: Vec::new(),
            out_pos: 0,
            queued: 0,
            written: 0,
            marks: VecDeque::new(),
            message: None,
            sent_close: false,
            received_close: None,
            deadline: None,
        }
    }

    /// Drive the connection until it closes: send what `next` asks for, report what happens.
    /// `next` returns the next command (`Ok(None)`: none now); `Err(())` means the page
    /// went away, and the client closes with 1001 (going away) and reports nothing more.
    pub fn run(
        mut self,
        next: &mut dyn FnMut() -> Result<Option<Outgoing>, ()>,
        emit: &mut dyn FnMut(Event),
    ) {
        if self.t.set_nonblocking(true).is_err() {
            return self.close(emit);
        }
        if let Err(code) = self.process(emit) {
            return self.fail(Some(code), emit);
        }
        let mut buf = vec![0u8; 64 * 1024];
        let mut idle = Duration::ZERO;
        loop {
            let mut busy = false;
            loop {
                let command = next();
                busy |= matches!(command, Ok(Some(_)));
                match command {
                    Ok(Some(Outgoing::Text(s))) => self.queue_message(OP_TEXT, s.into_bytes()),
                    Ok(Some(Outgoing::Binary(b))) => self.queue_message(OP_BINARY, b),
                    Ok(Some(Outgoing::Close(code, reason))) => self.start_close(code, &reason),
                    Ok(Some(Outgoing::Fail)) => return self.fail(None, emit),
                    Ok(None) => break,
                    Err(()) => {
                        self.start_close(Some(1001), b"");
                        let _ = self.write_some(&mut |_| {});
                        self.t.shutdown();
                        return;
                    }
                }
            }
            match self.write_some(emit) {
                Ok(wrote) => busy |= wrote,
                Err(()) => return self.close(emit),
            }
            if self.deadline.is_some_and(|d| Instant::now() > d) {
                return self.close(emit);
            }
            match self.t.read(&mut buf) {
                Ok(0) => return self.close(emit),
                Ok(n) => {
                    busy = true;
                    self.input.extend_from_slice(&buf[..n]);
                    if let Err(code) = self.process(emit) {
                        return self.fail(Some(code), emit);
                    }
                }
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {}
                Err(_) => return self.close(emit),
            }
            if busy {
                idle = Duration::ZERO;
            } else {
                idle = (idle * 2).clamp(Duration::from_millis(1), MAX_IDLE);
                std::thread::sleep(idle);
            }
        }
    }

    fn queue_frame(&mut self, opcode: u8, payload: &[u8]) {
        let mut mask = [0u8; 4];
        // A predictable mask only weakens the cache-poisoning defence of §10.3; still send.
        let _ = getrandom::fill(&mut mask);
        let frame = encode_frame(opcode, payload, mask);
        self.queued += frame.len() as u64;
        self.out.extend_from_slice(&frame);
    }

    /// §6.1: send a data message (not after a Close frame, §5.5.1).
    fn queue_message(&mut self, opcode: u8, data: Vec<u8>) {
        if self.sent_close {
            return;
        }
        self.queue_frame(opcode, &data);
        self.marks.push_back((self.queued, data.len()));
    }

    /// §7.1.2: start the WebSocket closing handshake.
    fn start_close(&mut self, code: Option<u16>, reason: &[u8]) {
        if self.sent_close {
            return;
        }
        let code = code.or((!reason.is_empty()).then_some(1000));
        let mut payload = Vec::new();
        if let Some(c) = code {
            payload.extend_from_slice(&c.to_be_bytes());
            payload.extend_from_slice(reason);
        }
        self.queue_frame(OP_CLOSE, &payload);
        self.sent_close = true;
        if self.received_close.is_none() {
            self.deadline = Some(Instant::now() + CLOSE_TIMEOUT);
        }
    }

    /// Write what the transport takes now; whether any bytes went, Err if the connection
    /// broke.
    fn write_some(&mut self, emit: &mut dyn FnMut(Event)) -> Result<bool, ()> {
        let before = self.written;
        while self.out_pos < self.out.len() {
            let end = (self.out_pos + 64 * 1024).min(self.out.len());
            match self.t.write(&self.out[self.out_pos..end]) {
                Ok(0) => return Err(()),
                Ok(n) => {
                    self.out_pos += n;
                    self.written += n as u64;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return Err(()),
            }
        }
        match self.t.flush() {
            Err(e) if !matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {
                return Err(())
            }
            _ => {}
        }
        if self.out_pos == self.out.len() {
            self.out.clear();
            self.out_pos = 0;
        }
        while let Some(&(end, n)) = self.marks.front() {
            if end > self.written {
                break;
            }
            self.marks.pop_front();
            emit(Event::Sent(n));
        }
        Ok(self.written > before)
    }

    /// Handle every complete frame received so far.
    fn process(&mut self, emit: &mut dyn FnMut(Event)) -> Result<(), u16> {
        let mut pos = 0;
        while let Some((frame, used)) = parse_frame(&self.input[pos..])? {
            pos += used;
            self.handle(frame, emit)?;
        }
        self.input.drain(..pos);
        Ok(())
    }

    fn handle(&mut self, frame: Frame, emit: &mut dyn FnMut(Event)) -> Result<(), u16> {
        // §5.5.1: nothing more after the server's Close frame.
        if self.received_close.is_some() {
            return Ok(());
        }
        match frame.opcode {
            OP_CONTINUATION => {
                let Some((_, data)) = &mut self.message else { return Err(1002) };
                if data.len() + frame.payload.len() > MAX_MESSAGE {
                    return Err(1009);
                }
                data.extend_from_slice(&frame.payload);
                if frame.fin {
                    let (opcode, data) = self.message.take().unwrap_or_default();
                    deliver(opcode, data, emit)?;
                }
            }
            OP_TEXT | OP_BINARY => {
                // §5.4: a new message can't start inside a fragmented one.
                if self.message.is_some() {
                    return Err(1002);
                }
                if frame.fin {
                    deliver(frame.opcode, frame.payload, emit)?;
                } else {
                    self.message = Some((frame.opcode, frame.payload));
                }
            }
            OP_CLOSE => {
                // §5.5.1 and §7.1.5: the status code and the reason (UTF-8).
                let (code, reason) = match frame.payload.len() {
                    0 => (1005, Vec::new()),
                    1 => return Err(1002),
                    _ => {
                        let code = u16::from_be_bytes([frame.payload[0], frame.payload[1]]);
                        if !valid_received_code(code) {
                            return Err(1002);
                        }
                        let reason = frame.payload[2..].to_vec();
                        if std::str::from_utf8(&reason).is_err() {
                            return Err(1007);
                        }
                        (code, reason)
                    }
                };
                self.received_close = Some((code, reason));
                if !self.sent_close {
                    // §7.1.3: the server started the closing handshake; echo its code.
                    emit(Event::ClosingStarted);
                    self.start_close((code != 1005).then_some(code), b"");
                }
                self.deadline = Some(Instant::now() + LINGER);
            }
            OP_PING => {
                // §5.5.2: answer with a Pong carrying the same data.
                if !self.sent_close {
                    self.queue_frame(OP_PONG, &frame.payload);
                }
            }
            OP_PONG => {}
            _ => return Err(1002),
        }
        Ok(())
    }

    /// §7.1.7 "Fail the WebSocket Connection": send a Close frame with `code` if none was
    /// sent yet, then close the connection.
    fn fail(mut self, code: Option<u16>, emit: &mut dyn FnMut(Event)) {
        if let Some(code) = code {
            if !self.sent_close {
                self.start_close(Some(code), b"");
            }
            let until = Instant::now() + Duration::from_millis(200);
            while self.out_pos < self.out.len() && Instant::now() < until {
                match self.write_some(&mut |_| {}) {
                    Ok(true) => {}
                    Ok(false) => std::thread::sleep(Duration::from_millis(1)),
                    Err(()) => break,
                }
            }
        }
        self.t.shutdown();
        emit(Event::Closed { clean: false, code: 1006, reason: Vec::new(), failed: true });
    }

    /// §7.1.4 "The WebSocket Connection is Closed": closed cleanly if both Close frames went
    /// by; the close code is the server's (1006 if it sent none, §7.1.5).
    fn close(mut self, emit: &mut dyn FnMut(Event)) {
        self.t.shutdown();
        let clean = self.sent_close && self.received_close.is_some();
        let (code, reason) = self.received_close.take().unwrap_or((1006, Vec::new()));
        emit(Event::Closed { clean, code, reason, failed: false });
    }
}

/// §6.2: a complete message; text must be valid UTF-8 (§8.1).
fn deliver(opcode: u8, data: Vec<u8>, emit: &mut dyn FnMut(Event)) -> Result<(), u16> {
    let text = opcode == OP_TEXT;
    if text && std::str::from_utf8(&data).is_err() {
        return Err(1007);
    }
    emit(Event::Message { text, data });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::mpsc;

    fn commands(rx: mpsc::Receiver<Outgoing>) -> impl FnMut() -> Result<Option<Outgoing>, ()> {
        move || match rx.try_recv() {
            Ok(c) => Ok(Some(c)),
            Err(mpsc::TryRecvError::Empty) => Ok(None),
            Err(mpsc::TryRecvError::Disconnected) => Err(()),
        }
    }

    #[test]
    fn accept_key_matches_the_rfc_example() {
        // RFC 6455 §1.3.
        assert_eq!(accept_for("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    }

    #[test]
    fn frames_parse_and_encode() {
        // RFC 6455 §5.7 examples: an unmasked "Hello", and a fragmented one.
        let hello = [0x81, 0x05, 0x48, 0x65, 0x6c, 0x6c, 0x6f];
        let (f, used) = parse_frame(&hello).unwrap().unwrap();
        assert_eq!((f.fin, f.opcode, f.payload.as_slice(), used), (true, 1, &b"Hello"[..], 7));
        assert_eq!(parse_frame(&hello[..4]), Ok(None));
        let first = parse_frame(&[0x01, 0x03, 0x48, 0x65, 0x6c]).unwrap().unwrap().0;
        assert_eq!((first.fin, first.opcode), (false, 1));
        // The masked "Hello" a client sends.
        assert_eq!(
            encode_frame(1, b"Hello", [0x37, 0xfa, 0x21, 0x3d]),
            [0x81, 0x85, 0x37, 0xfa, 0x21, 0x3d, 0x7f, 0x9f, 0x4d, 0x51, 0x58]
        );
        // 256 bytes: 16-bit length; 64 KiB: 64-bit length.
        let mid = encode_frame(2, &[0; 256], [0; 4]);
        assert_eq!(mid[..4], [0x82, 0xfe, 0x01, 0x00]);
        let big = encode_frame(2, &[0; 65536], [0; 4]);
        assert_eq!(big[..10], [0x82, 0xff, 0, 0, 0, 0, 0, 1, 0, 0]);
        // Protocol errors: masked from the server, RSV bits, long or fragmented control.
        assert_eq!(parse_frame(&[0x81, 0x80, 0, 0, 0, 0]), Err(1002));
        assert_eq!(parse_frame(&[0xc1, 0x00]), Err(1002));
        assert_eq!(parse_frame(&[0x89, 0x7e, 0x00, 0x7e]), Err(1002));
        assert_eq!(parse_frame(&[0x09, 0x00]), Err(1002));
        assert_eq!(parse_frame(&[0x82, 0x7f, 0x80, 0, 0, 0, 0, 0, 0, 0]), Err(1002));
    }

    /// A server on a loopback socket: reads the handshake, answers with `respond(key)`, then
    /// runs `then` on the connection.
    fn server(
        respond: impl FnOnce(&str) -> String + Send + 'static,
        then: impl FnOnce(&mut TcpStream) + Send + 'static,
    ) -> (Url, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut head = Vec::new();
            let mut b = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                s.read_exact(&mut b).unwrap();
                head.push(b[0]);
            }
            let head = String::from_utf8(head).unwrap();
            let key = head.lines().find_map(|l| l.strip_prefix("Sec-WebSocket-Key: ")).unwrap().to_string();
            s.write_all(respond(&key).as_bytes()).unwrap();
            then(&mut s);
            head
        });
        (Url::parse(&format!("ws://127.0.0.1:{port}/chat?x=1")).unwrap(), handle)
    }

    fn ok_response(key: &str, extra: &str) -> String {
        format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n{extra}\r\n",
            accept_for(key)
        )
    }

    fn connect(url: Url, protocols: &[&str]) -> NetResult<(Socket, Established)> {
        let mut req = Handshake::new(url.clone(), "https://example.test".into());
        req.protocols = protocols.iter().map(|p| p.to_string()).collect();
        req.timeout = Duration::from_secs(10);
        let host = url.host().unwrap().connect_name();
        let tcp = TcpStream::connect((host.as_str(), url.port().unwrap())).unwrap();
        handshake(Box::new(tcp), &req, "test", &Headers::new(), &mut |_| {})
    }

    /// Read one masked client frame; returns (opcode, unmasked payload).
    fn read_client_frame(s: &mut TcpStream) -> (u8, Vec<u8>) {
        let mut h = [0u8; 2];
        s.read_exact(&mut h).unwrap();
        assert_eq!(h[1] & 0x80, 0x80, "client frames are masked");
        let len = match h[1] & 0x7f {
            126 => {
                let mut b = [0u8; 2];
                s.read_exact(&mut b).unwrap();
                u16::from_be_bytes(b) as usize
            }
            127 => {
                let mut b = [0u8; 8];
                s.read_exact(&mut b).unwrap();
                u64::from_be_bytes(b) as usize
            }
            n => n as usize,
        };
        let mut mask = [0u8; 4];
        s.read_exact(&mut mask).unwrap();
        let mut payload = vec![0u8; len];
        s.read_exact(&mut payload).unwrap();
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= mask[i % 4];
        }
        (h[0] & 0x0f, payload)
    }

    #[test]
    fn handshake_echo_and_clean_close() {
        let (url, srv) = server(
            |key| ok_response(key, "Sec-WebSocket-Protocol: chat\r\n"),
            |s| {
                // Frames may follow the handshake response at once: a fragmented text
                // message with a ping in the middle.
                s.write_all(&[0x01, 0x02, b'h', b'i', 0x89, 0x01, b'p', 0x80, 0x01, b'!']).unwrap();
                assert_eq!(read_client_frame(s), (OP_PONG, b"p".to_vec()));
                let (op, data) = read_client_frame(s);
                assert_eq!((op, data.as_slice()), (OP_BINARY, &[1u8, 2, 3][..]));
                s.write_all(&[0x82, 0x03, 1, 2, 3]).unwrap();
                // The client closes; answer and close the TCP connection.
                let (op, data) = read_client_frame(s);
                assert_eq!((op, data.as_slice()), (OP_CLOSE, &[0x0b, 0xb8, b'b', b'y', b'e'][..]));
                s.write_all(&[0x88, 0x05, 0x0b, 0xb8, b'b', b'y', b'e']).unwrap();
            },
        );
        let (socket, est) = connect(url, &["chat", "superchat"]).unwrap();
        assert_eq!(est.protocol, "chat");
        let (tx, rx) = mpsc::channel();
        let mut events = Vec::new();
        let mut emit = |e: Event| {
            match &e {
                Event::Message { text: true, .. } => tx.send(Outgoing::Binary(vec![1, 2, 3])).unwrap(),
                Event::Message { text: false, .. } => {
                    tx.send(Outgoing::Close(Some(3000), b"bye".to_vec())).unwrap()
                }
                _ => {}
            }
            events.push(e);
        };
        socket.run(&mut commands(rx), &mut emit);
        let head = srv.join().unwrap();
        assert!(head.starts_with("GET /chat?x=1 HTTP/1.1\r\n"), "{head}");
        assert!(head.contains("Sec-WebSocket-Protocol: chat, superchat\r\n"));
        assert!(head.contains("Origin: https://example.test\r\n"));
        assert!(head.contains("Sec-WebSocket-Version: 13\r\n"));
        assert_eq!(
            events,
            [
                Event::Message { text: true, data: b"hi!".to_vec() },
                Event::Sent(3),
                Event::Message { text: false, data: vec![1, 2, 3] },
                Event::Closed { clean: true, code: 3000, reason: b"bye".to_vec(), failed: false },
            ]
        );
    }

    #[test]
    fn server_close_is_echoed() {
        let (url, srv) = server(
            |key| ok_response(key, ""),
            |s| {
                s.write_all(&[0x88, 0x02, 0x03, 0xe8]).unwrap();
                assert_eq!(read_client_frame(s), (OP_CLOSE, vec![0x03, 0xe8]));
            },
        );
        let (socket, _) = connect(url, &[]).unwrap();
        let (_tx, rx) = mpsc::channel();
        let mut events = Vec::new();
        socket.run(&mut commands(rx), &mut |e| events.push(e));
        srv.join().unwrap();
        assert_eq!(
            events,
            [Event::ClosingStarted, Event::Closed { clean: true, code: 1000, reason: vec![], failed: false }]
        );
    }

    #[test]
    fn bad_frames_and_abrupt_closes() {
        // Invalid UTF-8 in a text message fails the connection with 1007.
        let (url, srv) = server(
            |key| ok_response(key, ""),
            |s| {
                s.write_all(&[0x81, 0x02, 0xc3, 0x28]).unwrap();
                assert_eq!(read_client_frame(s), (OP_CLOSE, vec![0x03, 0xef]));
            },
        );
        let (socket, _) = connect(url, &[]).unwrap();
        let (_tx, rx) = mpsc::channel();
        let mut events = Vec::new();
        socket.run(&mut commands(rx), &mut |e| events.push(e));
        srv.join().unwrap();
        assert_eq!(events, [Event::Closed { clean: false, code: 1006, reason: vec![], failed: true }]);

        // The server drops the connection without a Close frame: 1006, not clean, not failed.
        let (url, srv) = server(|key| ok_response(key, ""), |_| {});
        let (socket, _) = connect(url, &[]).unwrap();
        let (_tx, rx) = mpsc::channel();
        let mut events = Vec::new();
        srv.join().unwrap();
        socket.run(&mut commands(rx), &mut |e| events.push(e));
        assert_eq!(events, [Event::Closed { clean: false, code: 1006, reason: vec![], failed: false }]);
    }

    #[test]
    fn bad_handshakes_fail() {
        let cases: Vec<(Box<dyn FnOnce(&str) -> String + Send>, &[&str])> = vec![
            (Box::new(|_| "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".into()), &[]),
            (Box::new(|_| ok_response("wrong", "")), &[]),
            (Box::new(|k| ok_response(k, "Sec-WebSocket-Extensions: permessage-deflate\r\n")), &[]),
            (Box::new(|k| ok_response(k, "Sec-WebSocket-Protocol: other\r\n")), &["chat"]),
            (Box::new(|k| ok_response(k, "Sec-WebSocket-Protocol: chat\r\n")), &[]),
            (Box::new(|k| ok_response(k, "")), &["chat"]),
            (Box::new(|k| ok_response(k, "").replace("Upgrade: websocket", "Upgrade: h2c")), &[]),
        ];
        for (respond, protocols) in cases {
            let (url, srv) = server(respond, |_| {});
            assert!(connect(url, protocols).is_err());
            srv.join().unwrap();
        }
    }

    #[test]
    fn websocket_urls_map_to_http() {
        let h = Handshake::new(Url::parse("wss://example.test:8443/a?b#c").unwrap(), String::new());
        assert_eq!(h.http_url().unwrap().href(), "https://example.test:8443/a?b");
        let h = Handshake::new(Url::parse("ws://example.test/").unwrap(), String::new());
        assert_eq!(h.http_url().unwrap().href(), "http://example.test/");
        let h = Handshake::new(Url::parse("ftp://example.test/").unwrap(), String::new());
        assert!(h.http_url().is_err());
    }
}
