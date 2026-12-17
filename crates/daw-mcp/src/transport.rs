//! Loopback Streamable HTTP server for live OverDAW hosting and `--mcp-stdio`
//! client bridge for standard CLI MCP hosts.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::protocol::{JsonRpcRequest, JsonRpcResponse, handle_stateless};
use crate::{
    DiscoveryInfo, default_discovery_path, generate_session_token, read_discovery_file,
    remove_discovery_file_if_matches, write_discovery_file,
};

const MAX_HTTP_HEADER_BYTES: usize = 32 * 1024;
const MAX_HTTP_BODY_BYTES: usize = 4 * 1024 * 1024;
const HTTP_IO_TIMEOUT: Duration = Duration::from_secs(10);
const DISPATCH_TIMEOUT: Duration = Duration::from_secs(60);

/// Live MCP request forwarded from the HTTP worker to the UI main loop.
pub struct LiveRpcEnvelope {
    pub request: JsonRpcRequest,
    pub reply_tx: mpsc::Sender<Option<JsonRpcResponse>>,
}

/// Running loopback Streamable HTTP MCP server owned by the desktop app.
pub struct LiveHttpServer {
    addr: SocketAddr,
    token: String,
    discovery_path: Option<PathBuf>,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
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
        let listener = TcpListener::bind(bind_addr)?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let token = generate_session_token();

        if let Some(path) = &discovery_path {
            let started_epoch_secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            write_discovery_file(
                path,
                &DiscoveryInfo {
                    pid: std::process::id(),
                    port: addr.port(),
                    token: token.clone(),
                    started_epoch_secs,
                },
            )?;
        }

        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let auth_token = token.clone();
        let join = thread::Builder::new()
            .name("overdaw-mcp-http".to_owned())
            .spawn(move || {
                accept_loop(listener, stop_flag, auth_token, rpc_tx, wake_ui);
            })?;

