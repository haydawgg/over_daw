//! Loopback Streamable HTTP server for live OverDAW hosting and `--mcp-stdio`
//! client bridge for standard CLI MCP hosts.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::protocol::{JsonRpcRequest, JsonRpcResponse, handle_stateless};
use crate::{
    DiscoveryInfo, default_discovery_path, discovery_snapshot, generate_session_token,
    heal_discovery_if_unchanged, read_discovery_file, remove_discovery_file_if_matches,
    write_discovery_file,
};

const MAX_HTTP_HEADER_BYTES: usize = 32 * 1024;
const MAX_HTTP_BODY_BYTES: usize = 4 * 1024 * 1024;
const MAX_HTTP_WORKERS: usize = 16;
const HTTP_IO_TIMEOUT: Duration = Duration::from_secs(10);
/// Time one whole request (headers and body) may take to arrive.
const HTTP_REQUEST_DEADLINE: Duration = Duration::from_secs(30);
/// A chunk-size or trailer line of a chunked body.
const MAX_CHUNK_LINE_BYTES: usize = 1024;
const DISPATCH_TIMEOUT: Duration = Duration::from_secs(75);
const DISCOVERY_GUARD_INTERVAL: Duration = Duration::from_millis(500);
// Windows may wait for loopback SYN retries before surfacing a refusal.
// Probe outside the write lock; a slow probe never holds up another publisher.
#[cfg(windows)]
const DISCOVERY_PROBE_TIMEOUT: Duration = Duration::from_secs(3);
#[cfg(not(windows))]
const DISCOVERY_PROBE_TIMEOUT: Duration = Duration::from_millis(200);

/// Live MCP request forwarded from the HTTP worker to the UI main loop.
pub struct LiveRpcEnvelope {
    pub request: JsonRpcRequest,
    pub reply_tx: mpsc::Sender<Option<JsonRpcResponse>>,
    deadline: Instant,
    claimed: Arc<AtomicBool>,
    server_stopped: Arc<AtomicBool>,
}

impl LiveRpcEnvelope {
    /// Cheap check before scheduling slow preparation. Only try_start grants
    /// permission to actually execute the request.
    #[must_use]
    pub fn is_pending(&self) -> bool {
        !self.server_stopped.load(Ordering::Acquire)
            && Instant::now() < self.deadline
            && !self.claimed.load(Ordering::Acquire)
    }

    /// Call once immediately before execution, or after side-effect-free worker
    /// preparation just before committing. Drop the envelope if this returns false.
    #[must_use]
    pub fn try_start(&self) -> bool {
        self.is_pending() && !self.claimed.swap(true, Ordering::AcqRel)
    }
}

/// Running loopback Streamable HTTP MCP server owned by the desktop app.
pub struct LiveHttpServer {
    addr: SocketAddr,
    token: String,
    discovery_path: Option<PathBuf>,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
    discovery_guard: Option<JoinHandle<()>>,
}

impl LiveHttpServer {
    /// Starts the loopback MCP server on `127.0.0.1:0` (or `requested_port`), publishing
    /// a bearer-authenticated discovery file when `discovery_path` is `Some`.
    pub fn start(
        requested_port: Option<u16>,
        discovery_path: Option<PathBuf>,
        rpc_tx: mpsc::Sender<LiveRpcEnvelope>,
        wake_ui: Arc<dyn Fn() + Send + Sync>,
    ) -> io::Result<Self> {
        let bind_addr = SocketAddr::from(([127, 0, 0, 1], requested_port.unwrap_or(0)));
        // A blocking accept answers a request the moment it arrives; `Drop`
        // wakes it to stop.
        let listener = TcpListener::bind(bind_addr)?;
        let addr = listener.local_addr()?;
        let token = generate_session_token()?;
        let own = DiscoveryInfo {
            pid: std::process::id(),
            port: addr.port(),
            token: token.clone(),
            started_epoch_secs: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        };

        if let Some(path) = &discovery_path {
            write_discovery_file(path, &own)?;
        }

        let stop = Arc::new(AtomicBool::new(false));
        let discovery_guard = match &discovery_path {
            Some(path) => {
                let path = path.clone();
                let guard_stop = Arc::clone(&stop);
                match thread::Builder::new()
                    .name("overdaw-mcp-discovery".to_owned())
                    .spawn(move || discovery_guard_loop(path, own, guard_stop))
                {
                    Ok(handle) => Some(handle),
                    Err(err) => {
                        if let Some(path) = &discovery_path {
                            let _ =
                                remove_discovery_file_if_matches(path, std::process::id(), &token);
                        }
                        return Err(err);
                    }
                }
            }
            None => None,
        };
        let stop_flag = Arc::clone(&stop);
        let auth_token = token.clone();
        let join = match thread::Builder::new()
            .name("overdaw-mcp-http".to_owned())
            .spawn(move || {
                accept_loop(listener, stop_flag, auth_token, rpc_tx, wake_ui);
            }) {
            Ok(join) => join,
            Err(err) => {
                stop.store(true, Ordering::Release);
                if let Some(guard) = discovery_guard {
                    let _ = guard.join();
                }
                if let Some(path) = &discovery_path {
                    let _ = remove_discovery_file_if_matches(path, std::process::id(), &token);
                }
                return Err(err);
            }
        };

        Ok(Self {
            addr,
            token,
            discovery_path,
            stop,
            join: Some(join),
            discovery_guard,
        })
    }

    #[must_use]
    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    #[must_use]
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/mcp", self.addr.port())
    }

    #[must_use]
    pub fn token(&self) -> &str {
        &self.token
    }
}

impl Drop for LiveHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Stop the discovery guard before removing the file so it cannot
        // publish again after cleanup.
        if let Some(guard) = self.discovery_guard.take() {
            let _ = guard.join();
        }
        if let Some(path) = &self.discovery_path {
            let _ = remove_discovery_file_if_matches(path, std::process::id(), &self.token);
        }
        // Wake the blocked accept so the loop sees `stop`. If the wake-up
        // cannot connect, leave the thread to exit at its next connection
        // rather than hang the caller.
        let woke = connect_loopback(self.addr, Duration::from_secs(1)).is_ok();
        if let Some(join) = self.join.take()
            && woke
        {
            let _ = join.join();
        }
    }
}

/// Keeps the published discovery file pointing at this live server unless
/// another live window replaced it. An instance that publishes and is then
/// killed abruptly never runs `Drop`, so its entry would otherwise leave every
/// client pointed at a dead port while a healthy window is still running.
fn discovery_guard_loop(path: PathBuf, own: DiscoveryInfo, stop: Arc<AtomicBool>) {
    while !stop.load(Ordering::Acquire) {
        heal_discovery_file(&path, &own);
        let mut waited = Duration::ZERO;
        while waited < DISCOVERY_GUARD_INTERVAL && !stop.load(Ordering::Acquire) {
            let slice = Duration::from_millis(50);
            thread::sleep(slice);
            waited += slice;
        }
    }
}

fn heal_discovery_file(path: &Path, own: &DiscoveryInfo) {
    let _ = heal_discovery_with_probe(path, own, |port| {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        TcpStream::connect_timeout(&addr, DISCOVERY_PROBE_TIMEOUT).map(drop)
    });
}

