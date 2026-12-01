//! The HTTP side of the MCP server: MCP Streamable HTTP on `/mcp`, package uploads on
//! `POST /packages`. Plain HTTP only. With a token both paths need `Authorization: Bearer <token>`.
//! On a loopback address the `Host` and `Origin` headers must be local, so a web page cannot reach
//! the server through DNS rebinding.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use bytes::Bytes;
use http::{header, Method, Request, Response, StatusCode};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::{StreamableHttpServerConfig, StreamableHttpService};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;
use tower_service::Service as _;

use super::server::{JobSender, Server};

/// The port the editor listens on until the user picks another.
pub const DEFAULT_PORT: u16 = 47615;
/// The largest package `POST /packages` (or a `url` download) takes.
pub const MAX_UPLOAD_BYTES: u64 = 512 * 1024 * 1024;
/// How long an upload waits for `package_install`.
pub const UPLOAD_LIFETIME: Duration = Duration::from_secs(60 * 60);
/// The largest MCP message: a `data_base64` package and some room.
const MAX_MCP_BODY_BYTES: usize = 48 * 1024 * 1024;

/// Where and how the server listens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpOptions {
    pub bind: IpAddr,
    pub port: u16,
    /// Empty: no authentication.
    pub token: String,
}

impl HttpOptions {
    /// Reads the address the user typed; a host name is not taken, so what is bound is clear.
    pub fn parse(bind: &str, port: u16, token: &str) -> Result<Self, String> {
        let text = bind.trim();
        let text = text.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')).unwrap_or(text);
        let bind: IpAddr = if text.eq_ignore_ascii_case("localhost") { IpAddr::from([127, 0, 0, 1]) } else { text.parse().map_err(|_| format!("{bind} is not an IP address, such as 127.0.0.1 or 0.0.0.0"))? };
        Ok(Self { bind, port, token: token.trim().to_owned() })
    }

    /// Whether anyone on the network can control the editor.
    pub fn open_to_network(&self) -> bool {
        !self.bind.is_loopback() && self.token.is_empty()
    }
}

/// Packages sent with `POST /packages`, kept in a temporary folder until installed or expired.
pub struct Uploads {
    dir: PathBuf,
    entries: Mutex<HashMap<String, (PathBuf, Instant)>>,
    next: AtomicU64,
}