        Ok(Self {
            addr,
            token,
            discovery_path,
            stop,
            join: Some(join),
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
        if let Some(path) = &self.discovery_path {
            let _ = remove_discovery_file_if_matches(path, std::process::id(), &self.token);
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn accept_loop(
    listener: TcpListener,
    stop: Arc<AtomicBool>,
    token: String,
    rpc_tx: mpsc::Sender<LiveRpcEnvelope>,
    wake_ui: Arc<dyn Fn() + Send + Sync>,
) {
    while !stop.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, _peer)) => {
                let token = token.clone();
                let rpc_tx = rpc_tx.clone();
                let wake_ui = Arc::clone(&wake_ui);
                let _ = thread::spawn(move || {
                    let _ = handle_http_connection(stream, &token, &rpc_tx, &*wake_ui);
                });
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(25));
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
) -> io::Result<()> {
    stream.set_read_timeout(Some(HTTP_IO_TIMEOUT))?;
    stream.set_write_timeout(Some(HTTP_IO_TIMEOUT))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let Some(req) = read_http_request(&mut reader)? else {
        return Ok(());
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
    if provided_token != Some(expected_token) {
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
            let rpc: JsonRpcRequest = match serde_json::from_slice(&req.body) {
                Ok(rpc) => rpc,
                Err(err) => {
                    let resp =
                        JsonRpcResponse::err(Value::Null, -32700, format!("parse error: {err}"));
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
            let (reply_tx, reply_rx) = mpsc::channel();
            if rpc_tx
                .send(LiveRpcEnvelope {
                    request: rpc,
                    reply_tx,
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
            match reply_rx.recv_timeout(DISPATCH_TIMEOUT) {
                Ok(Some(resp)) => {
                    let bytes = serde_json::to_vec(&resp).unwrap_or_default();
                    write_http_response(&mut stream, 200, "OK", "application/json", &bytes)
                }
                Ok(None) => {
                    write_http_response(&mut stream, 202, "Accepted", "application/json", b"")
                }
                Err(_) => {
                    let resp = JsonRpcResponse::err(
                        req_id,
                        -32603,
                        "timed out waiting for OverDAW UI frame",
                    );
                    let bytes = serde_json::to_vec(&resp).unwrap_or_default();
                    write_http_response(
                        &mut stream,
                        504,
                        "Gateway Timeout",
                        "application/json",
                        &bytes,
                    )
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

fn read_http_request(reader: &mut BufReader<TcpStream>) -> io::Result<Option<HttpRequest>> {
    let mut request_line = String::new();
    let n = reader.read_line(&mut request_line)?;
    if n == 0 {
        return Ok(None);
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_ascii_uppercase();
    let path = parts.next().unwrap_or("/").to_owned();

    let mut header_bytes = request_line.len();
    let mut content_length = 0_usize;
    let mut chunked = false;
    let mut host = None;
    let mut auth = None;
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line)?;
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
                content_length = val.parse().unwrap_or(0);
            } else if name.eq_ignore_ascii_case("transfer-encoding") {
                chunked = val.to_ascii_lowercase().contains("chunked");
            } else if name.eq_ignore_ascii_case("host") {
                host = Some(val.to_owned());
            } else if name.eq_ignore_ascii_case("authorization") {
                auth = Some(val.to_owned());
            }
        }
    }
    let body = if chunked {
        read_chunked_body(reader)?
    } else {
        if content_length > MAX_HTTP_BODY_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP body too large",
            ));
        }
        let mut body = vec![0_u8; content_length];
        if content_length > 0 {
            reader.read_exact(&mut body)?;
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

fn read_chunked_body(reader: &mut BufReader<TcpStream>) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let mut size_line = String::new();
        if reader.read_line(&mut size_line)? == 0 {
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
                let n = reader.read_line(&mut trailer)?;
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
        reader.read_exact(&mut out[prev..])?;
        let mut crlf = [0_u8; 2];
        reader.read_exact(&mut crlf)?;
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

/// Runs the `stdio` JSON-RPC MCP bridge (`daw-ui --mcp-stdio`), forwarding live
/// tool & resource requests to the running OverDAW GUI discovered via `discovery_path`.
pub fn run_stdio_bridge(discovery_path: Option<&Path>) -> io::Result<()> {
    let owned_default;
    let discovery_path = match discovery_path {
        Some(p) => Some(p),
        None => {
            owned_default = default_discovery_path();
            owned_default.as_deref()
        }
    };

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = stdout.lock();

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
        let req: JsonRpcRequest = match serde_json::from_str(trimmed) {
            Ok(req) => req,
            Err(err) => {
                let resp = JsonRpcResponse::err(Value::Null, -32700, format!("parse error: {err}"));
                serde_json::to_writer(&mut writer, &resp)?;
                writer.write_all(b"\n")?;
                writer.flush()?;
                continue;
            }
        };
        let req_id = req.id.clone();
        let method = req.method.clone();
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

        let resp = forward_to_live_gui(discovery_path, trimmed, req_id, &method, &rpc);
        serde_json::to_writer(&mut writer, &resp)?;
        writer.write_all(b"\n")?;
        writer.flush()?;
    }
    Ok(())
}

fn forward_to_live_gui(
    discovery_path: Option<&Path>,
    raw_json: &str,
    req_id: Option<Value>,
    method: &str,
    _rpc: &JsonRpcRequest,
) -> JsonRpcResponse {
    let id = req_id.unwrap_or(Value::Null);
    let Some(path) = discovery_path else {
        return tool_or_rpc_error(
            id,
            method,
            "Could not locate OverDAW data directory for live-mcp.json.",
        );
    };
    let info = match read_discovery_file(path) {
        Ok(info) => info,
        Err(_) => {
            return tool_or_rpc_error(
                id,
                method,
                "OverDAW desktop window is not running (or Co-Producer MCP is disabled). \
                 Open OverDAW and turn on Co-Producer in the top bar.",
            );
        }
    };
    match post_mcp_http(info.port, &info.token, raw_json.as_bytes()) {
        Ok((status, body)) if (200..300).contains(&status) => {
            match serde_json::from_slice::<JsonRpcResponse>(&body) {
                Ok(resp) => resp,
                Err(err) => tool_or_rpc_error(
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
        Err(err) => tool_or_rpc_error(
            id,
            method,
            format!(
                "Could not connect to running OverDAW live MCP on port {} ({err}). \
                 Check that OverDAW is open and Co-Producer is enabled.",
                info.port
            ),
        ),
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

/// Sends a single JSON-RPC POST over loopback TCP to `127.0.0.1:port/mcp`.
pub fn post_mcp_http(port: u16, token: &str, body: &[u8]) -> io::Result<(u16, Vec<u8>)> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2))?;
    stream.set_read_timeout(Some(DISPATCH_TIMEOUT + Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(HTTP_IO_TIMEOUT))?;

    let req = format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(req.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()?;

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "malformed HTTP response"))?;
    let header_str = String::from_utf8_lossy(&raw[..sep]);
    let status = header_str
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing HTTP status code"))?;
    Ok((status, raw[sep + 4..].to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::handle_request;
    use crate::tools::tests::TestHost;
    use std::sync::Mutex;

    #[test]
    fn live_http_server_authenticates_and_forwards_mcp_calls() {
        let dir = tempfile::tempdir().unwrap();
        let disc = dir.path().join("live-mcp.json");
        let (tx, rx) = mpsc::channel::<LiveRpcEnvelope>();
        let host = Arc::new(Mutex::new(TestHost::default()));
        let host_worker = Arc::clone(&host);

        let ui_thread = thread::spawn(move || {
            while let Ok(env) = rx.recv() {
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
    fn http_server_reads_chunked_transfer_encoding() {
        let (tx, rx) = mpsc::channel::<LiveRpcEnvelope>();
        let ui_thread = thread::spawn(move || {
            if let Ok(env) = rx.recv() {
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
}
