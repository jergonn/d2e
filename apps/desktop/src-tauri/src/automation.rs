//! Local automation API used by the external DSH plugin.
//!
//! The desktop host owns the workspace; this module exposes the same validated
//! [`AppState`] operations to an external process over a small HTTP/1.1 API
//! bound to loopback only. Every request must carry the random bearer token
//! that is published, together with host and port, in an atomically written
//! discovery file (default `<app data>/d2e-automation.json`, overridable with
//! `D2E_CONTROL_FILE`).
//!
//! The server deliberately uses only `std::net`: one thread accepts
//! connections and one short-lived thread handles a single request per
//! connection. Every response closes the connection. Request handling calls
//! the existing [`AppState`] methods, so domain validation and error codes stay
//! exactly the same as for the Tauri commands, and both entry points share one
//! workspace behind the same mutex. Authenticated `POST /v1/presence`
//! heartbeats mark the DSH plugin as connected for the UI indicator.

use crate::error::ApiError;
use crate::state::{AppState, SnapshotData};
use d2e_core::{ConstraintKind, PartGeometryView, Project, ProjectTemplate, Workspace};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

/// Default discovery file name inside the per-user app data directory.
pub(crate) const DISCOVERY_FILE_NAME: &str = "d2e-automation.json";

const HOST: &str = "127.0.0.1";
const PRODUCT: &str = "3D2Everything";
const DISCOVERY_VERSION: u32 = 1;
const API_VERSION: &str = "1";
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(15);
const WRITE_TIMEOUT: Duration = Duration::from_secs(15);

static NEXT_DISCOVERY_TEMP: AtomicU64 = AtomicU64::new(0);

/// Callback invoked after an automation request that may have changed project
/// state. The desktop host uses it to tell the webview to refresh its snapshot.
pub(crate) type ChangeNotifier = Arc<dyn Fn() + Send + Sync>;

/// Closed-loop context returned after every state read and domain mutation.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AutomationState {
    pub active_project_id: String,
    pub project: Option<Project>,
    pub projects: Vec<ProjectSummary>,
    pub geometries: Vec<PartGeometryView>,
    pub projects_root: String,
}

/// Project list entry in [`AutomationState`].
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProjectSummary {
    pub id: String,
    pub name: String,
}

/// Contents of the discovery file the external plugin reads to find the server.
#[derive(Debug, Serialize)]
struct DiscoveryFile<'a> {
    product: &'static str,
    version: u32,
    host: &'static str,
    port: u16,
    token: &'a str,
    pid: u32,
}

/// Running automation server. Dropping it stops the accept loop and removes
/// the discovery file if it still belongs to this instance (same token).
pub(crate) struct AutomationServer {
    port: u16,
    discovery_path: PathBuf,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    /// Kept for the lifetime of the server; tests also use it to authenticate.
    #[allow(dead_code)]
    token: String,
}

impl AutomationServer {
    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    pub(crate) fn discovery_path(&self) -> &Path {
        &self.discovery_path
    }

    #[cfg(test)]
    fn token(&self) -> &str {
        &self.token
    }
}

impl Drop for AutomationServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        // Only remove a discovery file that still carries our token, so a
        // second instance that reused the path keeps its own file.
        let ours = std::fs::read(&self.discovery_path)
            .ok()
            .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
            .and_then(|value| {
                value
                    .get("token")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .is_some_and(|token| token == self.token);
        if ours {
            let _ = std::fs::remove_file(&self.discovery_path);
        }
    }
}

/// Discovery file location: `D2E_CONTROL_FILE` when set and non-blank (the
/// value is trimmed, matching the DSH plugin), otherwise
/// `<app data dir>/d2e-automation.json`.
pub(crate) fn discovery_path(app_data_dir: &Path) -> PathBuf {
    match std::env::var("D2E_CONTROL_FILE") {
        Ok(raw) if !raw.trim().is_empty() => PathBuf::from(raw.trim()),
        _ => app_data_dir.join(DISCOVERY_FILE_NAME),
    }
}

/// Port from `D2E_AUTOMATION_PORT` (default 0 = ephemeral). An unparsable
/// value is reported and treated as 0 so a typo never prevents startup.
fn configured_port() -> u16 {
    match std::env::var("D2E_AUTOMATION_PORT") {
        Ok(raw) => raw.trim().parse::<u16>().unwrap_or_else(|_| {
            eprintln!("3D2Everything: ignoring invalid D2E_AUTOMATION_PORT={raw:?}");
            0
        }),
        Err(_) => 0,
    }
}

/// Start the server using the process environment. Failures are returned for
/// the caller to log; startup never panics.
pub(crate) fn start_from_env(
    state: AppState,
    app_data_dir: &Path,
    notifier: Option<ChangeNotifier>,
) -> Result<AutomationServer, String> {
    start_with_notifier(
        state,
        configured_port(),
        discovery_path(app_data_dir),
        notifier,
    )
}

/// Bind `127.0.0.1:<port>`, generate a fresh token, publish the discovery file
/// atomically and start accepting authorized requests.
#[cfg(test)]
pub(crate) fn start(
    state: AppState,
    port: u16,
    discovery_path: PathBuf,
) -> Result<AutomationServer, String> {
    start_with_notifier(state, port, discovery_path, None)
}

fn start_with_notifier(
    state: AppState,
    port: u16,
    discovery_path: PathBuf,
    notifier: Option<ChangeNotifier>,
) -> Result<AutomationServer, String> {
    let token = generate_token()?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .map_err(|error| format!("failed to bind {HOST}:{port}: {error}"))?;
    let bound_port = listener
        .local_addr()
        .map_err(|error| format!("failed to read the bound automation address: {error}"))?
        .port();
    listener
        .set_nonblocking(true)
        .map_err(|error| format!("failed to configure the automation listener: {error}"))?;

    let discovery = DiscoveryFile {
        product: PRODUCT,
        version: DISCOVERY_VERSION,
        host: HOST,
        port: bound_port,
        token: &token,
        pid: std::process::id(),
    };
    if let Err(error) = write_discovery_file(&discovery_path, &discovery) {
        return Err(format!(
            "failed to write the automation discovery file {}: {error}",
            discovery_path.display()
        ));
    }

    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let thread_token = Arc::new(token.clone());
    let spawned = std::thread::Builder::new()
        .name("d2e-automation".to_owned())
        .spawn(move || accept_loop(listener, state, thread_token, thread_stop, notifier));
    let thread = match spawned {
        Ok(thread) => thread,
        Err(error) => {
            let _ = std::fs::remove_file(&discovery_path);
            return Err(format!(
                "failed to start the automation listener thread: {error}"
            ));
        }
    };

    Ok(AutomationServer {
        port: bound_port,
        discovery_path,
        stop,
        thread: Some(thread),
        token,
    })
}

/// 32 random bytes from the OS RNG, rendered as 64 lowercase hex characters.
fn generate_token() -> Result<String, String> {
    use std::fmt::Write as _;

    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|error| format!("failed to generate the automation token: {error}"))?;
    let mut token = String::with_capacity(64);
    for byte in bytes {
        let _ = write!(token, "{byte:02x}");
    }
    Ok(token)
}

/// Write the discovery file atomically: a uniquely named sibling temp file is
/// created with owner-only permissions (0600 on Unix; Windows inherits the
/// user's app-data ACL) and renamed over the destination.
fn write_discovery_file(path: &Path, discovery: &DiscoveryFile<'_>) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let mut contents = serde_json::to_vec(discovery)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    contents.push(b'\n');
    let file_name = path.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "the automation discovery path has no file name",
        )
    })?;
    let serial = NEXT_DISCOVERY_TEMP.fetch_add(1, Ordering::Relaxed);
    let temp_path = path.with_file_name(format!(
        ".{}.{}.{}.tmp",
        file_name.to_string_lossy(),
        std::process::id(),
        serial
    ));
    let _ = std::fs::remove_file(&temp_path);

    let write_result = (|| -> io::Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp_path)?;
        file.write_all(&contents)?;
        file.flush()?;
        // Durability is best effort; rename atomicity is what readers rely on.
        let _ = file.sync_all();
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = std::fs::remove_file(&temp_path);
        return Err(error);
    }
    if let Err(error) = std::fs::rename(&temp_path, path) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(error);
    }
    Ok(())
}

fn accept_loop(
    listener: TcpListener,
    state: AppState,
    token: Arc<String>,
    stop: Arc<AtomicBool>,
    notifier: Option<ChangeNotifier>,
) {
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _peer)) => {
                if stream.set_nonblocking(false).is_err() {
                    continue;
                }
                let state = state.clone();
                let token = Arc::clone(&token);
                let notifier = notifier.clone();
                let spawned = std::thread::Builder::new()
                    .name("d2e-automation-conn".to_owned())
                    .spawn(move || handle_connection(stream, state, token, notifier));
                if spawned.is_err() {
                    eprintln!("3D2Everything: could not spawn an automation connection thread");
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => {
                // Listener errors (for example a transient resource limit) are
                // logged and the loop keeps serving.
                eprintln!("3D2Everything: automation accept error: {error}");
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

fn handle_connection(
    mut stream: TcpStream,
    state: AppState,
    token: Arc<String>,
    notifier: Option<ChangeNotifier>,
) {
    let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
    let _ = stream.set_nodelay(true);
    let response = match read_request(&mut stream) {
        Ok(request) => {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                route_request(&state, &token, &request, notifier.as_ref())
            })) {
                Ok(response) => response,
                Err(_) => failure_response(ApiError::new(
                    "internal_error",
                    "the automation server could not complete the request",
                )),
            }
        }
        Err(RequestError::Io) => return,
        Err(RequestError::Malformed(message)) => {
            failure_response(ApiError::new("invalid_request", message))
        }
        Err(RequestError::HeadersTooLarge) => failure_response(ApiError::new(
            "invalid_request",
            format!("request headers exceed {MAX_HEADER_BYTES} bytes"),
        )),
        Err(RequestError::BodyTooLarge) => failure_response(ApiError::new(
            "body_too_large",
            format!("request body exceeds {MAX_BODY_BYTES} bytes"),
        )),
    };
    let _ = write_response(&mut stream, &response);
}

// ---------------------------------------------------------------------------
// Request parsing.
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct Request {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    /// `X-D2E-Token` or `Authorization: Bearer <token>` must equal the
    /// per-process token. Comparison scans every byte of both values.
    fn is_authorized(&self, expected: &str) -> bool {
        let header = |name: &str| {
            self.headers
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        };
        if let Some(value) = header("x-d2e-token") {
            if constant_time_eq(value.trim().as_bytes(), expected.as_bytes()) {
                return true;
            }
        }
        if let Some(value) = header("authorization") {
            if let Some((scheme, credential)) = value.trim().split_once(' ') {
                if scheme.eq_ignore_ascii_case("bearer")
                    && constant_time_eq(credential.trim().as_bytes(), expected.as_bytes())
                {
                    return true;
                }
            }
        }
        false
    }
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (a, b) in left.iter().zip(right) {
        difference |= a ^ b;
    }
    difference == 0
}