fn heal_discovery_with_probe(
    path: &Path,
    own: &DiscoveryInfo,
    probe: impl FnOnce(u16) -> io::Result<()>,
) -> io::Result<()> {
    let observed = discovery_snapshot(path)?;
    if let Some(existing) = &observed {
        if existing == own {
            return Ok(());
        }
        // A timeout or other ambiguous probe failure isn't proof that a live
        // window is gone. Try again next interval instead of switching clients.
        match probe(existing.port) {
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {}
            _ => return Ok(()),
        }
    }
    heal_discovery_if_unchanged(path, observed.as_ref(), own)
}

struct WorkerGuard(Arc<AtomicUsize>);

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn try_acquire_worker(active: &Arc<AtomicUsize>) -> Option<WorkerGuard> {
    let mut current = active.load(Ordering::Acquire);
    while current < MAX_HTTP_WORKERS {
        match active.compare_exchange_weak(
            current,
            current + 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return Some(WorkerGuard(Arc::clone(active))),
            Err(observed) => current = observed,
        }
    }
    None
}

fn accept_loop(
    listener: TcpListener,
    stop: Arc<AtomicBool>,
    token: String,
    rpc_tx: mpsc::Sender<LiveRpcEnvelope>,
    wake_ui: Arc<dyn Fn() + Send + Sync>,
) {
    let active_workers = Arc::new(AtomicUsize::new(0));
    while !stop.load(Ordering::Acquire) {
        match listener.accept() {
            Ok(_) if stop.load(Ordering::Acquire) => break,
            Ok((mut stream, _peer)) => {
                let Some(guard) = try_acquire_worker(&active_workers) else {
                    let _ = stream.set_write_timeout(Some(Duration::from_millis(100)));
                    let _ = write_http_response(
                        &mut stream,
                        503,
                        "Service Unavailable",
                        "application/json",
                        br#"{"error":"too many concurrent MCP connections"}"#,
                    );
                    continue;
                };
                let token = token.clone();
                let rpc_tx = rpc_tx.clone();
                let wake_ui = Arc::clone(&wake_ui);
                let stop = Arc::clone(&stop);
                let _ = thread::Builder::new()
                    .name("overdaw-mcp-http".into())
                    .spawn(move || {
                        let _guard = guard;
                        let _ = handle_http_connection(
                            stream,
                            &token,
                            &rpc_tx,
                            &*wake_ui,
                            stop,
                            DISPATCH_TIMEOUT,
                        );
                    });
            }
            Err(_) => {
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

struct HttpRequest {
    method: String,
    path: String,
    host: Option<String>,
    auth: Option<String>,
    body: Vec<u8>,
}

fn handle_http_connection(
    mut stream: TcpStream,
    expected_token: &str,
    rpc_tx: &mpsc::Sender<LiveRpcEnvelope>,
    wake_ui: &(dyn Fn() + Send + Sync),
    server_stopped: Arc<AtomicBool>,
    dispatch_timeout: Duration,
) -> io::Result<()> {
    // macOS can inherit the listener's nonblocking mode on accept. Each
    // connection has its own worker and must wait for the next request chunk.
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(HTTP_IO_TIMEOUT))?;
    stream.set_write_timeout(Some(HTTP_IO_TIMEOUT))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let req = match read_http_request(&mut reader) {
        Ok(Some(req)) => req,
        Ok(None) => return Ok(()),
        Err(err) if err.kind() == io::ErrorKind::InvalidData => {
            let body = serde_json::to_vec(&json!({ "error": err.to_string() })).unwrap_or_default();
            return write_http_response(&mut stream, 400, "Bad Request", "application/json", &body);
        }
        Err(err) => return Err(err),
    };

    if !is_loopback_host(req.host.as_deref()) {
        return write_http_response(
            &mut stream,
            403,
            "Forbidden",
            "application/json",
            br#"{"error":"non-local Host header rejected"}"#,
        );
    }

    let provided_token = req
        .auth
        .as_deref()
        .and_then(|h| {
            h.strip_prefix("Bearer ")
                .or_else(|| h.strip_prefix("bearer "))
        })
        .map(str::trim);
    if server_stopped.load(Ordering::Acquire)
        || !provided_token
            .is_some_and(|tok| constant_time_eq(tok.as_bytes(), expected_token.as_bytes()))
    {
        return write_http_response(
            &mut stream,
            401,
            "Unauthorized",
            "application/json",
            br#"{"error":"missing or invalid bearer token"}"#,
        );
    }

    let path_only = req.path.split('?').next().unwrap_or(&req.path);
    if path_only == "/health" && req.method == "GET" {
        return write_http_response(
            &mut stream,
            200,
            "OK",
            "application/json",
            br#"{"ok":true}"#,
        );
    }
    if path_only != "/mcp" {
        return write_http_response(
            &mut stream,
            404,
            "Not Found",
            "application/json",
            br#"{"error":"not found"}"#,
        );
    }

    match req.method.as_str() {
        "GET" => write_http_response(
            &mut stream,
            405,
            "Method Not Allowed",
            "application/json",
            br#"{"error":"GET SSE stream not offered; use POST /mcp"}"#,
        ),
        "DELETE" => write_http_response(&mut stream, 200, "OK", "application/json", br#"{}"#),
        "POST" => {
            let rpc: JsonRpcRequest = match crate::protocol::parse_request(&req.body) {
                Ok(rpc) => rpc,
                Err(resp) => {
                    let bytes = serde_json::to_vec(&resp).unwrap_or_default();
                    return write_http_response(&mut stream, 200, "OK", "application/json", &bytes);
                }
            };
            let rpc = match handle_stateless(rpc) {
                Ok(None) => {
                    return write_http_response(
                        &mut stream,
                        202,
                        "Accepted",
                        "application/json",
                        b"",
                    );
                }
                Ok(Some(resp)) => {
                    let bytes = serde_json::to_vec(&resp).unwrap_or_default();
                    return write_http_response(&mut stream, 200, "OK", "application/json", &bytes);
                }
                Err(rpc) => rpc,
            };

            let req_id = rpc.id.clone().unwrap_or(Value::Null);
            let bouncing = rpc.method == "tools/call"
                && matches!(
                    rpc.params["name"].as_str(),
                    Some("bounce_and_analyze" | "analyze_mix")
                );
            let (reply_tx, reply_rx) = mpsc::channel();
            let deadline = Instant::now() + dispatch_timeout;
            let claimed = Arc::new(AtomicBool::new(false));
            if rpc_tx
                .send(LiveRpcEnvelope {
                    request: rpc,
                    reply_tx,
                    deadline,
                    claimed: Arc::clone(&claimed),
                    server_stopped,
                })
                .is_err()
            {
                let resp = JsonRpcResponse::err(req_id, -32603, "OverDAW live UI loop unavailable");
                let bytes = serde_json::to_vec(&resp).unwrap_or_default();
                return write_http_response(
                    &mut stream,
                    503,
                    "Service Unavailable",
                    "application/json",
                    &bytes,
                );
            }
            wake_ui();
            match reply_rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(Some(resp)) => {
                    let bytes = serde_json::to_vec(&resp).unwrap_or_default();
                    write_http_response(&mut stream, 200, "OK", "application/json", &bytes)
                }
                Ok(None) => {
                    write_http_response(&mut stream, 202, "Accepted", "application/json", b"")
                }
                Err(err) => {
                    // Exactly one of cancellation and try_start can claim the request.
                    // A started edit may finish even if its reply never arrives.
                    let (status, reason, code, message) = if claimed.swap(true, Ordering::AcqRel) {
                        // A long bounce keeps rendering after this reply; without a
                        // way back to it, its wav_path and report were lost.
                        let message = if bouncing {
                            "The bounce is still rendering in OverDAW. Call get_last_bounce \
                             for its wav_path and report; do not start another bounce."
                        } else {
                            "OverDAW request already started and may still be in progress. \
                             Outcome unknown. Check the project before retrying."
                        };
                        (200, "OK", -32003, message)
                    } else if err == mpsc::RecvTimeoutError::Timeout || Instant::now() >= deadline {
                        (
                            504,
                            "Gateway Timeout",
                            -32002,
                            "OverDAW request timed out and was cancelled before execution.",
                        )
                    } else {
                        (
                            503,
                            "Service Unavailable",
                            -32603,
                            "OverDAW live UI loop unavailable. Request cancelled before execution.",
                        )
                    };
                    let resp = JsonRpcResponse::err(req_id, code, message);
                    let bytes = serde_json::to_vec(&resp).unwrap_or_default();
                    write_http_response(&mut stream, status, reason, "application/json", &bytes)
                }
            }
        }
        _ => write_http_response(
            &mut stream,
            405,
            "Method Not Allowed",
            "application/json",
            br#"{"error":"method not allowed"}"#,
        ),
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    let max_len = a.len().max(b.len());
    for i in 0..max_len {
        let ab = a.get(i).copied().unwrap_or(0);
        let bb = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(ab ^ bb);
    }
    diff == 0
}

fn is_loopback_host(host: Option<&str>) -> bool {
    let Some(host) = host.map(str::trim) else {
        return true;
    };
    let hostname = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        host.split(':').next().unwrap_or("")
    };
    hostname.eq_ignore_ascii_case("localhost") || hostname == "127.0.0.1" || hostname == "::1"
}

/// Reads one HTTP request with a byte limit on every line and one deadline
/// for the whole request. A plain `read_line` buffers without limit until a
/// newline, and the per-read socket timeout never fires while bytes keep
/// trickling in, so a local client could grow memory or hold a worker.
struct DeadlineReader<'a> {
    reader: &'a mut BufReader<TcpStream>,
    deadline: std::time::Instant,
}

impl<'a> DeadlineReader<'a> {
    fn new(reader: &'a mut BufReader<TcpStream>) -> Self {
        Self {
            reader,
            deadline: std::time::Instant::now() + HTTP_REQUEST_DEADLINE,
        }
    }

    fn fill(&mut self) -> io::Result<&[u8]> {
        let remaining = self
            .deadline
            .checked_duration_since(std::time::Instant::now())
            .filter(|left| !left.is_zero())
            .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "HTTP request too slow"))?;
        self.reader
            .get_ref()
            .set_read_timeout(Some(remaining.min(HTTP_IO_TIMEOUT)))?;
        self.reader.fill_buf()
    }

    /// Appends one line (newline included) to `out`; 0 at end of input.
    fn line(&mut self, out: &mut String, limit: usize) -> io::Result<usize> {
        let mut bytes = Vec::new();
        loop {
            let buf = self.fill()?;
            if buf.is_empty() {
                break;
            }
            let (take, done) = match buf.iter().position(|&b| b == b'\n') {
                Some(pos) => (pos + 1, true),
                None => (buf.len(), false),
            };
            if bytes.len() + take > limit {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "HTTP headers too large",
                ));
            }
            bytes.extend_from_slice(&buf[..take]);
            self.reader.consume(take);
            if done {
                break;
            }
        }
        let text = String::from_utf8(bytes)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "HTTP header is not UTF-8"))?;
        out.push_str(&text);
        Ok(text.len())
    }

    fn exact(&mut self, out: &mut [u8]) -> io::Result<()> {
        let mut filled = 0;
        while filled < out.len() {
            let buf = self.fill()?;
            if buf.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "unexpected EOF in HTTP body",
                ));
            }
            let take = buf.len().min(out.len() - filled);
            out[filled..filled + take].copy_from_slice(&buf[..take]);
            self.reader.consume(take);
            filled += take;
        }
        Ok(())
    }
}