impl Uploads {
    fn new() -> Result<Self, String> {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let parent = std::env::temp_dir().join("gpufx-mcp-uploads");
        remove_stale_folders(&parent);
        let dir = parent.join(format!("{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).map_err(|e| format!("creating {} failed: {e}", dir.display()))?;
        Ok(Self { dir, entries: Mutex::default(), next: AtomicU64::new(0) })
    }

    /// An id nobody can guess from the others.
    fn new_id(&self) -> String {
        let mut hash = Sha256::new();
        hash.update(self.next.fetch_add(1, Ordering::SeqCst).to_le_bytes());
        hash.update(std::process::id().to_le_bytes());
        hash.update(SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos().to_le_bytes());
        hash.update((self as *const Self as usize).to_le_bytes());
        hash.update(format!("{:?}", Instant::now()).as_bytes());
        hash.finalize().iter().take(16).map(|byte| format!("{byte:02x}")).collect()
    }

    /// A new file in the folder, for a package received some other way.
    pub fn new_file(&self) -> Result<PathBuf, String> {
        self.sweep();
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        Ok(self.dir.join(format!("{}.zip", self.new_id())))
    }

    fn register(&self, file: PathBuf) -> String {
        let id = file.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_else(|| self.new_id());
        self.entries.lock().unwrap_or_else(|p| p.into_inner()).insert(id.clone(), (file, Instant::now()));
        id
    }

    /// The file of upload `id`, which is no longer listed: the install deletes it.
    pub fn take(&self, id: &str) -> Option<PathBuf> {
        self.sweep();
        self.entries.lock().unwrap_or_else(|p| p.into_inner()).remove(id).map(|(file, _)| file)
    }

    /// Deletes the uploads older than [`UPLOAD_LIFETIME`].
    fn sweep(&self) {
        let mut entries = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        entries.retain(|_, (file, at)| {
            let keep = at.elapsed() < UPLOAD_LIFETIME;
            if !keep {
                let _ = std::fs::remove_file(file);
            }
            keep
        });
    }
}

impl Drop for Uploads {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Removes what an editor that was killed left: folders untouched for longer than an upload lives.
fn remove_stale_folders(parent: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(parent) else { return };
    for entry in entries.flatten() {
        let stale = entry.metadata().and_then(|meta| meta.modified()).ok().and_then(|at| at.elapsed().ok()).is_some_and(|age| age > UPLOAD_LIFETIME * 2);
        if stale {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

type Body = BoxBody<Bytes, Infallible>;

fn text(status: StatusCode, message: &str) -> Response<Body> {
    let mut response = Response::new(Full::new(Bytes::from(message.to_owned())).boxed());
    *response.status_mut() = status;
    response.headers_mut().insert(header::CONTENT_TYPE, header::HeaderValue::from_static("text/plain; charset=utf-8"));
    response
}

fn json(status: StatusCode, value: &serde_json::Value) -> Response<Body> {
    let mut response = Response::new(Full::new(Bytes::from(value.to_string())).boxed());
    *response.status_mut() = status;
    response.headers_mut().insert(header::CONTENT_TYPE, header::HeaderValue::from_static("application/json"));
    response
}

/// The host of a `Host` value or of an origin's authority, without port, lower-cased.
fn host_of(authority: &str) -> String {
    let authority = authority.trim().to_ascii_lowercase();
    if let Some(rest) = authority.strip_prefix('[') {
        return rest.split(']').next().map(|host| format!("[{host}]")).unwrap_or_default();
    }
    authority.split(':').next().unwrap_or_default().to_owned()
}

fn is_local_host(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "[::1]") || host.parse::<std::net::Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
}

/// Whether a browser `Origin` is a page of this machine. `null` (a file or sandboxed page) is not.
pub fn is_local_origin(origin: &str) -> bool {
    let Some((scheme, rest)) = origin.trim().split_once("://") else { return false };
    matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https") && is_local_host(&host_of(rest.split('/').next().unwrap_or_default()))
}

/// Compares without stopping at the first difference.
fn same_secret(given: &[u8], wanted: &[u8]) -> bool {
    given.len() == wanted.len() && given.iter().zip(wanted).fold(0u8, |diff, (a, b)| diff | (a ^ b)) == 0
}

struct Shared {
    options: HttpOptions,
    mcp: StreamableHttpService<Server, LocalSessionManager>,
    uploads: Arc<Uploads>,
}

impl Shared {
    /// The answer to a request that may not go further.
    fn refusal<B>(&self, request: &Request<B>) -> Option<Response<Body>> {
        let headers = request.headers();
        if self.options.bind.is_loopback() {
            let host = headers.get(header::HOST).and_then(|value| value.to_str().ok()).map(host_of);
            if !host.as_deref().is_some_and(is_local_host) {
                return Some(text(StatusCode::FORBIDDEN, "this server only answers requests for localhost"));
            }
            if let Some(origin) = headers.get(header::ORIGIN) {
                if !origin.to_str().is_ok_and(is_local_origin) {
                    return Some(text(StatusCode::FORBIDDEN, "requests from web pages of other sites are refused"));
                }
            }
        }
        if !self.options.token.is_empty() {
            let wanted = format!("Bearer {}", self.options.token);
            let given = headers.get(header::AUTHORIZATION).map(|value| value.as_bytes()).unwrap_or_default();
            if !same_secret(given, wanted.as_bytes()) {
                let mut response = text(StatusCode::UNAUTHORIZED, "a valid Authorization: Bearer <token> header is required");
                response.headers_mut().insert(header::WWW_AUTHENTICATE, header::HeaderValue::from_static("Bearer"));
                return Some(response);
            }
        }
        None
    }

    async fn handle(self: Arc<Self>, request: Request<Incoming>) -> Response<Body> {
        if let Some(response) = self.refusal(&request) {
            return response;
        }
        match request.uri().path() {
            "/mcp" => match self.mcp.clone().call(request).await {
                Ok(response) => response,
                Err(never) => match never {},
            },
            "/packages" if request.method() == Method::POST => self.upload(request).await,
            "/packages" => text(StatusCode::METHOD_NOT_ALLOWED, "POST the package zip as the raw body"),
            _ => text(StatusCode::NOT_FOUND, "the MCP endpoint is /mcp"),
        }
    }

    /// Stores the body as a package and answers its upload id.
    async fn upload(&self, request: Request<Incoming>) -> Response<Body> {
        let too_large = || text(StatusCode::PAYLOAD_TOO_LARGE, &format!("a package may be at most {} MiB", MAX_UPLOAD_BYTES / 1024 / 1024));
        let declared = request.headers().get(header::CONTENT_LENGTH).and_then(|value| value.to_str().ok()).and_then(|value| value.parse::<u64>().ok());
        if declared.is_some_and(|length| length > MAX_UPLOAD_BYTES) {
            return too_large();
        }
        let file = match self.uploads.new_file() {
            Ok(file) => file,
            Err(message) => return text(StatusCode::INTERNAL_SERVER_ERROR, &message),
        };
        let written = async {
            let mut out = tokio::fs::File::create(&file).await.map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            let mut body = request.into_body();
            let mut total = 0u64;
            while let Some(frame) = body.frame().await {
                let frame = frame.map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
                if let Ok(data) = frame.into_data() {
                    total += data.len() as u64;
                    if total > MAX_UPLOAD_BYTES {
                        return Err((StatusCode::PAYLOAD_TOO_LARGE, String::new()));
                    }
                    out.write_all(&data).await.map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                }
            }
            out.flush().await.map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            Ok(total)
        }
        .await;
        match written {
            Ok(0) => {
                let _ = tokio::fs::remove_file(&file).await;
                text(StatusCode::BAD_REQUEST, "the body is empty: POST the package zip as the raw body")
            }
            Ok(bytes) => {
                let id = self.uploads.register(file);
                json(StatusCode::OK, &serde_json::json!({ "upload_id": id, "bytes": bytes, "expires_in_seconds": UPLOAD_LIFETIME.as_secs() }))
            }
            Err((status, message)) => {
                let _ = tokio::fs::remove_file(&file).await;
                if status == StatusCode::PAYLOAD_TOO_LARGE {
                    too_large()
                } else {
                    text(status, &message)
                }
            }
        }
    }
}

/// The running server. Dropping it stops it.
pub struct McpHttpServer {
    address: SocketAddr,
    cancel: CancellationToken,
    thread: Option<JoinHandle<()>>,
}

/// Why the server did not start, in words for the user.
fn bind_error(address: SocketAddr, error: &std::io::Error) -> String {
    match error.kind() {
        std::io::ErrorKind::AddrInUse => format!("port {} is in use (another editor window or program listens on it); choose another port", address.port()),
        std::io::ErrorKind::AddrNotAvailable => format!("{} is not an address of this machine", address.ip()),
        std::io::ErrorKind::PermissionDenied => format!("listening on {address} is not allowed ({error})"),
        _ => format!("listening on {address} failed: {error}"),
    }
}

impl McpHttpServer {
    /// Listens on `options` and runs the calls on the session of `jobs`. Port 0 takes a free port.
    pub fn start(options: HttpOptions, jobs: JobSender) -> Result<Self, String> {
        let wanted = SocketAddr::new(options.bind, options.port);
        let listener = TcpListener::bind(wanted).map_err(|e| bind_error(wanted, &e))?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let address = listener.local_addr().map_err(|e| e.to_string())?;
        let uploads = Arc::new(Uploads::new()?);
        let cancel = CancellationToken::new();
        let server = Server::new(jobs, uploads.clone());
        // The Host and Origin checks are done for both paths in `Shared::refusal`.
        let config = StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true)
            .with_sse_keep_alive(None)
            .with_cancellation_token(cancel.child_token())
            .with_max_request_body_bytes(MAX_MCP_BODY_BYTES)
            .disable_allowed_hosts()
            .disable_allowed_origins();
        let mcp = StreamableHttpService::new(move || Ok(server.clone()), Arc::new(LocalSessionManager::default()), config);
        let shared = Arc::new(Shared { options, mcp, uploads });
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("mcp-http").enable_all().build().map_err(|e| e.to_string())?;
        let stop = cancel.clone();
        let thread = std::thread::Builder::new()
            .name("mcp-http".to_owned())
            .spawn(move || {
                runtime.block_on(async move {
                    let Ok(listener) = tokio::net::TcpListener::from_std(listener) else { return };
                    loop {
                        let accepted = tokio::select! {
                            () = stop.cancelled() => break,
                            accepted = listener.accept() => accepted,
                        };
                        let Ok((stream, _)) = accepted else { continue };
                        let shared = shared.clone();
                        tokio::spawn(async move {
                            let service = hyper::service::service_fn(move |request| {
                                let shared = shared.clone();
                                async move { Ok::<_, Infallible>(shared.handle(request).await) }
                            });
                            let _ = hyper::server::conn::http1::Builder::new().serve_connection(TokioIo::new(stream), service).await;
                        });
                    }
                });
                // Open connections end with the runtime.
                runtime.shutdown_timeout(Duration::from_millis(200));
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { address, cancel, thread: Some(thread) })
    }

    /// Where it listens, with the port it got.
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// The MCP endpoint, as a client is given it.
    pub fn url(&self) -> String {
        format!("http://{}/mcp", self.address)
    }

    /// Blocks until the server stops.
    pub fn wait(mut self) {
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for McpHttpServer {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(thread) = self.thread.take() {
            // Runs on the UI thread: wait a moment for the port to be free again, not longer.
            let started = Instant::now();
            while !thread.is_finished() && started.elapsed() < Duration::from_secs(1) {
                std::thread::sleep(Duration::from_millis(5));
            }
            if thread.is_finished() {
                let _ = thread.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_pages_of_this_machine_are_local_origins() {
        for origin in ["http://localhost", "http://localhost:3000", "https://127.0.0.1:8443", "http://[::1]:80"] {
            assert!(is_local_origin(origin), "{origin}");
        }
        for origin in ["null", "http://evil.example", "http://localhost.evil.example", "http://127.0.0.1.nip.io", "file://", "chrome-extension://abc"] {
            assert!(!is_local_origin(origin), "{origin}");
        }
    }

    #[test]
    fn hosts_lose_their_port() {
        assert_eq!(host_of("127.0.0.1:47615"), "127.0.0.1");
        assert_eq!(host_of("[::1]:47615"), "[::1]");
        assert_eq!(host_of("LocalHost"), "localhost");
    }

    #[test]
    fn an_address_must_be_an_ip_and_only_an_open_bind_without_token_warns() {
        assert_eq!(HttpOptions::parse("localhost", 1, "").unwrap().bind, IpAddr::from([127, 0, 0, 1]));
        assert!(HttpOptions::parse("my-pc", 1, "").is_err());
        assert!(!HttpOptions::parse("127.0.0.1", 1, "").unwrap().open_to_network());
        assert!(HttpOptions::parse("0.0.0.0", 1, "").unwrap().open_to_network());
        assert!(!HttpOptions::parse("0.0.0.0", 1, "secret").unwrap().open_to_network());
        assert!(HttpOptions::parse("[::]", 1, "").unwrap().open_to_network());
    }

    #[test]
    fn secrets_compare_whole() {
        assert!(same_secret(b"Bearer a", b"Bearer a"));
        assert!(!same_secret(b"Bearer b", b"Bearer a"));
        assert!(!same_secret(b"Bearer", b"Bearer a"));
    }
}