#[derive(Debug)]
enum RequestError {
    Io,
    Malformed(&'static str),
    HeadersTooLarge,
    BodyTooLarge,
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Read one HTTP/1.1 request with bounded headers (64 KiB) and body (8 MiB).
/// `Transfer-Encoding` is rejected; only `Content-Length` bodies are accepted.
fn read_request(stream: &mut TcpStream) -> Result<Request, RequestError> {
    let mut buffer: Vec<u8> = Vec::with_capacity(4096);
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        if let Some(position) = find_bytes(&buffer, b"\r\n\r\n") {
            break position;
        }
        if buffer.len() > MAX_HEADER_BYTES {
            return Err(RequestError::HeadersTooLarge);
        }
        let read = stream.read(&mut chunk).map_err(|_| RequestError::Io)?;
        if read == 0 {
            return Err(RequestError::Io);
        }
        buffer.extend_from_slice(&chunk[..read]);
    };
    if header_end > MAX_HEADER_BYTES {
        return Err(RequestError::HeadersTooLarge);
    }
    let header_text = std::str::from_utf8(&buffer[..header_end])
        .map_err(|_| RequestError::Malformed("request headers are not valid UTF-8"))?;
    let mut lines = header_text.split("\r\n");
    let request_line = lines
        .next()
        .ok_or(RequestError::Malformed("missing request line"))?;
    let mut parts = request_line.split(' ');
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    let version = parts.next().unwrap_or("");
    if method.is_empty() || target.is_empty() || version.is_empty() || parts.next().is_some() {
        return Err(RequestError::Malformed("malformed request line"));
    }
    if !version.starts_with("HTTP/1.") {
        return Err(RequestError::Malformed("unsupported HTTP version"));
    }
    if !method.bytes().all(|byte| byte.is_ascii_alphabetic()) {
        return Err(RequestError::Malformed("malformed request method"));
    }
    let path = target.split('?').next().unwrap_or(target);
    if !path.starts_with('/') {
        return Err(RequestError::Malformed(
            "request target must be an absolute path",
        ));
    }

    let mut headers = Vec::new();
    let mut content_length: Option<usize> = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            return Err(RequestError::Malformed("malformed header line"));
        };
        if name.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err(RequestError::Malformed("malformed header name"));
        }
        let name = name.to_ascii_lowercase();
        let value = value.trim();
        if name == "content-length" {
            if content_length.is_some() {
                return Err(RequestError::Malformed("duplicate Content-Length header"));
            }
            let length = value
                .parse::<u64>()
                .map_err(|_| RequestError::Malformed("invalid Content-Length header"))?;
            if length > MAX_BODY_BYTES as u64 {
                return Err(RequestError::BodyTooLarge);
            }
            content_length = Some(length as usize);
        } else if name == "transfer-encoding" {
            return Err(RequestError::Malformed(
                "Transfer-Encoding is not supported",
            ));
        }
        headers.push((name, value.to_owned()));
    }

    let content_length = content_length.unwrap_or(0);
    let mut body = buffer[header_end + 4..].to_vec();
    while body.len() < content_length {
        let read = stream.read(&mut chunk).map_err(|_| RequestError::Io)?;
        if read == 0 {
            return Err(RequestError::Malformed(
                "request body is shorter than Content-Length",
            ));
        }
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(content_length);
    Ok(Request {
        method: method.to_owned(),
        path: path.to_owned(),
        headers,
        body,
    })
}

// ---------------------------------------------------------------------------
// Responses and routing.
// ---------------------------------------------------------------------------

struct HttpResponse {
    status: u16,
    body: String,
    headers: Vec<(&'static str, &'static str)>,
}

fn failure_response(error: ApiError) -> HttpResponse {
    let status = error_status(&error);
    let mut headers = Vec::new();
    if status == 401 {
        headers.push(("WWW-Authenticate", "Bearer"));
    }
    HttpResponse {
        status,
        body: serde_json::json!({ "ok": false, "error": error }).to_string(),
        headers,
    }
}

/// Protocol codes have fixed statuses; domain errors keep their code/message
/// and get a status derived from the code.
fn error_status(error: &ApiError) -> u16 {
    match error.code.as_str() {
        "invalid_request" => 400,
        "unauthorized" => 401,
        "not_found" => 404,
        "method_not_allowed" => 405,
        "body_too_large" => 413,
        "invalid_sculta_script" | "sculta_evaluation_failed" | "sculta_invalid_geometry" => 422,
        "internal_error" | "state_unavailable" => 500,
        "sculta_not_available" => 503,
        code if code.ends_with("_not_found") => 404,
        code if code.starts_with("workspace_") => 500,
        "constraint_conflict"
        | "duplicate_project_name"
        | "duplicate_part_name"
        | "duplicate_assembly_name" => 409,
        _ => 400,
    }
}

fn write_response(stream: &mut TcpStream, response: &HttpResponse) -> io::Result<()> {
    let reason = match response.status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Payload Too Large",
        422 => "Unprocessable Entity",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Error",
    };
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n",
        response.status,
        reason,
        response.body.len()
    );
    for (name, value) in &response.headers {
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(response.body.as_bytes())?;
    stream.flush()
}