fn read_http_request(reader: &mut BufReader<TcpStream>) -> io::Result<Option<HttpRequest>> {
    let mut reader = DeadlineReader::new(reader);
    let mut request_line = String::new();
    let n = reader.line(&mut request_line, MAX_HTTP_HEADER_BYTES)?;
    if n == 0 {
        return Ok(None);
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_ascii_uppercase();
    let path = parts.next().unwrap_or("/").to_owned();

    let mut header_bytes = request_line.len();
    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    let mut host = None;
    let mut auth = None;
    loop {
        let mut line = String::new();
        let read = reader.line(
            &mut line,
            MAX_HTTP_HEADER_BYTES.saturating_sub(header_bytes),
        )?;
        if read == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        header_bytes += read;
        if header_bytes > MAX_HTTP_HEADER_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP headers too large",
            ));
        }
        if let Some((name, val)) = line.split_once(':') {
            let name = name.trim();
            let val = val.trim();
            if name.eq_ignore_ascii_case("content-length") {
                let parsed = val.parse::<usize>().map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "malformed Content-Length header",
                    )
                })?;
                if content_length.is_some_and(|prev| prev != parsed) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "conflicting Content-Length headers",
                    ));
                }
                content_length = Some(parsed);
            } else if name.eq_ignore_ascii_case("transfer-encoding") {
                chunked = val.to_ascii_lowercase().contains("chunked");
            } else if name.eq_ignore_ascii_case("host") {
                host = Some(val.to_owned());
            } else if name.eq_ignore_ascii_case("authorization") {
                auth = Some(val.to_owned());
            }
        }
    }
    if chunked && content_length.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "conflicting Transfer-Encoding and Content-Length headers",
        ));
    }
    let body = if chunked {
        read_chunked_body(&mut reader)?
    } else {
        let len = content_length.unwrap_or(0);
        if len > MAX_HTTP_BODY_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP body too large",
            ));
        }
        let mut body = vec![0_u8; len];
        if len > 0 {
            reader.exact(&mut body)?;
        }
        body
    };
    Ok(Some(HttpRequest {
        method,
        path,
        host,
        auth,
        body,
    }))
}

fn read_chunked_body(reader: &mut DeadlineReader<'_>) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let mut size_line = String::new();
        if reader.line(&mut size_line, MAX_CHUNK_LINE_BYTES)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "unexpected EOF in chunked body",
            ));
        }
        let hex = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(hex, 16)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid chunk size"))?;
        if size == 0 {
            loop {
                let mut trailer = String::new();
                let n = reader.line(&mut trailer, MAX_CHUNK_LINE_BYTES)?;
                if n == 0 || trailer == "\r\n" || trailer == "\n" {
                    break;
                }
            }
            break;
        }
        if out.len().saturating_add(size) > MAX_HTTP_BODY_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "chunked HTTP body too large",
            ));
        }
        let prev = out.len();
        out.resize(prev + size, 0);
        reader.exact(&mut out[prev..])?;
        let mut crlf = [0_u8; 2];
        reader.exact(&mut crlf)?;
        if &crlf != b"\r\n" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "missing CRLF after chunk payload",
            ));
        }
    }
    Ok(out)
}