fn route_request(
    state: &AppState,
    token: &str,
    request: &Request,
    notifier: Option<&ChangeNotifier>,
) -> HttpResponse {
    if !request.is_authorized(token) {
        return failure_response(ApiError::new(
            "unauthorized",
            "missing or invalid automation token",
        ));
    }
    let Some(route) = Route::from_path(&request.path) else {
        return failure_response(ApiError::new("not_found", "unknown automation route"));
    };
    if request.method != route.method() {
        let mut response = failure_response(ApiError::new(
            "method_not_allowed",
            format!("{} requires {}", request.path, route.method()),
        ));
        response.headers.push(("Allow", route.method()));
        return response;
    }
    // Health and presence stay responsive while a long operation (for
    // example a Sculta run) is in flight; every other route takes the shared
    // operation lock before project preselection and dispatch.
    let (outcome, selection_changed) = if route.takes_operation_lock() {
        let _operation = state.lock_automation_operation();
        let before = state.active_project_id().ok();
        let outcome = route.dispatch(state, request);
        let after = state.active_project_id().ok();
        (outcome, before != after)
    } else {
        (route.dispatch(state, request), false)
    };
    // A read-only route can still change the active project through `projectId`
    // preselection (POST /v1/parts/script); notify whenever that happened.
    if route.may_change_state() || selection_changed {
        if let Some(notify) = notifier {
            notify();
        }
    }
    match outcome {
        Ok(data) => HttpResponse {
            status: 200,
            body: serde_json::json!({ "ok": true, "data": data }).to_string(),
            headers: Vec::new(),
        },
        Err(error) => failure_response(error),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    Health,
    State,
    Presence,
    ProjectState,
    Refresh,
    Undo,
    Redo,
    CreateProject,
    SwitchProject,
    CreatePart,
    CreateAssembly,
    AddInstance,
    RemoveInstance,
    SetTransform,
    SetFixed,
    AddConstraint,
    RemoveConstraint,
    LoadScript,
    GenerateGeometry,
    ExportGeometry,
    ExportProject,
}

impl Route {
    fn from_path(path: &str) -> Option<Self> {
        Some(match path {
            "/v1/health" => Self::Health,
            "/v1/state" => Self::State,
            "/v1/presence" => Self::Presence,
            "/v1/projects/state" => Self::ProjectState,
            "/v1/refresh" => Self::Refresh,
            "/v1/undo" => Self::Undo,
            "/v1/redo" => Self::Redo,
            "/v1/projects" => Self::CreateProject,
            "/v1/projects/active" => Self::SwitchProject,
            "/v1/parts" => Self::CreatePart,
            "/v1/assemblies" => Self::CreateAssembly,
            "/v1/assemblies/instances" => Self::AddInstance,
            "/v1/assemblies/instances/remove" => Self::RemoveInstance,
            "/v1/assemblies/instances/transform" => Self::SetTransform,
            "/v1/assemblies/instances/fixed" => Self::SetFixed,
            "/v1/assemblies/constraints" => Self::AddConstraint,
            "/v1/assemblies/constraints/remove" => Self::RemoveConstraint,
            "/v1/parts/script" => Self::LoadScript,
            "/v1/parts/geometry/generate" => Self::GenerateGeometry,
            "/v1/parts/geometry/export" => Self::ExportGeometry,
            "/v1/projects/export" => Self::ExportProject,
            _ => return None,
        })
    }

    fn method(self) -> &'static str {
        match self {
            Self::Health | Self::State => "GET",
            _ => "POST",
        }
    }

    /// Whether a request may change projects, state visible in a snapshot, or
    /// exported files. Failed mutations still notify so a partially persisted
    /// operation (for example a saved recipe after a Sculta error) is refreshed.
    fn may_change_state(self) -> bool {
        !matches!(
            self,
            Self::Health | Self::State | Self::Presence | Self::LoadScript
        )
    }

    /// Health and presence never wait for the automation operation lock.
    fn takes_operation_lock(self) -> bool {
        !matches!(self, Self::Health | Self::Presence)
    }

    fn dispatch(self, state: &AppState, request: &Request) -> Result<Value, ApiError> {
        match self {
            Self::Health => Ok(serde_json::json!({
                "name": PRODUCT,
                "version": env!("CARGO_PKG_VERSION"),
                "apiVersion": API_VERSION,
                "pid": std::process::id(),
                "projectsRoot": state.projects_root()?,
            })),
            Self::State => current_state(state),
            Self::Presence => {
                parse_empty_object(&request.body)?;
                state.mark_dsh_seen();
                Ok(serde_json::json!({ "connected": true }))
            }
            _ => {
                // Every other route is a POST. Parse its body once so an
                // optional `projectId` can select the target project before
                // the route's own fields are validated and dispatched.
                let body = parse_json_object(&request.body)?;
                let project_id = match body.get("projectId") {
                    Some(Value::String(project_id)) => Some(project_id.as_str()),
                    Some(_) => return Err(invalid_request("`projectId` must be a string")),
                    None => None,
                };
                self.dispatch_post(state, &body, project_id)
            }
        }
    }

    fn dispatch_post(
        self,
        state: &AppState,
        body: &Value,
        project_id: Option<&str>,
    ) -> Result<Value, ApiError> {
        // Every synchronous arm runs project selection, field validation, the
        // workspace action and (for state routes) snapshot building under the
        // single workspace guard provided by the AppState helpers. Tauri UI
        // commands take that same guard, so they cannot slip a project switch
        // or project creation between target selection and the action.
        match self {
            Self::Health | Self::State | Self::Presence => Err(ApiError::new(
                "internal_error",
                "this automation route has no POST dispatch",
            )),
            Self::ProjectState => scoped_state(state, project_id, |_| Ok(())),
            Self::Refresh => scoped_state(state, project_id, |workspace| {
                workspace.reload()?;
                Ok(())
            }),
            Self::Undo => scoped_state(state, project_id, |workspace| {
                workspace.undo()?;
                Ok(())
            }),
            Self::Redo => scoped_state(state, project_id, |workspace| {
                workspace.redo()?;
                Ok(())
            }),
            Self::CreateProject => scoped_state(state, project_id, |workspace| {
                let body: CreateProjectBody = parse_body_value(body)?;
                workspace.create_project_from_template(&body.name, body.template)?;
                Ok(())
            }),
            Self::SwitchProject => scoped_state(state, project_id, |workspace| {
                let body: ProjectIdBody = parse_body_value(body)?;
                workspace.switch_project(&body.project_id)?;
                Ok(())
            }),
            Self::CreatePart => scoped_state(state, project_id, |workspace| {
                let body: NameBody = parse_body_value(body)?;
                workspace.create_part(&body.name)?;
                Ok(())
            }),
            Self::CreateAssembly => scoped_state(state, project_id, |workspace| {
                let body: NameBody = parse_body_value(body)?;
                workspace.create_assembly(&body.name)?;
                Ok(())
            }),
            Self::AddInstance => scoped_state(state, project_id, |workspace| {
                let body: InstanceBody = parse_body_value(body)?;
                workspace.add_assembly_instance(&body.assembly_id, &body.part_id)?;
                Ok(())
            }),
            Self::RemoveInstance => scoped_state(state, project_id, |workspace| {
                let body: InstanceRefBody = parse_body_value(body)?;
                workspace.remove_assembly_instance(&body.assembly_id, &body.instance_id)?;
                Ok(())
            }),
            Self::SetTransform => scoped_state(state, project_id, |workspace| {
                let body: TransformBody = parse_body_value(body)?;
                workspace.set_instance_transform(
                    &body.assembly_id,
                    &body.instance_id,
                    body.translation,
                    body.rotation,
                )?;
                Ok(())
            }),
            Self::SetFixed => scoped_state(state, project_id, |workspace| {
                let body: FixedBody = parse_body_value(body)?;
                workspace.set_instance_fixed(&body.assembly_id, &body.instance_id, body.fixed)?;
                Ok(())
            }),
            Self::AddConstraint => scoped_state(state, project_id, |workspace| {
                let body: ConstraintBody = parse_body_value(body)?;
                workspace.add_assembly_constraint(
                    &body.assembly_id,
                    body.kind,
                    &body.a_instance_id,
                    &body.a_anchor_id,
                    &body.b_instance_id,
                    &body.b_anchor_id,
                    body.offset,
                )?;
                Ok(())
            }),
            Self::RemoveConstraint => scoped_state(state, project_id, |workspace| {
                let body: ConstraintRefBody = parse_body_value(body)?;
                workspace.remove_assembly_constraint(&body.assembly_id, &body.constraint_id)?;
                Ok(())
            }),
            Self::LoadScript => state.with_project(project_id, |workspace| {
                let body: PartIdBody = parse_body_value(body)?;
                let script = workspace.load_part_script(&body.part_id)?;
                to_value(&ScriptView {
                    part_id: body.part_id,
                    script,
                })
            }),
            Self::GenerateGeometry => {
                // The initial target selection + script save and the final
                // commit + snapshot each hold the workspace lock; Sculta itself
                // runs without it. The commit rejects the result if a UI switch
                // changed the active project while Sculta was running.
                let data = tauri::async_runtime::block_on(state.generate_part_geometry_scoped(
                    project_id,
                    || {
                        let body: ScriptBody = parse_body_value(body)?;
                        Ok((body.part_id, body.script))
                    },
                ))?;
                to_value(&automation_state_from_snapshot(data))
            }
            Self::ExportGeometry => {
                // The planned job pins the selected project's script and output
                // paths, so a UI switch while Sculta runs cannot redirect it.
                let export = tauri::async_runtime::block_on(state.export_part_geometry_scoped(
                    project_id,
                    || {
                        let body: ExportBody = parse_body_value(body)?;
                        Ok((body.part_id, body.format))
                    },
                ))?;
                to_value(&export)
            }
            Self::ExportProject => {
                // Like part export, the job pins the selected project's paths;
                // no workspace lock is held while Sculta runs and the ZIP is built.
                let export = tauri::async_runtime::block_on(state.export_project_bundle_scoped(
                    project_id,
                    || {
                        let body: ProjectExportBody = parse_body_value(body)?;
                        Ok(body.formats)
                    },
                ))?;
                to_value(&export)
            }
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct NameBody {
    name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateProjectBody {
    name: String,
    /// `"empty"` (default) or `"sampleAssembly"`; any other value is a
    /// protocol-level invalid request.
    #[serde(default)]
    template: ProjectTemplate,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectIdBody {
    project_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PartIdBody {
    part_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstanceBody {
    assembly_id: String,
    part_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstanceRefBody {
    assembly_id: String,
    instance_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TransformBody {
    assembly_id: String,
    instance_id: String,
    translation: [f64; 3],
    rotation: [f64; 4],
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FixedBody {
    assembly_id: String,
    instance_id: String,
    fixed: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConstraintBody {
    assembly_id: String,
    kind: ConstraintKind,
    a_instance_id: String,
    a_anchor_id: String,
    b_instance_id: String,
    b_anchor_id: String,
    #[serde(default)]
    offset: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConstraintRefBody {
    assembly_id: String,
    constraint_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScriptBody {
    part_id: String,
    script: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportBody {
    part_id: String,
    format: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectExportBody {
    formats: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ScriptView {
    part_id: String,
    script: String,
}

fn parse_json(body: &[u8]) -> Result<Value, ApiError> {
    if body.iter().all(|byte| byte.is_ascii_whitespace()) {
        return Ok(Value::Object(serde_json::Map::new()));
    }
    serde_json::from_slice(body)
        .map_err(|error| invalid_request(format!("invalid JSON body: {error}")))
}

fn parse_json_object(body: &[u8]) -> Result<Value, ApiError> {
    let value = parse_json(body)?;
    if value.is_object() {
        Ok(value)
    } else {
        Err(invalid_request("request body must be a JSON object"))
    }
}

fn parse_empty_object(body: &[u8]) -> Result<(), ApiError> {
    parse_json_object(body).map(|_| ())
}

fn parse_body_value<T: DeserializeOwned>(value: &Value) -> Result<T, ApiError> {
    serde_json::from_value(value.clone())
        .map_err(|error| invalid_request(format!("invalid request fields: {error}")))
}

fn invalid_request(message: impl Into<String>) -> ApiError {
    ApiError::new("invalid_request", message)
}

fn to_value<T: Serialize>(value: &T) -> Result<Value, ApiError> {
    serde_json::to_value(value).map_err(|_| {
        ApiError::new(
            "internal_error",
            "failed to serialize the automation response",
        )
    })
}

/// Build the closed-loop context from one already-consistent snapshot.
fn automation_state_from_snapshot(data: SnapshotData) -> AutomationState {
    let project = data
        .projects
        .iter()
        .find(|project| project.id == data.active_project_id)
        .cloned();
    let projects = data
        .projects
        .iter()
        .map(|project| ProjectSummary {
            id: project.id.clone(),
            name: project.name.clone(),
        })
        .collect();
    AutomationState {
        active_project_id: data.active_project_id,
        project,
        projects,
        geometries: data.geometries,
        projects_root: data.projects_root,
    }
}

fn current_state(state: &AppState) -> Result<Value, ApiError> {
    let data = state.snapshot_data()?;
    to_value(&automation_state_from_snapshot(data))
}

/// Run a scoped workspace action and serialize the [`AutomationState`] built
/// from the same held workspace lock, so the response always describes the
/// action's target project.
fn scoped_state(
    state: &AppState,
    project_id: Option<&str>,
    action: impl FnOnce(&mut Workspace) -> Result<(), ApiError>,
) -> Result<Value, ApiError> {
    let data = state.with_project_snapshot(project_id, action)?;
    to_value(&automation_state_from_snapshot(data))
}

// ---------------------------------------------------------------------------
// Tests.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::DshStatus;
    use serde_json::json;
    use std::fs;
    use std::sync::atomic::AtomicUsize;
    use std::time::{SystemTime, UNIX_EPOCH};

    static NEXT_TEST_DIR: AtomicU64 = AtomicU64::new(0);

    struct TestDir {
        path: PathBuf,
    }

    impl TestDir {
        fn new(label: &str) -> Self {
            let serial = NEXT_TEST_DIR.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir().join(format!(
                "d2e-automation-{label}-{}-{nanos}-{serial}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create temporary test directory");
            Self { path }
        }

        fn projects_root(&self) -> PathBuf {
            self.path.join("projects-root")
        }

        fn app_data(&self) -> PathBuf {
            self.path.join("app-data")
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn bootstrap(dir: &TestDir) -> AppState {
        let (state, warning) = AppState::bootstrap(
            dir.projects_root(),
            dir.app_data().join(d2e_core::SESSION_FILE_NAME),
            dir.app_data().join(d2e_core::WORKSPACE_FILE_NAME),
        )
        .expect("bootstrap app state");
        assert!(warning.is_none(), "a fresh workspace must not warn");
        state
    }

    fn start_test_server(dir: &TestDir, state: AppState) -> AutomationServer {
        start(state, 0, dir.app_data().join(DISCOVERY_FILE_NAME)).expect("start automation server")
    }

    struct TestResponse {
        status: u16,
        body: Value,
    }

    fn parse_response(raw: &[u8]) -> TestResponse {
        let text = std::str::from_utf8(raw).expect("UTF-8 HTTP response");
        let (head, body) = text
            .split_once("\r\n\r\n")
            .expect("HTTP response head and body");
        let status = head
            .lines()
            .next()
            .and_then(|line| line.split(' ').nth(1))
            .and_then(|code| code.parse::<u16>().ok())
            .expect("numeric HTTP status");
        let body = serde_json::from_str(body)
            .unwrap_or_else(|error| panic!("response body is not JSON ({error}): {body:?}"));
        TestResponse { status, body }
    }

    fn send_raw(port: u16, raw: &[u8]) -> TestResponse {
        let mut stream = TcpStream::connect((HOST, port)).expect("connect to automation server");
        stream
            .set_read_timeout(Some(Duration::from_secs(60)))
            .expect("set read timeout");
        stream
            .set_write_timeout(Some(Duration::from_secs(60)))
            .expect("set write timeout");
        stream.write_all(raw).expect("write raw request");
        stream.flush().expect("flush raw request");
        let mut response = Vec::new();
        stream
            .read_to_end(&mut response)
            .expect("read raw response");
        parse_response(&response)
    }

    fn request(
        port: u16,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<&str>,
    ) -> TestResponse {
        let body = body.unwrap_or("");
        let mut raw = format!(
            "{method} {path} HTTP/1.1\r\nHost: {HOST}:{port}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        );
        if let Some(token) = token {
            raw.push_str(&format!("X-D2E-Token: {token}\r\n"));
        }
        raw.push_str("\r\n");
        raw.push_str(body);
        send_raw(port, raw.as_bytes())
    }

    fn request_with_bearer(
        port: u16,
        method: &str,
        path: &str,
        token: &str,
        body: &str,
    ) -> TestResponse {
        let raw = format!(
            "{method} {path} HTTP/1.1\r\nHost: {HOST}:{port}\r\nConnection: close\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        send_raw(port, raw.as_bytes())
    }

    fn find_by_name<'a>(items: &'a Value, name: &str) -> &'a Value {
        items
            .as_array()
            .expect("array")
            .iter()
            .find(|item| item["name"] == name)
            .unwrap_or_else(|| panic!("item named {name} must exist"))
    }

    fn find_by_id<'a>(items: &'a Value, id: &str) -> &'a Value {
        items
            .as_array()
            .expect("array")
            .iter()
            .find(|item| item["id"] == id)
            .unwrap_or_else(|| panic!("item with id {id} must exist"))
    }

    #[test]
    fn discovery_file_health_authentication_and_protocol_errors() {
        let dir = TestDir::new("health");
        let state = bootstrap(&dir);
        let discovery_path = dir.app_data().join(DISCOVERY_FILE_NAME);
        let server = start_test_server(&dir, state);
        let discovery: Value =
            serde_json::from_slice(&fs::read(&discovery_path).expect("discovery file exists"))
                .expect("discovery JSON");
        let token = discovery["token"].as_str().expect("token").to_owned();

        assert_eq!(discovery["product"], "3D2Everything");
        assert_eq!(discovery["version"], 1);
        assert_eq!(discovery["host"], "127.0.0.1");
        assert_eq!(discovery["port"].as_u64(), Some(u64::from(server.port())));
        assert!(server.port() > 0);
        assert_eq!(discovery_path, server.discovery_path());
        assert_eq!(token.len(), 64);
        assert!(token.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_eq!(token, server.token());
        assert_eq!(
            discovery["pid"].as_u64(),
            Some(u64::from(std::process::id()))
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&discovery_path)
                .expect("discovery metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "discovery file must stay owner-only");
        }

        // No token, a wrong token, and unknown routes without a token are all
        // rejected before routing.
        let unauthorized = request(server.port(), "GET", "/v1/health", None, None);
        assert_eq!(unauthorized.status, 401);
        assert_eq!(unauthorized.body["ok"], false);
        assert_eq!(unauthorized.body["error"]["code"], "unauthorized");
        let wrong = "0".repeat(64);
        let unauthorized = request(server.port(), "GET", "/v1/health", Some(&wrong), None);
        assert_eq!(unauthorized.status, 401);
        assert_eq!(unauthorized.body["error"]["code"], "unauthorized");
        let unauthorized = request(server.port(), "GET", "/v1/unknown", None, None);
        assert_eq!(unauthorized.status, 401);
        let unauthorized = request(server.port(), "POST", "/v1/health", None, Some("{}"));
        assert_eq!(
            unauthorized.status, 401,
            "authentication precedes method checks"
        );

        // X-D2E-Token and Authorization: Bearer are both accepted.
        let health = request(server.port(), "GET", "/v1/health", Some(&token), None);
        assert_eq!(health.status, 200);
        assert_eq!(health.body["ok"], true);
        assert_eq!(health.body["data"]["name"], "3D2Everything");
        assert_eq!(health.body["data"]["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(health.body["data"]["apiVersion"], "1");
        assert_eq!(health.body["data"]["pid"], std::process::id());
        assert_eq!(
            health.body["data"]["projectsRoot"],
            dir.projects_root().to_string_lossy().as_ref(),
            "health reports the projects root so the plugin can match workspace folders"
        );
        let mut health_keys: Vec<&str> = health.body["data"]
            .as_object()
            .expect("health data object")
            .keys()
            .map(String::as_str)
            .collect();
        health_keys.sort_unstable();
        assert_eq!(
            health_keys,
            vec!["apiVersion", "name", "pid", "projectsRoot", "version"],
            "health has exactly the documented fields"
        );
        let bearer = request_with_bearer(server.port(), "GET", "/v1/health", &token, "");
        assert_eq!(bearer.status, 200);
        assert_eq!(bearer.body, health.body);

        // Unknown route and wrong method use stable protocol codes.
        let missing = request(server.port(), "GET", "/v1/unknown", Some(&token), None);
        assert_eq!(missing.status, 404);
        assert_eq!(missing.body["ok"], false);
        assert_eq!(missing.body["error"]["code"], "not_found");
        let wrong_method = request(
            server.port(),
            "POST",
            "/v1/health",
            Some(&token),
            Some("{}"),
        );
        assert_eq!(wrong_method.status, 405);
        assert_eq!(wrong_method.body["ok"], false);
        assert_eq!(wrong_method.body["error"]["code"], "method_not_allowed");

        // Malformed JSON, non-object bodies and missing or mistyped fields are
        // invalid requests.
        for body in [
            "{not json".to_owned(),
            "[]".to_owned(),
            "{}".to_owned(),
            json!({ "name": 7 }).to_string(),
        ] {
            let response = request(
                server.port(),
                "POST",
                "/v1/projects",
                Some(&token),
                Some(&body),
            );
            assert_eq!(response.status, 400, "body {body:?}");
            assert_eq!(response.body["ok"], false);
            assert_eq!(response.body["error"]["code"], "invalid_request");
        }

        // An oversized declared body is rejected from the headers alone.
        let too_large = send_raw(
            server.port(),
            format!(
                "POST /v1/projects HTTP/1.1\r\nHost: {HOST}:{}\r\nX-D2E-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                server.port(),
                MAX_BODY_BYTES + 1
            )
            .as_bytes(),
        );
        assert_eq!(too_large.status, 413);
        assert_eq!(too_large.body["ok"], false);
        assert_eq!(too_large.body["error"]["code"], "body_too_large");

        // Nothing above created a project.
        let state = request(server.port(), "GET", "/v1/state", Some(&token), None);
        assert_eq!(state.status, 200);
        assert_eq!(
            state.body["data"]["projects"].as_array().map(Vec::len),
            Some(1)
        );
    }

    #[test]
    fn presence_route_is_authenticated_and_marks_shared_dsh_state() {
        let dir = TestDir::new("presence");
        let state = bootstrap(&dir);
        let server = start_test_server(&dir, state.clone());
        let token = server.token().to_owned();
        let port = server.port();

        // Nothing is connected before a heartbeat.
        assert_eq!(
            state.dsh_status(),
            DshStatus {
                connected: false,
                last_seen_ago_ms: None,
            }
        );

        // Unauthorized, wrong-method and invalid-body calls never mark presence.
        let unauthorized = request(port, "POST", "/v1/presence", None, Some("{}"));
        assert_eq!(unauthorized.status, 401);
        assert_eq!(unauthorized.body["error"]["code"], "unauthorized");
        assert!(!state.dsh_status().connected);

        let wrong_method = request(port, "GET", "/v1/presence", Some(&token), None);
        assert_eq!(wrong_method.status, 405);
        assert_eq!(wrong_method.body["error"]["code"], "method_not_allowed");
        assert!(!state.dsh_status().connected);

        for body in ["[]", "null", "{not json"] {
            let invalid = request(port, "POST", "/v1/presence", Some(&token), Some(body));
            assert_eq!(invalid.status, 400, "body {body:?}");
            assert_eq!(invalid.body["error"]["code"], "invalid_request");
            assert!(
                !state.dsh_status().connected,
                "body {body:?} must not mark presence"
            );
        }

        // A successful heartbeat returns only { connected: true } and marks the
        // presence shared with the Tauri `get_dsh_status` command.
        let heartbeat = request(port, "POST", "/v1/presence", Some(&token), Some("{}"));
        assert_eq!(heartbeat.status, 200, "{}", heartbeat.body);
        assert_eq!(
            heartbeat.body,
            json!({ "ok": true, "data": { "connected": true } })
        );
        let status = state.dsh_status();
        assert!(status.connected);
        assert!(status.last_seen_ago_ms.is_some());
        let serialized = serde_json::to_value(&status).expect("status JSON");
        assert_eq!(serialized["connected"], true);
        assert!(serialized["lastSeenAgoMs"].is_u64());
        assert_eq!(serialized.as_object().map(|object| object.len()), Some(2));
        assert!(serialized.get("last_seen_ago_ms").is_none());

        // Any JSON object is accepted, and the response stays minimal.
        let before = state.dsh_status().last_seen_ago_ms.expect("age");
        let heartbeat = request(
            port,
            "POST",
            "/v1/presence",
            Some(&token),
            Some(&json!({ "client": "dsh", "sequence": 7 }).to_string()),
        );
        assert_eq!(heartbeat.status, 200, "{}", heartbeat.body);
        assert_eq!(heartbeat.body["data"], json!({ "connected": true }));
        assert_eq!(
            heartbeat.body["data"]
                .as_object()
                .map(|object| object.len()),
            Some(1)
        );
        let after = state.dsh_status().last_seen_ago_ms.expect("age");
        assert!(after <= before, "a new heartbeat resets the age");
        assert!(state.dsh_status().connected);

        // Authorization: Bearer works for the heartbeat as well.
        let bearer = request_with_bearer(port, "POST", "/v1/presence", &token, "{}");
        assert_eq!(bearer.status, 200);
        assert_eq!(bearer.body["data"], json!({ "connected": true }));
        assert!(state.dsh_status().connected);
    }

    #[test]
    fn state_changing_routes_notify_the_workbench_and_reads_do_not() {
        let dir = TestDir::new("notify");
        let state = bootstrap(&dir);
        let notifications = Arc::new(AtomicUsize::new(0));
        let notifier_count = Arc::clone(&notifications);
        let notifier: ChangeNotifier = Arc::new(move || {
            notifier_count.fetch_add(1, Ordering::SeqCst);
        });
        let server = start_with_notifier(
            state,
            0,
            dir.app_data().join(DISCOVERY_FILE_NAME),
            Some(notifier),
        )
        .expect("start automation server with notifier");
        let token = server.token().to_owned();
        let port = server.port();
        let count = || notifications.load(Ordering::SeqCst);

        for (method, path, body) in [
            ("GET", "/v1/health", None),
            ("GET", "/v1/state", None),
            ("POST", "/v1/presence", Some("{}")),
            ("POST", "/v1/parts/script", Some(r#"{"partId":"missing"}"#)),
        ] {
            let _ = request(port, method, path, Some(&token), body);
        }
        assert_eq!(
            count(),
            0,
            "reads, presence and failed script reads must not notify"
        );

        // POST /v1/projects/state always notifies: its optional projectId
        // preselect may switch the active project.
        let project_state = request(port, "POST", "/v1/projects/state", Some(&token), Some("{}"));
        assert_eq!(project_state.status, 200, "{}", project_state.body);
        assert_eq!(
            count(),
            1,
            "the project-scoped state route notifies even for a plain read"
        );

        let unauthorized = request(port, "POST", "/v1/parts", None, Some(r#"{"name":"X"}"#));
        assert_eq!(unauthorized.status, 401);
        assert_eq!(count(), 1, "unauthorized requests must not notify");

        let created = request(
            port,
            "POST",
            "/v1/parts",
            Some(&token),
            Some(r#"{"name":"Notify Part"}"#),
        );
        assert_eq!(created.status, 200);
        assert_eq!(count(), 2, "a successful mutation notifies once");

        let duplicate = request(
            port,
            "POST",
            "/v1/parts",
            Some(&token),
            Some(r#"{"name":"Notify Part"}"#),
        );
        assert_eq!(duplicate.status, 409);
        assert_eq!(
            count(),
            3,
            "failed mutations still notify so partially saved work refreshes"
        );

        // A failed preselect still notifies, matching the failed-mutation rule.
        let unknown = request(
            port,
            "POST",
            "/v1/projects/state",
            Some(&token),
            Some(r#"{"projectId":"没有这个项目"}"#),
        );
        assert_eq!(unknown.status, 404);
        assert_eq!(unknown.body["error"]["code"], "project_not_found");
        assert_eq!(count(), 4, "a failed preselect notifies");

        // A script read does not notify on its own, but its projectId preselect
        // can switch the active project, and that switch does notify.
        let created_project = request(
            port,
            "POST",
            "/v1/projects",
            Some(&token),
            Some(r#"{"name":"通知项目"}"#),
        );
        assert_eq!(created_project.status, 200, "{}", created_project.body);
        assert_eq!(count(), 5, "creating a project notifies once");
        let created_part = request(
            port,
            "POST",
            "/v1/parts",
            Some(&token),
            Some(r#"{"projectId":"通知项目","name":"通知零件"}"#),
        );
        assert_eq!(created_part.status, 200, "{}", created_part.body);
        assert_eq!(count(), 6);
        let part_id = created_part.body["data"]["project"]["parts"][0]["id"]
            .as_str()
            .expect("part id")
            .to_owned();

        // Already on 通知项目: the script read does not switch and never notifies.
        let same_project = request(
            port,
            "POST",
            "/v1/parts/script",
            Some(&token),
            Some(&json!({ "projectId": "通知项目", "partId": part_id }).to_string()),
        );
        assert_eq!(same_project.status, 200, "{}", same_project.body);
        assert_eq!(
            count(),
            6,
            "a script read that does not switch projects must not notify"
        );

        // Preselecting the seed project through the script route switches the
        // active project, so the workbench is told to refresh.
        let switched = request(
            port,
            "POST",
            "/v1/parts/script",
            Some(&token),
            Some(&json!({ "projectId": "遥控车底盘", "partId": part_id }).to_string()),
        );
        assert_eq!(switched.status, 200, "{}", switched.body);
        assert_eq!(switched.body["data"]["partId"], part_id.as_str());
        assert_eq!(count(), 7, "a script read that switches projects notifies");
        let after_script = request(port, "GET", "/v1/state", Some(&token), None);
        assert_eq!(after_script.status, 200);
        assert_eq!(after_script.body["data"]["activeProjectId"], "遥控车底盘");

        let health = request(port, "GET", "/v1/health", Some(&token), None);
        assert_eq!(health.status, 200);
        assert_eq!(count(), 7, "health never notifies");
    }

    #[test]
    fn authorized_mutations_return_the_updated_context() {
        let dir = TestDir::new("mutations");
        let state = bootstrap(&dir);
        let server = start_test_server(&dir, state.clone());
        let token = server.token().to_owned();
        let port = server.port();

        let seed = request(port, "GET", "/v1/state", Some(&token), None);
        assert_eq!(seed.status, 200);
        assert_eq!(seed.body["ok"], true);
        let initial = &seed.body["data"];
        let active_id = initial["activeProjectId"]
            .as_str()
            .expect("active project id")
            .to_owned();
        assert_eq!(initial["project"]["id"], active_id.as_str());
        assert_eq!(initial["project"]["name"], "遥控车底盘");
        assert_eq!(initial["projects"].as_array().map(Vec::len), Some(1));
        assert_eq!(initial["projects"][0]["id"], active_id.as_str());
        assert_eq!(initial["projects"][0]["name"], "遥控车底盘");
        assert!(initial["projects"][0].get("parts").is_none());
        assert_eq!(initial["geometries"], json!([]));
        assert_eq!(
            initial["projectsRoot"],
            dir.projects_root().to_string_lossy().as_ref()
        );
        assert!(
            initial.get("files").is_none(),
            "automation state is the closed-loop subset, not the UI snapshot"
        );

        let created_part = request(
            port,
            "POST",
            "/v1/parts",
            Some(&token),
            Some(&json!({ "name": "HTTP 零件" }).to_string()),
        );
        assert_eq!(created_part.status, 200, "{}", created_part.body);
        let part =
            find_by_name(&created_part.body["data"]["project"]["parts"], "HTTP 零件").clone();
        let part_id = part["id"].as_str().expect("part id").to_owned();
        assert!(part_id.starts_with("part-"));
        assert_eq!(
            created_part.body["data"]["activeProjectId"],
            active_id.as_str()
        );
        let loaded = request(
            port,
            "POST",
            "/v1/parts/script",
            Some(&token),
            Some(&json!({ "partId": part_id }).to_string()),
        );
        assert_eq!(loaded.status, 200);
        assert_eq!(loaded.body["data"]["partId"], part_id.as_str());
        assert_eq!(loaded.body["data"]["script"], "");

        let created_assembly = request(
            port,
            "POST",
            "/v1/assemblies",
            Some(&token),
            Some(&json!({ "name": "HTTP 装配" }).to_string()),
        );
        assert_eq!(created_assembly.status, 200, "{}", created_assembly.body);
        let assembly = find_by_name(
            &created_assembly.body["data"]["project"]["assemblies"],
            "HTTP 装配",
        )
        .clone();
        let assembly_id = assembly["id"].as_str().expect("assembly id").to_owned();
        assert!(assembly_id.starts_with("assembly-"));
        assert_eq!(assembly["instances"], json!([]));

        let added = request(
            port,
            "POST",
            "/v1/assemblies/instances",
            Some(&token),
            Some(&json!({ "assemblyId": assembly_id, "partId": part_id }).to_string()),
        );
        assert_eq!(added.status, 200, "{}", added.body);
        let instance =
            &find_by_id(&added.body["data"]["project"]["assemblies"], &assembly_id)["instances"][0];
        let instance_id = instance["id"].as_str().expect("instance id").to_owned();
        assert_eq!(instance["partId"], part_id.as_str());
        assert_eq!(instance["name"], "HTTP 零件");
        // The first instance of a fresh assembly is automatically its fixed root.
        assert_eq!(instance["fixed"], true);

        // Toggling `fixed` off hands the placement over to the solver.
        let unfixed = request(
            port,
            "POST",
            "/v1/assemblies/instances/fixed",
            Some(&token),
            Some(
                &json!({
                    "assemblyId": assembly_id,
                    "instanceId": instance_id,
                    "fixed": false,
                })
                .to_string(),
            ),
        );
        assert_eq!(unfixed.status, 200, "{}", unfixed.body);
        let unfixed_instance =
            &find_by_id(&unfixed.body["data"]["project"]["assemblies"], &assembly_id)["instances"]
                [0];
        assert_eq!(unfixed_instance["fixed"], false);

        // A non-unit quaternion is normalized by the existing core validation.
        let moved = request(
            port,
            "POST",
            "/v1/assemblies/instances/transform",
            Some(&token),
            Some(
                &json!({
                    "assemblyId": assembly_id,
                    "instanceId": instance_id,
                    "translation": [1.5, -2.0, 3.0],
                    "rotation": [0.0, 0.0, 0.0, 2.0],
                })
                .to_string(),
            ),
        );
        assert_eq!(moved.status, 200, "{}", moved.body);
        let moved_instance =
            &find_by_id(&moved.body["data"]["project"]["assemblies"], &assembly_id)["instances"][0];
        assert_eq!(
            moved_instance["transform"]["translation"],
            json!([1.5, -2.0, 3.0])
        );
        assert_eq!(
            moved_instance["transform"]["rotation"],
            json!([0.0, 0.0, 0.0, 1.0])
        );

        let fixed = request(
            port,
            "POST",
            "/v1/assemblies/instances/fixed",
            Some(&token),
            Some(
                &json!({
                    "assemblyId": assembly_id,
                    "instanceId": instance_id,
                    "fixed": true,
                })
                .to_string(),
            ),
        );
        assert_eq!(fixed.status, 200, "{}", fixed.body);
        let fixed_instance =
            &find_by_id(&fixed.body["data"]["project"]["assemblies"], &assembly_id)["instances"][0];
        assert_eq!(fixed_instance["fixed"], true);

        // GET /v1/state and the in-process AppState clone see the same workspace.
        let live = request(port, "GET", "/v1/state", Some(&token), None);
        assert_eq!(live.status, 200);
        assert_eq!(live.body["data"], fixed.body["data"]);
        let in_process = state.snapshot_data().expect("in-process snapshot");
        assert_eq!(
            find_by_id(&live.body["data"]["project"]["assemblies"], &assembly_id)["instances"]
                .as_array()
                .map(Vec::len),
            Some(1)
        );
        assert_eq!(
            live.body["data"]["project"]["parts"]
                .as_array()
                .map(Vec::len),
            Some(in_process.projects[0].parts.len())
        );

        // A domain error keeps its exact code and message and changes nothing.
        let expected = state
            .create_part("HTTP 零件")
            .expect_err("duplicate part name is rejected by the domain");
        let duplicate = request(
            port,
            "POST",
            "/v1/parts",
            Some(&token),
            Some(&json!({ "name": "HTTP 零件" }).to_string()),
        );
        assert_eq!(duplicate.status, 409);
        assert_eq!(duplicate.body["ok"], false);
        assert_eq!(duplicate.body["error"]["code"], expected.code.as_str());
        assert_eq!(
            duplicate.body["error"]["message"],
            expected.message.as_str()
        );
        let unchanged = request(port, "GET", "/v1/state", Some(&token), None);
        assert_eq!(unchanged.body["data"], fixed.body["data"]);
    }

    #[test]
    fn assembly_constraint_and_removal_routes_round_trip() {
        let (_dir, server, _state, token) = {
            let dir = TestDir::new("constraints");
            let state = bootstrap(&dir);
            let server = start_test_server(&dir, state.clone());
            let token = server.token().to_owned();
            (dir, server, state, token)
        };
        let port = server.port();

        let created_part = request(
            port,
            "POST",
            "/v1/parts",
            Some(&token),
            Some(&json!({ "name": "约束零件" }).to_string()),
        );
        assert_eq!(created_part.status, 200, "{}", created_part.body);
        let part_id = find_by_name(&created_part.body["data"]["project"]["parts"], "约束零件")
            ["id"]
            .as_str()
            .expect("part id")
            .to_owned();

        let created_assembly = request(
            port,
            "POST",
            "/v1/assemblies",
            Some(&token),
            Some(&json!({ "name": "约束装配" }).to_string()),
        );
        assert_eq!(created_assembly.status, 200, "{}", created_assembly.body);
        let assembly_id = find_by_name(
            &created_assembly.body["data"]["project"]["assemblies"],
            "约束装配",
        )["id"]
            .as_str()
            .expect("assembly id")
            .to_owned();

        let mut instance_ids = Vec::new();
        for _ in 0..2 {
            let added = request(
                port,
                "POST",
                "/v1/assemblies/instances",
                Some(&token),
                Some(&json!({ "assemblyId": assembly_id, "partId": part_id }).to_string()),
            );
            assert_eq!(added.status, 200, "{}", added.body);
            instance_ids = find_by_id(&added.body["data"]["project"]["assemblies"], &assembly_id)
                ["instances"]
                .as_array()
                .expect("instances")
                .iter()
                .map(|instance| instance["id"].as_str().expect("id").to_owned())
                .collect();
        }
        assert_eq!(instance_ids.len(), 2);
        let first = instance_ids[0].clone();
        let second = instance_ids[1].clone();

        // Fix the parent, then constrain the child coaxially with a 30 mm offset.
        let fixed = request(
            port,
            "POST",
            "/v1/assemblies/instances/fixed",
            Some(&token),
            Some(
                &json!({ "assemblyId": assembly_id, "instanceId": first, "fixed": true })
                    .to_string(),
            ),
        );
        assert_eq!(fixed.status, 200, "{}", fixed.body);
        let constraint_body = json!({
            "assemblyId": assembly_id,
            "kind": "coaxial",
            "aInstanceId": first,
            "aAnchorId": "axis-x",
            "bInstanceId": second,
            "bAnchorId": "axis-x",
            "offset": 30.0,
        });
        let constrained = request(
            port,
            "POST",
            "/v1/assemblies/constraints",
            Some(&token),
            Some(&constraint_body.to_string()),
        );
        assert_eq!(constrained.status, 200, "{}", constrained.body);
        let assembly = find_by_id(
            &constrained.body["data"]["project"]["assemblies"],
            &assembly_id,
        )
        .clone();
        let constraints = assembly["constraints"].as_array().expect("constraints");
        assert_eq!(constraints.len(), 1);
        assert_eq!(constraints[0]["kind"], "coaxial");
        assert_eq!(constraints[0]["aInstanceId"], first.as_str());
        assert_eq!(constraints[0]["bInstanceId"], second.as_str());
        assert_eq!(constraints[0]["offset"], 30.0);
        let constraint_id = constraints[0]["id"]
            .as_str()
            .expect("constraint id")
            .to_owned();
        let placed = find_by_id(&assembly["instances"], &second).clone();
        assert_eq!(placed["fixed"], false);
        assert!(placed["transform"]["translation"].is_array());

        // Remove the constraint; transforms stay and the assembly has none left.
        let removed = request(
            port,
            "POST",
            "/v1/assemblies/constraints/remove",
            Some(&token),
            Some(&json!({ "assemblyId": assembly_id, "constraintId": constraint_id }).to_string()),
        );
        assert_eq!(removed.status, 200, "{}", removed.body);
        let assembly =
            find_by_id(&removed.body["data"]["project"]["assemblies"], &assembly_id).clone();
        assert_eq!(assembly["constraints"].as_array().map(Vec::len), Some(0));

        // An omitted offset defaults to 0.
        let mut default_offset = constraint_body.clone();
        default_offset
            .as_object_mut()
            .expect("object")
            .remove("offset");
        let constrained = request(
            port,
            "POST",
            "/v1/assemblies/constraints",
            Some(&token),
            Some(&default_offset.to_string()),
        );
        assert_eq!(constrained.status, 200, "{}", constrained.body);
        let assembly = find_by_id(
            &constrained.body["data"]["project"]["assemblies"],
            &assembly_id,
        )
        .clone();
        assert_eq!(assembly["constraints"][0]["offset"], 0.0);

        // Domain validation errors keep their code; unknown kind/field shapes
        // are protocol-level invalid requests.
        let bad_kind = request(
            port,
            "POST",
            "/v1/assemblies/constraints",
            Some(&token),
            Some(
                &json!({
                    "assemblyId": assembly_id,
                    "kind": "glued",
                    "aInstanceId": first,
                    "aAnchorId": "axis-x",
                    "bInstanceId": second,
                    "bAnchorId": "axis-x",
                })
                .to_string(),
            ),
        );
        assert_eq!(bad_kind.status, 400);
        assert_eq!(bad_kind.body["error"]["code"], "invalid_request");
        let bad_anchor = request(
            port,
            "POST",
            "/v1/assemblies/constraints",
            Some(&token),
            Some(
                &json!({
                    "assemblyId": assembly_id,
                    "kind": "coaxial",
                    "aInstanceId": first,
                    "aAnchorId": "axis-x",
                    "bInstanceId": second,
                    "bAnchorId": "top",
                })
                .to_string(),
            ),
        );
        assert_eq!(bad_anchor.status, 400);
        assert_eq!(bad_anchor.body["error"]["code"], "invalid_constraint");
        assert!(bad_anchor.body["error"]["message"].is_string());

        // Removing the child also removes the constraint that mentions it.
        let removed_instance = request(
            port,
            "POST",
            "/v1/assemblies/instances/remove",
            Some(&token),
            Some(&json!({ "assemblyId": assembly_id, "instanceId": second }).to_string()),
        );
        assert_eq!(removed_instance.status, 200, "{}", removed_instance.body);
        let assembly = find_by_id(
            &removed_instance.body["data"]["project"]["assemblies"],
            &assembly_id,
        )
        .clone();
        assert_eq!(assembly["instances"].as_array().map(Vec::len), Some(1));
        assert_eq!(assembly["constraints"].as_array().map(Vec::len), Some(0));

        // Unknown ids surface the untouched domain error with a 404 status.
        let missing = request(
            port,
            "POST",
            "/v1/assemblies/instances/remove",
            Some(&token),
            Some(&json!({ "assemblyId": assembly_id, "instanceId": second }).to_string()),
        );
        assert_eq!(missing.status, 404);
        assert_eq!(missing.body["error"]["code"], "instance_not_found");
        assert!(missing.body["error"]["message"].is_string());
    }

    #[test]
    fn project_switching_and_refresh_routes_work() {
        let (dir, server, state, token) = {
            let dir = TestDir::new("refresh");
            let state = bootstrap(&dir);
            let server = start_test_server(&dir, state.clone());
            let token = server.token().to_owned();
            (dir, server, state, token)
        };
        let port = server.port();

        let created = request(
            port,
            "POST",
            "/v1/projects",
            Some(&token),
            Some(&json!({ "name": "HTTP 项目" }).to_string()),
        );
        assert_eq!(created.status, 200, "{}", created.body);
        assert_eq!(created.body["data"]["activeProjectId"], "HTTP 项目");
        assert_eq!(created.body["data"]["project"]["name"], "HTTP 项目");
        assert_eq!(
            created.body["data"]["projects"].as_array().map(Vec::len),
            Some(2)
        );

        let switched = request(
            port,
            "POST",
            "/v1/projects/active",
            Some(&token),
            Some(&json!({ "projectId": "遥控车底盘" }).to_string()),
        );
        assert_eq!(switched.status, 200, "{}", switched.body);
        assert_eq!(switched.body["data"]["activeProjectId"], "遥控车底盘");
        assert_eq!(switched.body["data"]["project"]["name"], "遥控车底盘");
        assert_eq!(
            state.snapshot_data().expect("snapshot").active_project_id,
            "遥控车底盘",
            "project switches are shared with the UI state"
        );

        // A project folder added externally appears after refresh.
        let seed_dir = dir.projects_root().join("遥控车底盘");
        let external_dir = dir.projects_root().join("外部项目");
        copy_dir_all(&seed_dir, &external_dir);
        let refreshed = request(port, "POST", "/v1/refresh", Some(&token), Some("{}"));
        assert_eq!(refreshed.status, 200, "{}", refreshed.body);
        let projects = refreshed.body["data"]["projects"]
            .as_array()
            .expect("projects");
        assert_eq!(projects.len(), 3);
        let external = projects
            .iter()
            .find(|project| project["id"] == "外部项目")
            .expect("the copied folder becomes a project with its folder name as id");
        assert_eq!(external["name"], "遥控车底盘");
        assert_eq!(refreshed.body["data"]["activeProjectId"], "遥控车底盘");

        // An empty body is treated as `{}`; non-object or malformed bodies are
        // invalid requests and leave state unchanged.
        let refreshed = request(port, "POST", "/v1/refresh", Some(&token), None);
        assert_eq!(refreshed.status, 200, "{}", refreshed.body);
        for body in ["[", "[]"] {
            let bad = request(port, "POST", "/v1/refresh", Some(&token), Some(body));
            assert_eq!(bad.status, 400, "body {body:?}");
            assert_eq!(bad.body["error"]["code"], "invalid_request");
        }

        // Switching to an unknown project leaves the domain error untouched.
        let missing = request(
            port,
            "POST",
            "/v1/projects/active",
            Some(&token),
            Some(&json!({ "projectId": "没有这个项目" }).to_string()),
        );
        assert_eq!(missing.status, 404);
        assert_eq!(missing.body["error"]["code"], "project_not_found");
    }

    #[test]
    fn a_ui_switch_attempt_during_a_scoped_route_cannot_redirect_the_write() {
        let dir = TestDir::new("scoped-route");
        let state = bootstrap(&dir);
        let server = start_test_server(&dir, state.clone());
        let token = server.token().to_owned();
        let port = server.port();

        for name in ["项目A", "项目B"] {
            let created = request(
                port,
                "POST",
                "/v1/projects",
                Some(&token),
                Some(&json!({ "name": name }).to_string()),
            );
            assert_eq!(created.status, 200, "{}", created.body);
        }
        assert_eq!(
            state.snapshot_data().expect("snapshot").active_project_id,
            "项目B"
        );

        // Pause the scoped request after it has selected project A and while
        // it holds the single workspace lock. This is the exact window in
        // which a UI switch used to be able to slip in between the old
        // `ensure_project` call and the route's own AppState mutation.
        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let release_rx = std::sync::Mutex::new(release_rx);
        let hook: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let _ = entered_tx.send(());
            let _ = release_rx
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .recv();
        });
        state.set_scoped_operation_hook_for_tests(Some(hook));

        let (response_tx, response_rx) = std::sync::mpsc::channel();
        let request_token = token.clone();
        let requester = std::thread::spawn(move || {
            let response = request(
                port,
                "POST",
                "/v1/parts",
                Some(&request_token),
                Some(r#"{"projectId":"项目A","name":"scoped 写入"}"#),
            );
            response_tx
                .send((response.status, response.body))
                .expect("send scoped response");
        });
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the scoped route reached the critical window");

        // A Tauri `switch_project` issued now must wait for the scoped route's
        // write and read-back to finish before it can take the workspace lock.
        let (switched_tx, switched_rx) = std::sync::mpsc::channel();
        let ui_state = state.clone();
        let ui = std::thread::spawn(move || {
            let result = ui_state.switch_project("项目B");
            switched_tx
                .send(result.map(|_| ()).map_err(|error| error.code))
                .expect("send UI switch result");
        });
        assert!(
            switched_rx
                .recv_timeout(Duration::from_millis(200))
                .is_err(),
            "the UI switch must block until the scoped route has written and read back its state"
        );
        release_tx.send(()).expect("release the scoped route");
        let (status, body) = response_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the scoped route completes after release");
        assert_eq!(status, 200, "{body}");
        assert_eq!(
            body["data"]["activeProjectId"], "项目A",
            "the scoped response describes the target project of the write"
        );
        assert_eq!(body["data"]["project"]["name"], "项目A");
        assert_eq!(body["data"]["project"]["parts"][0]["name"], "scoped 写入");
        assert_eq!(
            switched_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("the UI switch completes after the scoped route releases the lock"),
            Ok(()),
            "the UI switch itself still succeeds afterwards"
        );
        ui.join().expect("UI switch thread");
        requester.join().expect("requester thread");
        state.set_scoped_operation_hook_for_tests(None);

        // The UI switch won afterwards, but the bound write stayed in A.
        let state_b = request(
            port,
            "POST",
            "/v1/projects/state",
            Some(&token),
            Some(r#"{"projectId":"项目B"}"#),
        );
        assert_eq!(state_b.status, 200, "{}", state_b.body);
        assert_eq!(state_b.body["data"]["activeProjectId"], "项目B");
        assert_eq!(
            state_b.body["data"]["project"]["parts"],
            json!([]),
            "the bound write must not be redirected into project B"
        );
        let state_a = request(
            port,
            "POST",
            "/v1/projects/state",
            Some(&token),
            Some(r#"{"projectId":"项目A"}"#),
        );
        assert_eq!(state_a.status, 200, "{}", state_a.body);
        let parts = state_a.body["data"]["project"]["parts"]
            .as_array()
            .expect("parts");
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0]["name"], "scoped 写入");
    }

    #[test]
    fn project_id_preselects_the_target_and_projects_state_route_works() {
        let dir = TestDir::new("project-scope");
        let state = bootstrap(&dir);
        let server = start_test_server(&dir, state.clone());
        let token = server.token().to_owned();
        let port = server.port();

        // Seed + two empty projects created through the route.
        for name in ["项目A", "项目B"] {
            let created = request(
                port,
                "POST",
                "/v1/projects",
                Some(&token),
                Some(&json!({ "name": name }).to_string()),
            );
            assert_eq!(created.status, 200, "{}", created.body);
            assert_eq!(created.body["data"]["activeProjectId"], name);
        }
        // B is active after creation; give each project its own part.
        let created_b = request(
            port,
            "POST",
            "/v1/parts",
            Some(&token),
            Some(&json!({ "name": "B 的零件" }).to_string()),
        );
        assert_eq!(created_b.status, 200, "{}", created_b.body);
        assert_eq!(created_b.body["data"]["activeProjectId"], "项目B");

        // An explicit projectId on /v1/parts creates in A: A becomes active
        // and B keeps exactly the one part it already had.
        let created_a = request(
            port,
            "POST",
            "/v1/parts",
            Some(&token),
            Some(&json!({ "projectId": "项目A", "name": "A 的零件" }).to_string()),
        );
        assert_eq!(created_a.status, 200, "{}", created_a.body);
        assert_eq!(created_a.body["data"]["activeProjectId"], "项目A");
        let a_parts = created_a.body["data"]["project"]["parts"]
            .as_array()
            .expect("parts");
        assert_eq!(a_parts.len(), 1);
        assert_eq!(a_parts[0]["name"], "A 的零件");
        // A fresh project allocates its own ids: the part is part-0001 in A
        // even though B already has part-0001.
        assert_eq!(a_parts[0]["id"], "part-0001");
        assert_eq!(
            created_b.body["data"]["project"]["parts"][0]["id"],
            "part-0001"
        );

        // POST /v1/projects/state returns the same AutomationState as
        // /v1/state, and its projectId preselects B without edits.
        let state_b = request(
            port,
            "POST",
            "/v1/projects/state",
            Some(&token),
            Some(&json!({ "projectId": "项目B" }).to_string()),
        );
        assert_eq!(state_b.status, 200, "{}", state_b.body);
        assert_eq!(state_b.body["data"]["activeProjectId"], "项目B");
        assert_eq!(state_b.body["data"]["project"]["name"], "项目B");
        let b_parts = state_b.body["data"]["project"]["parts"]
            .as_array()
            .expect("parts");
        assert_eq!(
            b_parts.len(),
            1,
            "A's project-scoped create left B untouched"
        );
        assert_eq!(b_parts[0]["name"], "B 的零件");
        assert_eq!(
            state_b.body["data"]["projects"].as_array().map(Vec::len),
            Some(3)
        );
        assert_eq!(
            state_b.body["data"]["projectsRoot"],
            dir.projects_root().to_string_lossy().as_ref()
        );
        assert!(
            state_b.body["data"].get("files").is_none(),
            "the state route uses the same closed-loop shape as GET /v1/state"
        );
        let get_state = request(port, "GET", "/v1/state", Some(&token), None);
        assert_eq!(get_state.status, 200);
        assert_eq!(get_state.body["data"], state_b.body["data"]);
        assert_eq!(
            state.snapshot_data().expect("snapshot").active_project_id,
            "项目B",
            "the preselect switches the shared workspace used by the UI"
        );

        // `{}` and a missing body both read the current state unchanged.
        for body in [Some("{}"), None] {
            let current = request(port, "POST", "/v1/projects/state", Some(&token), body);
            assert_eq!(current.status, 200, "{}", current.body);
            assert_eq!(current.body["data"], state_b.body["data"]);
        }

        // A read-only route also honours projectId: reading A's part script
        // brings d2e to A first.
        let a_part_id = a_parts[0]["id"].as_str().expect("part id").to_owned();
        let script = request(
            port,
            "POST",
            "/v1/parts/script",
            Some(&token),
            Some(&json!({ "projectId": "项目A", "partId": a_part_id }).to_string()),
        );
        assert_eq!(script.status, 200, "{}", script.body);
        assert_eq!(script.body["data"]["partId"], a_part_id);
        assert_eq!(script.body["data"]["script"], "");
        assert_eq!(
            state.snapshot_data().expect("snapshot").active_project_id,
            "项目A"
        );

        // Without projectId the current active project (A) is used.
        let created = request(
            port,
            "POST",
            "/v1/parts",
            Some(&token),
            Some(&json!({ "name": "A 的第二个零件" }).to_string()),
        );
        assert_eq!(created.status, 200, "{}", created.body);
        assert_eq!(created.body["data"]["activeProjectId"], "项目A");
        assert_eq!(
            created.body["data"]["project"]["parts"]
                .as_array()
                .map(Vec::len),
            Some(2)
        );

        // A non-string projectId is invalid_request on any POST route and
        // never falls back to creating in the active project.
        for project_id in [
            json!(7),
            json!(null),
            json!(["项目A"]),
            json!({ "id": "项目A" }),
            json!(true),
        ] {
            let body = json!({ "projectId": project_id, "name": "不能创建" });
            let invalid = request(
                port,
                "POST",
                "/v1/parts",
                Some(&token),
                Some(&body.to_string()),
            );
            assert_eq!(invalid.status, 400, "body {body}");
            assert_eq!(invalid.body["ok"], false);
            assert_eq!(invalid.body["error"]["code"], "invalid_request");
        }
        let invalid_state = request(
            port,
            "POST",
            "/v1/projects/state",
            Some(&token),
            Some(&json!({ "projectId": 5 }).to_string()),
        );
        assert_eq!(invalid_state.status, 400);
        assert_eq!(invalid_state.body["error"]["code"], "invalid_request");
        let invalid_script = request(
            port,
            "POST",
            "/v1/parts/script",
            Some(&token),
            Some(&json!({ "projectId": 5, "partId": a_part_id }).to_string()),
        );
        assert_eq!(invalid_script.status, 400);
        assert_eq!(invalid_script.body["error"]["code"], "invalid_request");

        // An unknown string projectId returns the normal typed domain error on
        // every POST route and leaves the active project alone.
        for (path, extra) in [
            ("/v1/parts", json!({ "name": "不能创建" })),
            ("/v1/projects/state", json!({})),
            ("/v1/refresh", json!({})),
            ("/v1/parts/script", json!({ "partId": a_part_id })),
        ] {
            let mut body = extra;
            body.as_object_mut()
                .expect("object")
                .insert("projectId".to_owned(), json!("没有这个项目"));
            let unknown = request(port, "POST", path, Some(&token), Some(&body.to_string()));
            assert_eq!(unknown.status, 404, "path {path}: {}", unknown.body);
            assert_eq!(unknown.body["ok"], false);
            assert_eq!(unknown.body["error"]["code"], "project_not_found");
            assert!(unknown.body["error"]["message"].is_string());
        }

        // Nothing above changed A or added a part anywhere.
        let after = request(port, "GET", "/v1/state", Some(&token), None);
        assert_eq!(after.body["data"]["activeProjectId"], "项目A");
        assert_eq!(
            after.body["data"]["project"]["parts"]
                .as_array()
                .map(Vec::len),
            Some(2)
        );

        // POST /v1/projects/active still switches to its own projectId (the
        // generic preselect runs first and is harmless), and unknown ids keep
        // the domain error.
        let switched = request(
            port,
            "POST",
            "/v1/projects/active",
            Some(&token),
            Some(&json!({ "projectId": "项目B" }).to_string()),
        );
        assert_eq!(switched.status, 200, "{}", switched.body);
        assert_eq!(switched.body["data"]["activeProjectId"], "项目B");
        let missing = request(
            port,
            "POST",
            "/v1/projects/active",
            Some(&token),
            Some(&json!({ "projectId": "没有这个项目" }).to_string()),
        );
        assert_eq!(missing.status, 404);
        assert_eq!(missing.body["error"]["code"], "project_not_found");
    }

    #[test]
    fn create_project_route_accepts_the_sample_template_and_rejects_unknown_ones() {
        let dir = TestDir::new("project-template");
        let state = bootstrap(&dir);
        let server = start_test_server(&dir, state.clone());
        let token = server.token().to_owned();
        let port = server.port();

        // No template (or an explicit "empty") creates an empty project.
        let plain = request(
            port,
            "POST",
            "/v1/projects",
            Some(&token),
            Some(&json!({ "name": "默认空项目" }).to_string()),
        );
        assert_eq!(plain.status, 200, "{}", plain.body);
        assert_eq!(plain.body["data"]["activeProjectId"], "默认空项目");
        assert_eq!(plain.body["data"]["project"]["name"], "默认空项目");
        assert_eq!(plain.body["data"]["project"]["parts"], json!([]));
        assert_eq!(plain.body["data"]["project"]["assemblies"], json!([]));
        let empty = request(
            port,
            "POST",
            "/v1/projects",
            Some(&token),
            Some(&json!({ "name": "显式空项目", "template": "empty" }).to_string()),
        );
        assert_eq!(empty.status, 200, "{}", empty.body);
        assert_eq!(empty.body["data"]["project"]["parts"], json!([]));
        assert_eq!(empty.body["data"]["project"]["assemblies"], json!([]));

        // "sampleAssembly" creates the 5-part, 1-assembly sample under the
        // user-supplied display name.
        let sample = request(
            port,
            "POST",
            "/v1/projects",
            Some(&token),
            Some(&json!({ "name": "模板车", "template": "sampleAssembly" }).to_string()),
        );
        assert_eq!(sample.status, 200, "{}", sample.body);
        assert_eq!(sample.body["data"]["activeProjectId"], "模板车");
        assert_eq!(
            sample.body["data"]["projects"].as_array().map(Vec::len),
            Some(4)
        );
        let project = &sample.body["data"]["project"];
        assert_eq!(project["name"], "模板车");
        assert_eq!(project["id"], "模板车");
        assert_eq!(project["parts"].as_array().map(Vec::len), Some(5));
        assert_eq!(project["assemblies"].as_array().map(Vec::len), Some(1));
        let part_names: Vec<&str> = project["parts"]
            .as_array()
            .expect("parts")
            .iter()
            .map(|part| part["name"].as_str().expect("part name"))
            .collect();
        assert_eq!(
            part_names,
            vec!["底盘", "电池托盘", "电机包络件", "舵机包络件", "驱动轮"]
        );
        assert_eq!(project["parts"][0]["id"], "part-0001");
        let assembly = &project["assemblies"][0];
        assert_eq!(assembly["id"], "assembly-0006");
        assert_eq!(assembly["name"], "底盘总成");
        assert_eq!(assembly["instances"].as_array().map(Vec::len), Some(5));
        assert_eq!(assembly["constraints"].as_array().map(Vec::len), Some(1));
        assert_eq!(assembly["constraints"][0]["kind"], "faceCoincident");
        assert_eq!(
            assembly["instances"][1]["transform"]["translation"],
            json!([0.0, 0.0, 9.0])
        );

        // The copied id counter continues past every copied id.
        let added = request(
            port,
            "POST",
            "/v1/parts",
            Some(&token),
            Some(&json!({ "name": "模板车新零件" }).to_string()),
        );
        assert_eq!(added.status, 200, "{}", added.body);
        let parts = added.body["data"]["project"]["parts"]
            .as_array()
            .expect("parts");
        assert_eq!(parts.len(), 6);
        assert_eq!(parts[5]["id"], "part-0013");
        assert_eq!(parts[5]["name"], "模板车新零件");
        let project_json: Value = serde_json::from_slice(
            &fs::read(dir.projects_root().join("模板车/project.json")).expect("project.json"),
        )
        .expect("project JSON");
        assert_eq!(project_json["nextId"], 14);
        assert!(dir
            .projects_root()
            .join("模板车/assemblies/底盘总成.assembly.json")
            .is_file());

        // A bound conversation sends its projectId with the create body: the
        // generic preselect runs first and creation still makes the new
        // project active.
        let bound = request(
            port,
            "POST",
            "/v1/projects",
            Some(&token),
            Some(
                &json!({
                    "projectId": "遥控车底盘",
                    "name": "绑定模板车",
                    "template": "sampleAssembly",
                })
                .to_string(),
            ),
        );
        assert_eq!(bound.status, 200, "{}", bound.body);
        assert_eq!(bound.body["data"]["activeProjectId"], "绑定模板车");
        assert_eq!(
            bound.body["data"]["project"]["parts"]
                .as_array()
                .map(Vec::len),
            Some(5)
        );

        // Unknown or mistyped templates are protocol-level invalid requests
        // and create nothing.
        let before = request(port, "GET", "/v1/state", Some(&token), None);
        for template in [
            json!("sample_assembly"),
            json!("bogus"),
            json!(7),
            json!(null),
            json!(["empty"]),
            json!({ "template": "empty" }),
        ] {
            let invalid = request(
                port,
                "POST",
                "/v1/projects",
                Some(&token),
                Some(&json!({ "name": "不应创建", "template": template }).to_string()),
            );
            assert_eq!(invalid.status, 400, "template {template}");
            assert_eq!(invalid.body["ok"], false);
            assert_eq!(invalid.body["error"]["code"], "invalid_request");
        }
        let after = request(port, "GET", "/v1/state", Some(&token), None);
        assert_eq!(after.body["data"], before.body["data"]);
        assert_eq!(
            after.body["data"]["projects"].as_array().map(Vec::len),
            Some(5)
        );
        assert!(!dir.projects_root().join("不应创建").exists());
    }

    #[test]
    fn health_and_presence_bypass_the_operation_lock_while_state_routes_wait() {
        let dir = TestDir::new("operation-lock");
        let state = bootstrap(&dir);
        let server = start_test_server(&dir, state.clone());
        let token = server.token().to_owned();
        let port = server.port();

        // Hold the shared operation lock as a long Sculta generation would.
        let guard = state.lock_automation_operation();

        // Health and presence still answer promptly. If either waited for the
        // operation lock, these synchronous calls would deadlock until the
        // client read timeout.
        let health = request(port, "GET", "/v1/health", Some(&token), None);
        assert_eq!(health.status, 200, "{}", health.body);
        assert_eq!(health.body["data"]["name"], PRODUCT);
        assert_eq!(
            health.body["data"]["projectsRoot"],
            dir.projects_root().to_string_lossy().as_ref()
        );
        let presence = request(port, "POST", "/v1/presence", Some(&token), Some("{}"));
        assert_eq!(presence.status, 200, "{}", presence.body);
        assert!(state.dsh_status().connected);

        // A state read does take the lock: it must not answer while the lock
        // is held, and must complete once it is released.
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let response = request(port, "GET", "/v1/state", Some(&token), None);
            tx.send(response.status).expect("send result");
        });
        assert!(
            rx.recv_timeout(Duration::from_millis(250)).is_err(),
            "a lock-taking route must wait while generation holds the operation lock"
        );
        drop(guard);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(10))
                .expect("the state read completes once the lock is released"),
            200
        );
        worker.join().expect("worker thread");
    }

    #[test]
    fn geometry_generation_and_export_use_the_async_handlers() {
        let Some(binary) = bundled_sculta_binary() else {
            eprintln!("skipping automation geometry test: Sculta binary missing");
            return;
        };
        let dir = TestDir::new("geometry");
        let mut state = bootstrap(&dir);
        state.set_sculta_binary_for_tests(&binary);
        let server = start_test_server(&dir, state);
        let token = server.token().to_owned();
        let port = server.port();
        let script = fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../fixtures/sculta/chassis.sculta"),
        )
        .expect("read the chassis fixture");

        let generated = request(
            port,
            "POST",
            "/v1/parts/geometry/generate",
            Some(&token),
            Some(&json!({ "partId": "part-0001", "script": script }).to_string()),
        );
        assert_eq!(generated.status, 200, "{}", generated.body);
        let geometries = generated.body["data"]["geometries"]
            .as_array()
            .expect("geometries");
        assert_eq!(geometries.len(), 1);
        assert_eq!(geometries[0]["partId"], "part-0001");
        assert_eq!(geometries[0]["watertight"], true);
        assert!(geometries[0]["triangles"].as_u64().expect("triangles") > 0);

        let loaded = request(
            port,
            "POST",
            "/v1/parts/script",
            Some(&token),
            Some(&json!({ "partId": "part-0001" }).to_string()),
        );
        assert_eq!(loaded.status, 200, "{}", loaded.body);
        assert_eq!(loaded.body["data"]["partId"], "part-0001");
        assert_eq!(loaded.body["data"]["script"], script.trim());

        let exported = request(
            port,
            "POST",
            "/v1/parts/geometry/export",
            Some(&token),
            Some(&json!({ "partId": "part-0001", "format": "stl" }).to_string()),
        );
        assert_eq!(exported.status, 200, "{}", exported.body);
        let export = &exported.body["data"];
        assert_eq!(export["format"], "stl");
        assert!(export["bytes"].as_u64().expect("bytes") > 0);
        assert!(Path::new(export["path"].as_str().expect("path")).is_file());
        assert!(export["relativePath"]
            .as_str()
            .expect("relativePath")
            .starts_with("exports/"));

        // A failing Sculta run is a domain error with its code preserved, and
        // the state still reflects the saved invalid script.
        let broken = request(
            port,
            "POST",
            "/v1/parts/geometry/generate",
            Some(&token),
            Some(
                &json!({ "partId": "part-0001", "script": "units(\"mm\")\nbroken = box(1, 2" })
                    .to_string(),
            ),
        );
        assert_eq!(broken.status, 422, "{}", broken.body);
        assert_eq!(broken.body["ok"], false);
        assert_eq!(broken.body["error"]["code"], "sculta_evaluation_failed");
        let after = request(port, "GET", "/v1/state", Some(&token), None);
        assert_eq!(
            after.body["data"]["geometries"].as_array().map(Vec::len),
            Some(1)
        );

        // Export format validation is the core's domain error as well.
        let bad_format = request(
            port,
            "POST",
            "/v1/parts/geometry/export",
            Some(&token),
            Some(&json!({ "partId": "part-0001", "format": "obj" }).to_string()),
        );
        assert_eq!(bad_format.status, 400, "{}", bad_format.body);
        assert_eq!(bad_format.body["ok"], false);
        assert_eq!(bad_format.body["error"]["code"], "export_failed");
    }

    fn bundled_sculta_binary() -> Option<PathBuf> {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        [
            manifest.join("../../../.tools/sculta/extracted/sculta.exe"),
            manifest.join("resources/sculta.exe"),
        ]
        .into_iter()
        .find(|candidate| candidate.is_file())
    }

    fn copy_dir_all(from: &Path, to: &Path) {
        fs::create_dir_all(to).expect("create copy dir");
        for entry in fs::read_dir(from).expect("read source dir") {
            let entry = entry.expect("entry");
            let target = to.join(entry.file_name());
            if entry.file_type().expect("file type").is_dir() {
                copy_dir_all(&entry.path(), &target);
            } else {
                fs::copy(entry.path(), target).expect("copy file");
            }
        }
    }
}