fn write_http_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: &str,
    body: &[u8],
) -> io::Result<()> {
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

/// Runs the stdio JSON-RPC MCP bridge, pinning the GUI on the first live request.
pub fn run_stdio_bridge(discovery_path: Option<&Path>) -> io::Result<()> {
    let owned_default;
    let discovery_path = match discovery_path {
        Some(p) => Some(p),
        None => {
            owned_default = default_discovery_path();
            owned_default.as_deref()
        }
    };

    serve_stdio(discovery_path, io::stdin().lock(), io::stdout().lock())
}

fn serve_stdio(
    discovery_path: Option<&Path>,
    mut reader: impl BufRead,
    mut writer: impl Write,
) -> io::Result<()> {
    let mut target = StdioTarget::Unbound;
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: JsonRpcRequest = match crate::protocol::parse_request(trimmed.as_bytes()) {
            Ok(req) => req,
            Err(resp) => {
                serde_json::to_writer(&mut writer, &resp)?;
                writer.write_all(b"\n")?;
                writer.flush()?;
                continue;
            }
        };
        let rpc = match handle_stateless(req) {
            Ok(None) => continue,
            Ok(Some(resp)) => {
                serde_json::to_writer(&mut writer, &resp)?;
                writer.write_all(b"\n")?;
                writer.flush()?;
                continue;
            }
            Err(rpc) => rpc,
        };

        let resp = forward_to_live_gui(&mut target, discovery_path, trimmed, rpc);
        serde_json::to_writer(&mut writer, &resp)?;
        writer.write_all(b"\n")?;
        writer.flush()?;
    }
    Ok(())
}

enum StdioTarget {
    Unbound,
    Pinned(DiscoveryInfo),
    Changed,
}

impl StdioTarget {
    fn resolve(&mut self, path: &Path) -> Result<DiscoveryInfo, &'static str> {
        match (&*self, read_discovery_file(path)) {
            (Self::Unbound, Ok(info)) => {
                *self = Self::Pinned(info.clone());
                Ok(info)
            }
            (Self::Unbound, Err(_)) => Err(
                "OverDAW desktop window is not running (or Co-Producer MCP is disabled). \
                 Open OverDAW and turn on Co-Producer in the top bar.",
            ),
            (Self::Pinned(pinned), Ok(info)) if *pinned == info => Ok(info),
            _ => {
                // A window or project switch invalidates this whole stdio session.
                *self = Self::Changed;
                Err("The OverDAW window or project changed or disconnected. \
                     Reconnect the MCP bridge and inspect the project before continuing.")
            }
        }
    }
}

fn forward_to_live_gui(
    target: &mut StdioTarget,
    discovery_path: Option<&Path>,
    raw_json: &str,
    rpc: JsonRpcRequest,
) -> JsonRpcResponse {
    let id = rpc.id.unwrap_or(Value::Null);
    let method = rpc.method.as_str();
    let Some(path) = discovery_path else {
        return tool_or_rpc_error(
            id,
            method,
            "Could not locate OverDAW data directory for live-mcp.json.",
        );
    };
    let was_unbound = matches!(target, StdioTarget::Unbound);
    let info = match target.resolve(path) {
        Ok(info) => info,
        Err(message) => return tool_or_rpc_error(id, method, message),
    };
    match post_mcp_http_staged(info.port, &info.token, raw_json.as_bytes()) {
        Ok((status, body)) if (200..300).contains(&status) => {
            match serde_json::from_slice::<JsonRpcResponse>(&body) {
                Ok(resp)
                    if resp.jsonrpc == "2.0"
                        && resp.id == id
                        && (resp.result.is_some() ^ resp.error.is_some()) =>
                {
                    resp
                }
                Ok(_) => bridge_outcome_unknown(
                    id,
                    method,
                    "Invalid or mismatched JSON-RPC reply from OverDAW",
                ),
                Err(err) => bridge_outcome_unknown(
                    id,
                    method,
                    format!("Invalid JSON response from OverDAW ({status}): {err}"),
                ),
            }
        }
        Ok((status, body)) => {
            let msg = String::from_utf8_lossy(&body);
            tool_or_rpc_error(
                id,
                method,
                format!("OverDAW live MCP returned HTTP {status}: {msg}"),
            )
        }
        Err(failure) => {
            // Nothing reached a live server. Don't anchor a fresh session to a
            // dead published endpoint; retry discovery next call so a repaired
            // file (or a restarted app) is picked up without reconnecting.
            if was_unbound && !failure.connected {
                *target = StdioTarget::Unbound;
            }
            let err = failure.error;
            if failure.connected {
                // The request may have reached the desktop and committed.
                // Do not retry it or clear the original window's identity.
                bridge_outcome_unknown(
                    id,
                    method,
                    format!(
                        "The connection to OverDAW on port {} did not deliver a complete reply ({err})",
                        info.port
                    ),
                )
            } else {
                bridge_transport_error(
                    id,
                    method,
                    "request_not_sent",
                    true,
                    -32001,
                    format!(
                        "Could not connect to running OverDAW live MCP on port {} ({err}). \
                     This request attempt was not sent. Check that OverDAW is open and Co-Producer is enabled. \
                     This does not establish whether an earlier attempt executed.",
                        info.port
                    ),
                )
            }
        }
    }
}

/// The socket was connected, but we have no trustworthy completion receipt.
fn bridge_outcome_unknown(id: Value, method: &str, detail: impl Into<String>) -> JsonRpcResponse {
    bridge_transport_error(
        id,
        method,
        "outcome_unknown",
        false,
        -32003,
        format!(
            "Outcome unknown: {}. The request may already have executed or may still be in progress. \
             Do not retry the edit, apply, undo or render blindly. Inspect the same project's current state \
             (get_overdaw_context, get_session_overview; get_last_bounce for a bounce) and reconcile the outcome before deciding whether to retry.",
            detail.into()
        ),
    )
}

fn bridge_transport_error(
    id: Value,
    method: &str,
    code: &str,
    retry_safe: bool,
    rpc_code: i64,
    message: String,
) -> JsonRpcResponse {
    if method == "tools/call" {
        JsonRpcResponse::ok(
            id,
            json!({
                "content": [{"type":"text","text":message}],
                "isError": true,
                "structuredContent": {
                    "code": code, "message": message, "retry_safe": retry_safe,
                }
            }),
        )
    } else {
        JsonRpcResponse::err(id, rpc_code, message)
    }
}

fn tool_or_rpc_error(id: Value, method: &str, msg: impl Into<String>) -> JsonRpcResponse {
    let msg = msg.into();
    if method == "tools/call" {
        JsonRpcResponse::ok(
            id,
            json!({
                "content": [{ "type": "text", "text": msg }],
                "isError": true,
            }),
        )
    } else {
        JsonRpcResponse::err(id, -32001, msg)
    }
}

/// Connects to a loopback server, retrying while the system has no free local
/// port to connect from. Windows can pick one that a connection closed a moment
/// ago still holds, and refuses it at once ("Only one usage of each socket
/// address"); macOS and Linux report an unavailable address. Nothing has been
/// sent at that point, so trying again is safe.
fn connect_loopback(addr: SocketAddr, timeout: Duration) -> io::Result<TcpStream> {
    retry_local_port(timeout, |left| TcpStream::connect_timeout(&addr, left))
}

fn retry_local_port<T>(
    timeout: Duration,
    mut connect: impl FnMut(Duration) -> io::Result<T>,
) -> io::Result<T> {
    const PAUSE: Duration = Duration::from_millis(5);
    let deadline = Instant::now() + timeout;
    let mut left = timeout;
    loop {
        let result = connect(left);
        let port_taken = matches!(&result, Err(e) if matches!(
            e.kind(),
            io::ErrorKind::AddrInUse | io::ErrorKind::AddrNotAvailable
        ));
        left = deadline.saturating_duration_since(Instant::now());
        if !port_taken || left <= PAUSE {
            return result;
        }
        thread::sleep(PAUSE);
        left -= PAUSE;
    }
}

struct PostFailure {
    error: io::Error,
    /// Whether the TCP connection was established, so bytes may have reached the server.
    connected: bool,
}

/// Sends a single JSON-RPC POST over loopback TCP to `127.0.0.1:port/mcp`.
pub fn post_mcp_http(port: u16, token: &str, body: &[u8]) -> io::Result<(u16, Vec<u8>)> {
    post_mcp_http_staged(port, token, body).map_err(|failure| failure.error)
}

fn post_mcp_http_staged(
    port: u16,
    token: &str,
    body: &[u8],
) -> Result<(u16, Vec<u8>), PostFailure> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream =
        connect_loopback(addr, Duration::from_secs(2)).map_err(|error| PostFailure {
            error,
            connected: false,
        })?;
    post_mcp_http_body(&mut stream, port, token, body).map_err(|error| PostFailure {
        error,
        connected: true,
    })
}

fn post_mcp_http_body(
    stream: &mut TcpStream,
    port: u16,
    token: &str,
    body: &[u8],
) -> io::Result<(u16, Vec<u8>)> {
    stream.set_read_timeout(Some(DISPATCH_TIMEOUT + Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(HTTP_IO_TIMEOUT))?;

    let req = format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(req.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()?;

    read_http_response(BufReader::new(stream))
}

/// Reads one response and stops at its last byte. Waiting for the connection to
/// close instead can lose a finished reply: Windows sometimes ends a loopback
/// connection with a reset, which would report an applied edit as a failure.
fn read_http_response(mut reader: impl BufRead) -> io::Result<(u16, Vec<u8>)> {
    let invalid = |message| io::Error::new(io::ErrorKind::InvalidData, message);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let status = line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| invalid("missing HTTP status code"))?;
    let mut length = None;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Err(invalid("malformed HTTP response"));
        }
        let header = line.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            let value = value.trim().parse::<u64>();
            length = Some(value.map_err(|_| invalid("invalid Content-Length"))?);
        }
    }
    let mut body = Vec::new();
    match length {
        Some(length) => {
            if reader.take(length).read_to_end(&mut body)? as u64 != length {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "HTTP response ended early",
                ));
            }
        }
        None => {
            reader.read_to_end(&mut body)?;
        }
    }
    Ok((status, body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::handle_request;
    use crate::tools::tests::TestHost;
    use std::sync::Mutex;

    const CREATE_TRACK: &str = r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"create_track","arguments":{"name":"New track","plugin":"drums"}}}"#;

    #[test]
    fn stdio_discovers_and_reads_guide_offline_but_requires_desktop_for_context() {
        let dir = tempfile::tempdir().unwrap();
        let inputs = [
            json!({"method":"initialize","params":{"protocolVersion":"2025-03-26"}}),
            json!({"method":"tools/list"}),
            json!({"method":"resources/list"}),
            json!({"method":"resources/read","params":{"uri": crate::protocol::GUIDE_URI}}),
            json!({"method":"tools/call","params":{"name":"get_overdaw_context"}}),
        ];
        let mut input = Vec::new();
        for (i, mut request) in inputs.into_iter().enumerate() {
            request["id"] = json!(i);
            request["jsonrpc"] = json!("2.0");
            serde_json::to_writer(&mut input, &request).unwrap();
            input.push(b'\n');
        }
        let mut out = Vec::new();
        serve_stdio(
            Some(&dir.path().join("absent.json")),
            input.as_slice(),
            &mut out,
        )
        .unwrap();
        let rows: Vec<Value> = serde_json::Deserializer::from_slice(&out)
            .into_iter()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(rows.len(), 5);
        let info = &rows[0]["result"];
        assert_eq!(info["protocolVersion"], "2025-03-26");
        assert!(
            info["instructions"]
                .as_str()
                .unwrap()
                .contains("get_overdaw_context")
        );
        let tool = rows[1]["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "get_overdaw_context")
            .unwrap();
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
        assert!(rows[2]["result"]["resources"].as_array().unwrap().iter().any(|r|r["uri"]==crate::protocol::GUIDE_URI && r["mimeType"]=="text/markdown"));
        let guide = &rows[3]["result"]["contents"][0];
        assert_eq!(guide["mimeType"], "text/markdown");
        assert_eq!(guide["uri"], crate::protocol::GUIDE_URI);
        assert!(
            guide["text"]
                .as_str()
                .unwrap()
                .starts_with("# OverDAW Co-Producer guide")
        );
        assert_eq!(rows[4]["result"]["isError"], true);
    }

    #[test]
    fn stdio_refuses_to_edit_a_second_window_until_reconnected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("live-mcp.json");
        let (tx, rx) = mpsc::channel();
        let first = LiveHttpServer::start(None, Some(path.clone()), tx, Arc::new(|| {})).unwrap();
        let (tx, second_rx) = mpsc::channel();
        let second_path = path.clone();
        let ui = thread::spawn(move || {
            let env = rx.recv_timeout(HTTP_IO_TIMEOUT).unwrap();
            assert!(env.try_start());
            let resp = handle_request(&mut TestHost::default(), env.request);
            // Publish window B before the bridge can send its next request.
            let second =
                LiveHttpServer::start(None, Some(second_path), tx, Arc::new(|| {})).unwrap();
            env.reply_tx.send(resp).unwrap();
            (second, rx)
        });
        let context = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"get_overdaw_context","arguments":{}}}"#;
        let input = format!("{context}\n{context}\n{CREATE_TRACK}\n");
        let mut output = Vec::new();
        serve_stdio(Some(&path), input.as_bytes(), &mut output).unwrap();
        let (second, first_rx) = ui.join().unwrap();
        let responses: Vec<Value> = serde_json::Deserializer::from_slice(&output)
            .into_iter()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(responses[0]["result"]["isError"], false);
        let context: Value = serde_json::from_str(
            responses[0]["result"]["content"][0]["text"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(context["app"]["name"], "OverDAW");
        assert_eq!(responses[1]["result"]["isError"], true);
        assert_eq!(responses[2]["result"]["isError"], true);
        assert!(
            responses[1]["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Reconnect")
        );
        assert!(first_rx.try_recv().is_err());
        assert!(second_rx.try_recv().is_err());
        assert_ne!(first.port(), second.port());
        assert_eq!(
            StdioTarget::Unbound.resolve(&path).unwrap().port,
            second.port()
        );
    }

    #[test]
    fn restart_rotates_credentials_and_invalidates_pinned_session() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("live-mcp.json");
        let (tx, _rx) = mpsc::channel();
        let start = || {
            LiveHttpServer::start(None, Some(path.clone()), tx.clone(), Arc::new(|| {})).unwrap()
        };
        let server = start();
        let mut target = StdioTarget::Unbound;
        let old = target.resolve(&path).unwrap();
        assert_eq!(target.resolve(&path).unwrap(), old);
        drop(server);
        let restarted = start();
        assert_ne!(restarted.token(), old.token);
        let ping = br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        assert_eq!(
            post_mcp_http(restarted.port(), &old.token, ping).unwrap().0,
            401
        );
        assert_eq!(
            post_mcp_http(restarted.port(), restarted.token(), ping)
                .unwrap()
                .0,
            200
        );
        // Even with port and PID reuse the new token must force reconnection.
        let mut rotated = old.clone();
        rotated.token = restarted.token().to_owned();
        write_discovery_file(&path, &rotated).unwrap();
        assert!(target.resolve(&path).is_err());
        write_discovery_file(&path, &old).unwrap();
        assert!(target.resolve(&path).is_err());
    }

    fn dead_loopback_port() -> u16 {
        TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    #[test]
    fn guard_cannot_overwrite_a_window_published_during_its_probe() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("live-mcp.json");
        let (tx, _rx) = mpsc::channel();
        let older = LiveHttpServer::start(None, None, tx, Arc::new(|| {})).unwrap();
        let own = DiscoveryInfo {
            pid: std::process::id(),
            port: older.port(),
            token: older.token().to_owned(),
            started_epoch_secs: 0,
        };
        let stale = DiscoveryInfo {
            port: dead_loopback_port(),
            token: "previous".to_owned(),
            ..own.clone()
        };
        write_discovery_file(&path, &stale).unwrap();
        let mut newer = None;
        heal_discovery_with_probe(&path, &own, |port| {
            assert_eq!(port, stale.port);
            let (tx, _rx) = mpsc::channel();
            newer = Some(LiveHttpServer::start(
                None,
                Some(path.clone()),
                tx,
                Arc::new(|| {}),
            )?);
            Err(io::ErrorKind::ConnectionRefused.into())
        })
        .unwrap();
        let newer = newer.unwrap();
        let published = read_discovery_file(&path).unwrap();
        assert_eq!(
            (published.port, published.token.as_str()),
            (newer.port(), newer.token())
        );
        assert_eq!(StdioTarget::Unbound.resolve(&path).unwrap(), published);

        // A guard that previously saw a missing file, a timeout probing a
        // live window, and a late shutdown must also leave that window intact.
        heal_discovery_if_unchanged(&path, None, &own).unwrap();
        heal_discovery_with_probe(&path, &own, |_| Err(io::ErrorKind::TimedOut.into())).unwrap();
        remove_discovery_file_if_matches(&path, own.pid, &own.token).unwrap();
        assert_eq!(read_discovery_file(&path).unwrap(), published);
    }

    #[test]
    fn discovery_guard_reclaims_file_from_a_dead_publisher() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("live-mcp.json");
        let (tx, _rx) = mpsc::channel();
        let live = LiveHttpServer::start(None, Some(path.clone()), tx, Arc::new(|| {})).unwrap();
        // Another instance published and was killed before Drop could clean up.
        write_discovery_file(
            &path,
            &DiscoveryInfo {
                pid: u32::MAX,
                port: dead_loopback_port(),
                token: "stale".to_owned(),
                started_epoch_secs: 0,
            },
        )
        .unwrap();
        let deadline = Instant::now() + DISCOVERY_PROBE_TIMEOUT + Duration::from_secs(3);
        loop {
            if let Ok(info) = read_discovery_file(&path)
                && info.port == live.port()
                && info.token == live.token()
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "live window never reclaimed the stale discovery file"
            );
            thread::sleep(Duration::from_millis(25));
        }
    }

    #[test]
    fn discovery_guard_yields_to_a_live_window_and_takes_over_after_it_exits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("live-mcp.json");
        let (tx, _rx) = mpsc::channel();
        let first = LiveHttpServer::start(None, Some(path.clone()), tx, Arc::new(|| {})).unwrap();
        let (second_tx, _second_rx) = mpsc::channel();
        let second =
            LiveHttpServer::start(None, Some(path.clone()), second_tx, Arc::new(|| {})).unwrap();
        thread::sleep(DISCOVERY_GUARD_INTERVAL * 3);
        assert_eq!(
            read_discovery_file(&path).unwrap().port,
            second.port(),
            "an older window must not steal a live window's publication"
        );
        drop(second);
        let deadline = Instant::now() + DISCOVERY_PROBE_TIMEOUT + Duration::from_secs(3);
        loop {
            if let Ok(info) = read_discovery_file(&path)
                && info.port == first.port()
                && info.token == first.token()
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "surviving window never reclaimed after the newer one exited"
            );
            thread::sleep(Duration::from_millis(25));
        }
        drop(first);
        assert!(read_discovery_file(&path).is_err());
    }

    /// Yields its bytes, then fails as a connection the other side reset.
    struct ResetAfter(&'static [u8]);

    impl Read for ResetAfter {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if self.0.is_empty() {
                return Err(io::ErrorKind::ConnectionReset.into());
            }
            // Short reads, as a socket may give.
            let n = self.0.len().min(out.len()).min(7);
            out[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    #[test]
    fn a_finished_reply_survives_a_connection_reset() {
        let read = |bytes| read_http_response(BufReader::new(ResetAfter(bytes)));
        let (status, body) =
            read(b"HTTP/1.1 200 OK\r\ncontent-length: 11\r\n\r\n{\"ok\":true}").unwrap();
        assert_eq!((status, body.as_slice()), (200, &b"{\"ok\":true}"[..]));
        let (status, body) = read(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n").unwrap();
        assert_eq!((status, body.len()), (202, 0));
        // A reply that really was cut off is still an error.
        for cut in [
            &b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\n{\"ok\""[..],
            b"HTTP/1.1 200 OK\r\nContent-",
            b"HTTP/1.1 200 OK\r\n\r\n{}",
        ] {
            assert_eq!(
                read(cut).unwrap_err().kind(),
                io::ErrorKind::ConnectionReset
            );
        }
        let ended = &b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\n{"[..];
        assert_eq!(
            read_http_response(ended).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }

    #[test]
    fn connecting_retries_only_when_the_local_port_is_taken() {
        let attempts = |kind: io::ErrorKind, failures: u32, timeout| {
            let mut calls = 0;
            let result = retry_local_port(timeout, |_| {
                calls += 1;
                if calls <= failures {
                    Err(io::Error::from(kind))
                } else {
                    Ok(())
                }
            });
            (calls, result.map_err(|e| e.kind()))
        };
        let long = Duration::from_secs(60);
        for kind in [io::ErrorKind::AddrInUse, io::ErrorKind::AddrNotAvailable] {
            assert_eq!(attempts(kind, 3, long), (4, Ok(())));
            // It gives up at the caller's time limit with the real error.
            let (_, result) = attempts(kind, u32::MAX, Duration::from_millis(40));
            assert_eq!(result, Err(kind));
        }
        // A closed app is still reported at once.
        for kind in [io::ErrorKind::ConnectionRefused, io::ErrorKind::TimedOut] {
            assert_eq!(attempts(kind, 3, long), (1, Err(kind)));
        }
    }

    #[test]
    fn bridge_retries_discovery_after_an_unreachable_publish() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("live-mcp.json");
        let (tx, _rx) = mpsc::channel();
        let server = LiveHttpServer::start(None, None, tx, Arc::new(|| {})).unwrap();
        write_discovery_file(
            &path,
            &DiscoveryInfo {
                pid: u32::MAX,
                port: dead_loopback_port(),
                token: "stale".to_owned(),
                started_epoch_secs: 0,
            },
        )
        .unwrap();
        let raw = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        let mut target = StdioTarget::Unbound;
        let failed = forward_to_live_gui(
            &mut target,
            Some(&path),
            raw,
            serde_json::from_str(raw).unwrap(),
        );
        assert!(failed.error.is_some());
        assert!(matches!(target, StdioTarget::Unbound));
        write_discovery_file(
            &path,
            &DiscoveryInfo {
                pid: std::process::id(),
                port: server.port(),
                token: server.token().to_owned(),
                started_epoch_secs: 0,
            },
        )
        .unwrap();
        let ok = forward_to_live_gui(
            &mut target,
            Some(&path),
            raw,
            serde_json::from_str(raw).unwrap(),
        );
        assert!(ok.error.is_none());
        assert!(ok.result.is_some());
    }

    #[test]
    fn a_committed_edit_with_a_lost_or_invalid_reply_is_unknown_and_not_replayed() {
        for fault in [
            "truncated",
            "invalid_json",
            "wrong_id",
            "wrong_version",
            "missing_payload",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            listener.set_nonblocking(true).unwrap();
            let path = dir.path().join("live-mcp.json");
            write_discovery_file(
                &path,
                &DiscoveryInfo {
                    pid: std::process::id(),
                    port: listener.local_addr().unwrap().port(),
                    token: "reply-test".to_owned(),
                    started_epoch_secs: 0,
                },
            )
            .unwrap();
            let server = thread::spawn(move || {
                let mut host = TestHost::default();
                let track_count = host.project.tracks.len();
                for expected in ["create_track", "get_session_overview"] {
                    let deadline = Instant::now() + HTTP_IO_TIMEOUT;
                    let mut stream = loop {
                        match listener.accept() {
                            Ok((stream, _)) => break stream,
                            Err(error)
                                if error.kind() == io::ErrorKind::WouldBlock
                                    && Instant::now() < deadline =>
                            {
                                thread::sleep(Duration::from_millis(5));
                            }
                            Err(error) => panic!("missing expected {expected} request: {error}"),
                        }
                    };
                    stream.set_nonblocking(false).unwrap();
                    stream.set_read_timeout(Some(HTTP_IO_TIMEOUT)).unwrap();
                    stream.set_write_timeout(Some(HTTP_IO_TIMEOUT)).unwrap();
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let req = read_http_request(&mut reader).unwrap().unwrap();
                    let rpc = crate::protocol::parse_request(&req.body).unwrap();
                    assert_eq!(
                        rpc.params["name"], expected,
                        "the bridge must not silently replay the edit"
                    );
                    let mut response = handle_request(&mut host, rpc).unwrap();
                    assert_eq!(response.result.as_ref().unwrap()["isError"], false);
                    if expected == "create_track" {
                        assert_eq!(host.project.tracks.len(), track_count + 1);
                        // Only the HTTP completion reply is corrupted: the real
                        // MCP action already committed to the host's project.
                        match fault {
                            "truncated" => {
                                let bytes = serde_json::to_vec(&response).unwrap();
                                let header = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                    bytes.len()
                                );
                                stream.write_all(header.as_bytes()).unwrap();
                                stream.write_all(&bytes[..12]).unwrap();
                                stream.flush().unwrap();
                                continue;
                            }
                            "invalid_json" => {
                                write_http_response(
                                    &mut stream,
                                    200,
                                    "OK",
                                    "application/json",
                                    b"{invalid",
                                )
                                .unwrap();
                                continue;
                            }
                            "wrong_id" => response.id = json!(812),
                            "wrong_version" => response.jsonrpc = "1.0".into(),
                            "missing_payload" => response.result = None,
                            _ => unreachable!(),
                        }
                    }
                    let body = serde_json::to_vec(&response).unwrap();
                    write_http_response(&mut stream, 200, "OK", "application/json", &body).unwrap();
                }
                assert_eq!(host.project.tracks.len(), track_count + 1);
                assert_eq!(
                    host.project
                        .tracks
                        .iter()
                        .filter(|t| t.name == "New track")
                        .count(),
                    1
                );
                assert_eq!(host.edits.history().undo_len(), 1);
            });
            let overview = r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"get_session_overview","arguments":{}}}"#;
            let input = format!("{CREATE_TRACK}\n{overview}\n");
            let mut out = Vec::new();
            serve_stdio(Some(&path), input.as_bytes(), &mut out).unwrap();
            server.join().unwrap();
            let rows: Vec<Value> = serde_json::Deserializer::from_slice(&out)
                .into_iter()
                .collect::<Result<_, _>>()
                .unwrap();
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0]["id"], 2, "{fault}");
            let err = &rows[0]["result"];
            assert_eq!(err["isError"], true, "{fault}");
            assert_eq!(
                err["structuredContent"]["code"], "outcome_unknown",
                "{fault}: {err}"
            );
            assert_eq!(err["structuredContent"]["retry_safe"], false);
            let text = err["content"][0]["text"].as_str().unwrap();
            assert!(
                text.contains("Do not retry") && text.contains("Inspect the same project"),
                "{text}"
            );
            assert_eq!(rows[1]["id"], 3);
            assert_eq!(rows[1]["result"]["isError"], false);
        }
    }

    #[test]
    fn bridge_connect_failure_says_this_attempt_was_not_sent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("live-mcp.json");
        write_discovery_file(
            &path,
            &DiscoveryInfo {
                pid: std::process::id(),
                port: dead_loopback_port(),
                token: "dead".into(),
                started_epoch_secs: 0,
            },
        )
        .unwrap();
        let mut target = StdioTarget::Unbound;
        let error = forward_to_live_gui(
            &mut target,
            Some(&path),
            CREATE_TRACK,
            serde_json::from_str(CREATE_TRACK).unwrap(),
        )
        .result
        .unwrap();
        assert!(matches!(target, StdioTarget::Unbound));
        assert_eq!(error["isError"], true);
        assert_eq!(error["structuredContent"]["code"], "request_not_sent");
        assert_eq!(error["structuredContent"]["retry_safe"], true);
        assert!(
            error["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("This request attempt was not sent")
        );
    }

    // Use the production HTTP handler with a short deadline to exercise queue races.
    fn post_edit(tx: mpsc::Sender<LiveRpcEnvelope>, timeout: Duration) -> (u16, JsonRpcResponse) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let worker = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            handle_http_connection(
                stream,
                "test",
                &tx,
                &|| {},
                Arc::new(AtomicBool::new(false)),
                timeout,
            )
            .unwrap();
        });
        let (status, body) = post_mcp_http(port, "test", CREATE_TRACK.as_bytes()).unwrap();
        worker.join().unwrap();
        (status, serde_json::from_slice(&body).unwrap())
    }

    #[test]
    fn late_poll_skips_expired_edit_and_retry_executes_once() {
        let (tx, rx) = mpsc::channel();
        let (status, response) = post_edit(tx.clone(), Duration::ZERO);
        assert_eq!(status, 504);
        let error = response.error.unwrap();
        assert_eq!(error.code, -32002);
        assert!(error.message.contains("cancelled"));
        let retry = thread::spawn(move || post_edit(tx, HTTP_IO_TIMEOUT));
        let mut host = TestHost::default();
        let before = host.project.tracks.len();
        let expired = rx.recv_timeout(HTTP_IO_TIMEOUT).unwrap();
        assert!(expired.claimed.load(Ordering::Acquire));
        assert!(!expired.try_start());
        let env = rx.recv_timeout(HTTP_IO_TIMEOUT).unwrap();
        assert!(env.try_start());
        assert!(!env.try_start());
        env.reply_tx
            .send(handle_request(&mut host, env.request))
            .unwrap();
        let (status, response) = retry.join().unwrap();
        assert_eq!(status, 200);
        assert_eq!(response.result.unwrap()["isError"], false);
        assert_eq!(host.project.tracks.len(), before + 1);
    }

    #[test]
    fn timeout_after_start_reports_unknown_outcome() {
        let (tx, rx) = mpsc::channel();
        let client = thread::spawn(move || post_edit(tx, Duration::from_secs(1)));
        let env = rx.recv_timeout(HTTP_IO_TIMEOUT).unwrap();
        assert!(env.try_start());
        let (status, response) = client.join().unwrap();
        assert_eq!(status, 200);
        let error = response.error.unwrap();
        assert_eq!(error.code, -32003);
        assert!(error.message.contains("in progress"));
        assert!(env.reply_tx.send(None).is_err());
    }

    #[test]
    fn deferred_commit_cannot_start_after_server_shutdown() {
        let (tx, rx) = mpsc::channel();
        let server = LiveHttpServer::start(None, None, tx, Arc::new(|| {})).unwrap();
        let port = server.port();
        let token = server.token().to_owned();
        let client =
            thread::spawn(move || post_mcp_http(port, &token, CREATE_TRACK.as_bytes()).unwrap());
        let env = rx.recv_timeout(HTTP_IO_TIMEOUT).unwrap();
        drop(server);
        assert!(!env.try_start());
        drop(env);
        assert_eq!(client.join().unwrap().0, 503);
    }

    #[test]
    fn live_http_server_authenticates_and_forwards_mcp_calls() {
        let dir = tempfile::tempdir().unwrap();
        let disc = dir.path().join("live-mcp.json");
        let (tx, rx) = mpsc::channel::<LiveRpcEnvelope>();
        let host = Arc::new(Mutex::new(TestHost::default()));
        let host_worker = Arc::clone(&host);

        let ui_thread = thread::spawn(move || {
            while let Ok(env) = rx.recv() {
                if !env.try_start() {
                    continue;
                }
                let mut h = host_worker.lock().unwrap();
                let resp = handle_request(&mut *h, env.request);
                let _ = env.reply_tx.send(resp);
            }
        });

        let server = LiveHttpServer::start(None, Some(disc.clone()), tx, Arc::new(|| {})).unwrap();
        let saved = read_discovery_file(&disc).unwrap();
        assert_eq!(saved.port, server.port());
        assert_eq!(saved.token, server.token());

        // Reject missing/bad bearer token.
        let (status, _) = post_mcp_http(server.port(), "wrong-token", b"{}").unwrap();
        assert_eq!(status, 401);

        // Create a beat via batch over HTTP!
        let rpc = json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "batch",
                "arguments": {
                    "actions": [
                        { "tool": "create_track", "args": { "name": "HTTP Drums", "plugin": "drums" } },
                        { "tool": "upsert_drum_pattern", "args": { "track": "HTTP Drums", "lanes": { "kick": "x...x...x...x..." } } }
                    ]
                }
            }
        });
        let (status, body) =
            post_mcp_http(server.port(), server.token(), rpc.to_string().as_bytes()).unwrap();
        assert_eq!(status, 200);
        let resp: JsonRpcResponse = serde_json::from_slice(&body).unwrap();
        assert_eq!(resp.result.unwrap()["isError"], false);

        {
            let h = host.lock().unwrap();
            assert!(h.project.tracks.iter().any(|t| t.name == "HTTP Drums"));
        }

        drop(server);
        assert!(!disc.exists(), "discovery file is cleaned up on drop");
        let _ = ui_thread.join();
    }

    #[test]
    fn dropping_the_server_wakes_its_blocked_accept() {
        let (tx, _rx) = mpsc::channel::<LiveRpcEnvelope>();
        let server = LiveHttpServer::start(None, None, tx, Arc::new(|| {})).unwrap();
        let port = server.port();
        let started = Instant::now();
        drop(server);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "stopping took {:?}",
            started.elapsed()
        );
        assert!(
            TcpStream::connect(("127.0.0.1", port)).is_err(),
            "the listener is closed"
        );
    }

    #[test]
    fn http_worker_waits_for_remaining_chunks_on_inherited_nonblocking_socket() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (stream, _) = listener.accept().unwrap();
        // Simulate macOS accept() semantics on every platform.
        stream.set_nonblocking(true).unwrap();
        client
            .write_all(b"POST /mcp HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer test\r\nTransfer-Encoding: chunked\r\n\r\n")
            .unwrap();
        let (done, result) = mpsc::channel();
        let worker = thread::spawn(move || {
            let (tx, _rx) = mpsc::channel();
            done.send(handle_http_connection(
                stream,
                "test",
                &tx,
                &|| {},
                Arc::new(AtomicBool::new(false)),
                DISPATCH_TIMEOUT,
            ))
            .unwrap();
        });
        // A pause between headers and the first chunk must not end the request.
        let early = result.recv_timeout(Duration::from_millis(100));
        assert!(
            matches!(early, Err(mpsc::RecvTimeoutError::Timeout)),
            "{early:?}"
        );
        let payload = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        write!(client, "{:x}\r\n{payload}\r\n0\r\n\r\n", payload.len()).unwrap();
        result.recv_timeout(HTTP_IO_TIMEOUT).unwrap().unwrap();
        worker.join().unwrap();
        let mut raw = String::new();
        client.read_to_string(&mut raw).unwrap();
        assert!(raw.starts_with("HTTP/1.1 200 OK"));
        assert!(raw.contains("\"result\":{}"));
    }

    #[test]
    fn http_server_reads_chunked_transfer_encoding() {
        let (tx, rx) = mpsc::channel::<LiveRpcEnvelope>();
        let ui_thread = thread::spawn(move || {
            if let Ok(env) = rx.recv() {
                assert!(env.try_start());
                let mut h = TestHost::default();
                let resp = handle_request(&mut h, env.request);
                let _ = env.reply_tx.send(resp);
            }
        });
        let server = LiveHttpServer::start(None, None, tx, Arc::new(|| {})).unwrap();
        let mut stream =
            TcpStream::connect(SocketAddr::from(([127, 0, 0, 1], server.port()))).unwrap();
        let payload = br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"get_session_overview","arguments":{}}}"#;
        let split = payload.len() / 2;
        let chunked = format!(
            "POST /mcp HTTP/1.1\r\nHost: localhost:{}\r\nAuthorization: Bearer {}\r\nTransfer-Encoding: chunked\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n{:x}\r\n{}\r\n0\r\n\r\n",
            server.port(),
            server.token(),
            split,
            std::str::from_utf8(&payload[..split]).unwrap(),
            payload.len() - split,
            std::str::from_utf8(&payload[split..]).unwrap(),
        );
        stream.write_all(chunked.as_bytes()).unwrap();
        stream.flush().unwrap();
        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap();
        assert!(raw.starts_with("HTTP/1.1 200 OK"));
        assert!(raw.contains("\"isError\":false"));
        drop(server);
        let _ = ui_thread.join();
    }
    #[test]
    fn a_request_line_without_an_end_is_refused_before_it_grows() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (stream, _) = listener.accept().unwrap();
        let (done, result) = mpsc::channel();
        let worker = thread::spawn(move || {
            let (tx, _rx) = mpsc::channel();
            done.send(handle_http_connection(
                stream,
                "test",
                &tx,
                &|| {},
                Arc::new(AtomicBool::new(false)),
                DISPATCH_TIMEOUT,
            ))
            .unwrap();
        });
        // No newline, no token: more than the whole header budget.
        let junk = vec![b'A'; MAX_HTTP_HEADER_BYTES + 4096];
        let _ = client.write_all(&junk);
        let finished = result.recv_timeout(Duration::from_secs(5));
        assert!(
            finished.is_ok(),
            "the worker must give up, not keep reading"
        );
        worker.join().unwrap();
    }
}
