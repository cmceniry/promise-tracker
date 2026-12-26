use axum::{
    body::Body,
    extract::{Path, RawQuery, State},
    http::{header, HeaderMap, StatusCode, Uri},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    routing::get,
    Router,
};
use futures_util::StreamExt;
use promise_tracker::contract_path::{ContractPath, DirPath, NameMode, NotAPath};
use promise_tracker_store::{DirectoryEntry, EntryType, Found, Refused, Store};
use std::convert::Infallible;
use std::sync::Arc;
use tower_http::cors::CorsLayer;

use crate::static_files::serve_static_or_proxy;
use crate::validation::{validate_contract, ReportedProblem};
use crate::watch::{BadQuery, FollowSet, WatchManager};

/// Application state: the contract store, and what the handlers share
/// around it.
#[derive(Clone)]
pub struct AppState {
    /// The contracts on disk. It keeps nothing and has no lock: every
    /// request asks it, and it reads the disk each time.
    store: Store,
    /// The store's name mode, fixed at start: what every path a client
    /// sends is parsed in.
    names: NameMode,
    watcher: WatchManager,
    /// The one lock, for a contract's text. `PUT` holds it alone while the
    /// store writes, and `GET` of a path shares it while the store reads. So
    /// a `GET` is never given text a `PUT` to this server has half written,
    /// and two `PUT`s do not write at once.
    ///
    /// It is between this server's own requests and nothing else: another
    /// program that writes a file (an editor, `git checkout`) is not held
    /// back by it. Nothing but those two handlers takes it: not a listing of
    /// the base directory, not the watcher, not the start.
    contract_text: Arc<tokio::sync::RwLock<()>>,
    dev_mode: bool,
    dev_server_url: Arc<String>,
}

impl AppState {
    /// Must be called inside a Tokio runtime (the watcher spawns a task).
    pub fn new(store: Store, dev_mode: bool, dev_server_url: String) -> anyhow::Result<Self> {
        let names = store.name_mode();
        let watcher = WatchManager::new(store.clone())?;
        Ok(Self {
            store,
            names,
            watcher,
            contract_text: Arc::new(tokio::sync::RwLock::new(())),
            dev_mode,
            dev_server_url: Arc::new(dev_server_url),
        })
    }
}

/// Check if the request prefers HTML based on Accept header
fn prefers_html(headers: &HeaderMap) -> bool {
    if let Some(accept) = headers.get(header::ACCEPT) {
        if let Ok(accept_str) = accept.to_str() {
            // Check if text/html is preferred over application/json or application/x-yaml
            let accept_lower = accept_str.to_lowercase();
            // If text/html appears before application/json or application/x-yaml, prefer HTML
            // Also check for wildcard text/* or */*
            if accept_lower.contains("text/html") {
                // Check if HTML has higher quality than JSON/YAML
                // Simple heuristic: if text/html appears, prefer it unless explicitly weighted lower
                return true;
            }
        }
    }
    false
}

/// The form of a `PUT /contracts/{path}` response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResponseForm {
    Html,
    Json,
    Plain,
}

/// HTML when Accept names `text/html` (it wins), else JSON when it names
/// `application/json`, else plain text.
fn response_form(headers: &HeaderMap) -> ResponseForm {
    if prefers_html(headers) {
        return ResponseForm::Html;
    }
    let wants_json = headers
        .get(header::ACCEPT)
        .and_then(|accept| accept.to_str().ok())
        .map(|accept| accept.to_lowercase().contains("application/json"))
        .unwrap_or(false);
    if wants_json {
        ResponseForm::Json
    } else {
        ResponseForm::Plain
    }
}

/// The way in a refusal is answered on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    Put,
    Get,
    Follow,
}

/// The status a refusal answers with: the one place that decides it
/// (`docs/design/contract-store.md`, "Refusals"). `GET` answers every refusal
/// as a path with nothing there.
fn refused_status(refused: &Refused, way: Way) -> StatusCode {
    match (refused, way) {
        (Refused::Disk(_), _) => StatusCode::INTERNAL_SERVER_ERROR,
        (_, Way::Get) => StatusCode::NOT_FOUND,
        (_, Way::Put | Way::Follow) => StatusCode::BAD_REQUEST,
    }
}

/// The JSON body of a `PUT` error: the sentence the plain body carries, and
/// for a validation rejection the problems.
#[derive(Debug, serde::Serialize)]
struct JsonError {
    error: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    problems: Option<Vec<ReportedProblem>>,
}

/// A `PUT` error response in the form asked for.
fn put_error(
    form: ResponseForm,
    status: StatusCode,
    message: String,
    problems: Option<Vec<ReportedProblem>>,
) -> Response {
    let (content_type, body) = match form {
        ResponseForm::Html => (
            "text/html; charset=utf-8",
            render_error_html(status, &message),
        ),
        ResponseForm::Json => (
            "application/json",
            serde_json::to_string(&JsonError {
                error: message,
                problems,
            })
            .unwrap(),
        ),
        ResponseForm::Plain => ("text/plain", message),
    };
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(body))
        .unwrap()
}

/// What `PUT` answers a refusal: `Cannot save contract: REASON`, or
/// `Failed to save contract: DETAIL` when the disk failed.
fn put_refused(form: ResponseForm, refused: &Refused) -> Response {
    let message = match refused {
        Refused::Disk(e) => format!("Failed to save contract: {}", e),
        reason => format!("Cannot save contract: {}", reason),
    };
    put_error(form, refused_status(refused, Way::Put), message, None)
}

/// A `GET` error response, as HTML or plain text.
fn get_error(wants_html: bool, status: StatusCode, message: String) -> Response {
    let (content_type, body) = if wants_html {
        (
            "text/html; charset=utf-8",
            render_error_html(status, &message),
        )
    } else {
        ("text/plain", message)
    };
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(body))
        .unwrap()
}

/// What `GET` answers when nothing is at `path`: the plain not-found, which
/// says no more than the path asked for.
fn get_nothing_there(wants_html: bool, path: &str) -> Response {
    let message = format!("Contract not found: {}", path);
    get_error(wants_html, StatusCode::NOT_FOUND, message)
}

/// What `GET` answers for a `path` that is refused. The two reasons about
/// case say why: a capital in lowercase mode, and another spelling on disk.
/// Every other one has the same sentence as for nothing there, so the server
/// does not describe what it passes by.
fn get_refused(wants_html: bool, path: &str, refused: &Refused) -> Response {
    let message = match refused {
        Refused::NotAPath(NotAPath::Capital(_)) | Refused::Spelling { .. } => {
            format!("Contract not found: {}", refused)
        }
        _ => format!("Contract not found: {}", path),
    };
    get_error(wants_html, refused_status(refused, Way::Get), message)
}

/// GET /store - Which name mode the server is in, as JSON whatever `Accept`
/// names: `{"names":"lowercase"}` or `{"names":"as-written"}`. The object
/// leaves room for more about the store.
async fn get_store(State(state): State<AppState>) -> Response {
    let body = serde_json::json!({ "names": state.names.as_str() });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

/// Render directory listing as HTML
fn render_directory_html(entries: &[DirectoryEntry], current_path: Option<&str>) -> String {
    let path_display = current_path.unwrap_or("/contracts");
    let is_root = current_path.is_none();

    let mut html = String::from("<!DOCTYPE html>\n<html>\n<head>\n");
    html.push_str("<meta charset=\"utf-8\">\n");
    html.push_str("<title>Contracts - ");
    html.push_str(&html_escape(path_display));
    html.push_str("</title>\n");
    html.push_str("<style>\n");
    html.push_str("body { font-family: system-ui, -apple-system, sans-serif; margin: 40px; background: #f5f5f5; }\n");
    html.push_str(".container { max-width: 800px; margin: 0 auto; background: white; padding: 30px; border-radius: 8px; box-shadow: 0 2px 4px rgba(0,0,0,0.1); }\n");
    html.push_str("h1 { margin-top: 0; color: #333; }\n");
    html.push_str(".path { color: #666; margin-bottom: 20px; font-size: 14px; }\n");
    html.push_str("ul { list-style: none; padding: 0; }\n");
    html.push_str("li { padding: 8px 0; border-bottom: 1px solid #eee; }\n");
    html.push_str("li:last-child { border-bottom: none; }\n");
    html.push_str("a { text-decoration: none; color: #0066cc; }\n");
    html.push_str("a:hover { text-decoration: underline; }\n");
    html.push_str(".dir::before { content: '📁 '; }\n");
    html.push_str(".file::before { content: '📄 '; }\n");
    html.push_str(".parent::before { content: '⬆️ '; font-weight: bold; }\n");
    html.push_str("</style>\n");
    html.push_str("</head>\n<body>\n<div class=\"container\">\n");
    html.push_str("<h1>Contracts</h1>\n");
    html.push_str("<div class=\"path\">");
    html.push_str(&html_escape(path_display));
    html.push_str("</div>\n");
    html.push_str("<ul>\n");

    // Add ".." entry if not at root
    if !is_root {
        let parent_path = if let Some(path) = current_path {
            // Calculate parent path
            if let Some(last_slash) = path.rfind('/') {
                if last_slash == 0 {
                    "/contracts".to_string()
                } else {
                    let parent = &path[..last_slash];
                    // Encode the parent path segments
                    let encoded_parent: String = parent
                        .split('/')
                        .filter(|s| !s.is_empty())
                        .map(|s| urlencoding::encode(s))
                        .collect::<Vec<_>>()
                        .join("/");
                    format!("/contracts/{}", encoded_parent)
                }
            } else {
                // No slash found, parent is root
                "/contracts".to_string()
            }
        } else {
            "/contracts".to_string()
        };
        html.push_str("<li class=\"parent\"><a href=\"");
        html.push_str(&parent_path);
        html.push_str("\">..</a></li>\n");
    }

    // Add directory entries
    for entry in entries {
        let entry_name = &entry.name;
        let entry_url = if let Some(path) = current_path {
            // Encode both the current path and the entry name
            let encoded_path: String = path
                .split('/')
                .filter(|s| !s.is_empty())
                .map(|s| urlencoding::encode(s))
                .collect::<Vec<_>>()
                .join("/");
            format!(
                "/contracts/{}/{}",
                encoded_path,
                urlencoding::encode(entry_name)
            )
        } else {
            format!("/contracts/{}", urlencoding::encode(entry_name))
        };

        let class = match entry.entry_type {
            EntryType::Directory => "dir",
            EntryType::Contract => "file",
        };

        html.push_str("<li class=\"");
        html.push_str(class);
        html.push_str("\"><a href=\"");
        html.push_str(&entry_url);
        html.push_str("\">");
        html.push_str(&html_escape(entry_name));
        html.push_str("</a></li>\n");
    }

    html.push_str("</ul>\n</div>\n</body>\n</html>");
    html
}

/// Render contract content as HTML
fn render_contract_html(contract_id: &str, content: &str) -> String {
    let mut html = String::from("<!DOCTYPE html>\n<html>\n<head>\n");
    html.push_str("<meta charset=\"utf-8\">\n");
    html.push_str("<title>Contract - ");
    html.push_str(&html_escape(contract_id));
    html.push_str("</title>\n");
    html.push_str("<style>\n");
    html.push_str("body { font-family: system-ui, -apple-system, sans-serif; margin: 40px; background: #f5f5f5; }\n");
    html.push_str(".container { max-width: 1000px; margin: 0 auto; background: white; padding: 30px; border-radius: 8px; box-shadow: 0 2px 4px rgba(0,0,0,0.1); }\n");
    html.push_str("h1 { margin-top: 0; color: #333; }\n");
    html.push_str(".path { color: #666; margin-bottom: 20px; font-size: 14px; }\n");
    html.push_str("pre { background: #f8f8f8; padding: 20px; border-radius: 4px; overflow-x: auto; border: 1px solid #ddd; }\n");
    html.push_str("code { font-family: 'Monaco', 'Menlo', 'Ubuntu Mono', monospace; font-size: 13px; line-height: 1.5; }\n");
    html.push_str("a { color: #0066cc; text-decoration: none; }\n");
    html.push_str("a:hover { text-decoration: underline; }\n");
    html.push_str("</style>\n");
    html.push_str("</head>\n<body>\n<div class=\"container\">\n");
    html.push_str("<h1>Contract</h1>\n");
    html.push_str("<div class=\"path\">");

    // Add breadcrumb navigation
    if let Some(last_slash) = contract_id.rfind('/') {
        let parent_path = &contract_id[..last_slash];
        html.push_str("<a href=\"/contracts\">/contracts</a>");
        let mut segments: Vec<&str> = Vec::new();
        for segment in parent_path.split('/') {
            if !segment.is_empty() {
                segments.push(segment);
                let encoded_path: String = segments
                    .iter()
                    .map(|s| urlencoding::encode(s))
                    .collect::<Vec<_>>()
                    .join("/");
                html.push_str(" / <a href=\"/contracts/");
                html.push_str(&encoded_path);
                html.push_str("\">");
                html.push_str(&html_escape(segment));
                html.push_str("</a>");
            }
        }
        html.push_str(" / ");
        html.push_str(&html_escape(&contract_id[last_slash + 1..]));
    } else {
        html.push_str("<a href=\"/contracts\">/contracts</a> / ");
        html.push_str(&html_escape(contract_id));
    }

    html.push_str("</div>\n");
    html.push_str("<pre><code>");
    html.push_str(&html_escape(content));
    html.push_str("</code></pre>\n");
    html.push_str("</div>\n</body>\n</html>");
    html
}

/// Render error as HTML
fn render_error_html(status: StatusCode, message: &str) -> String {
    let is_success = status.is_success();
    let title = if is_success { "Success" } else { "Error" };
    let title_color = if is_success { "#2e7d32" } else { "#d32f2f" };

    let mut html = String::from("<!DOCTYPE html>\n<html>\n<head>\n");
    html.push_str("<meta charset=\"utf-8\">\n");
    html.push_str("<title>");
    html.push_str(title);
    html.push_str("</title>\n");
    html.push_str("<style>\n");
    html.push_str("body { font-family: system-ui, -apple-system, sans-serif; margin: 40px; background: #f5f5f5; }\n");
    html.push_str(".container { max-width: 600px; margin: 0 auto; background: white; padding: 30px; border-radius: 8px; box-shadow: 0 2px 4px rgba(0,0,0,0.1); }\n");
    html.push_str("h1 { margin-top: 0; color: ");
    html.push_str(title_color);
    html.push_str("; }\n");
    html.push_str(".message { color: #666; margin: 20px 0; }\n");
    html.push_str("a { color: #0066cc; text-decoration: none; }\n");
    html.push_str("a:hover { text-decoration: underline; }\n");
    html.push_str("</style>\n");
    html.push_str("</head>\n<body>\n<div class=\"container\">\n");
    html.push_str("<h1>");
    html.push_str(title);
    if !is_success {
        html.push_str(" ");
        html.push_str(&status.as_str());
    }
    html.push_str("</h1>\n");
    html.push_str("<div class=\"message\">");
    html.push_str(&html_escape(message));
    html.push_str("</div>\n");
    html.push_str("<p><a href=\"/contracts\">← Back to contracts</a></p>\n");
    html.push_str("</div>\n</body>\n</html>");
    html
}

/// Escape HTML special characters
fn html_escape(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '<' => "&lt;".to_string(),
            '>' => "&gt;".to_string(),
            '&' => "&amp;".to_string(),
            '"' => "&quot;".to_string(),
            '\'' => "&#x27;".to_string(),
            _ => c.to_string(),
        })
        .collect::<String>()
}

/// Create the axum router with all routes
pub fn create_router(state: AppState) -> Router {
    // Conditional CORS (only needed in dev mode)
    let cors_layer = if state.dev_mode {
        CorsLayer::permissive()
    } else {
        CorsLayer::new()
    };

    Router::new()
        // API routes - checked first
        .route("/contracts", get(get_base_directory))
        .route(
            "/contracts/*contract_id",
            get(get_contract).put(put_contract),
        )
        .route("/events", get(follow_events))
        .route("/store", get(get_store))
        .layer(cors_layer)
        // Fallback to static files for non-API routes
        .fallback(static_file_handler)
        .with_state(state)
}

/// Handler for static files
async fn static_file_handler(State(state): State<AppState>, uri: Uri) -> Response {
    serve_static_or_proxy(uri, state.dev_mode, &state.dev_server_url).await
}

/// GET /events?file=<path>&dir=<path> - Server-sent events for followed
/// contracts. Each debounced batch of file changes is one event whose data is
/// `{"added": [...], "changed": [...], "removed": [...]}`.
///
/// A query that is not taken is answered with the reason alone, as plain
/// text: a path the name rule refuses, one with a link at it or on the way
/// to it, one spelled another way on disk, or one the disk failed at.
async fn follow_events(State(state): State<AppState>, RawQuery(query): RawQuery) -> Response {
    let not_taken = |status: StatusCode, reason: String| {
        Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, "text/plain")
            .body(Body::from(reason))
            .unwrap()
    };
    let follow = match FollowSet::from_query(query.as_deref().unwrap_or(""), state.names) {
        Ok(follow) => follow,
        Err(bad) => {
            let status = match &bad {
                BadQuery::Refused(refused) => refused_status(refused, Way::Follow),
                BadQuery::UnknownParameter(_) => StatusCode::BAD_REQUEST,
            };
            return not_taken(status, bad.to_string());
        }
    };

    // The subscription lives inside the stream, so the watches are released
    // when the client disconnects and axum drops the response body.
    let subscription = match state.watcher.subscribe(follow).await {
        Ok(subscription) => subscription,
        Err(refused) => {
            return not_taken(refused_status(&refused, Way::Follow), refused.to_string());
        }
    };
    let events = subscription.map(|batch| {
        let data = serde_json::to_string(&batch).unwrap_or_default();
        Ok::<_, Infallible>(Event::default().data(data))
    });

    Sse::new(events)
        .keep_alive(KeepAlive::default())
        .into_response()
}

/// GET /contracts - List contents of root directory (contracts and subdirectories)
///
/// One question of the store: what the base directory holds.
async fn get_base_directory(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let wants_html = prefers_html(&headers);

    let listed = match state.store.get(&DirPath::root()) {
        Ok(Found::Directory(entries)) => Ok(entries),
        Ok(_) => Err("Path is not a directory: ''".to_string()),
        Err(refused) => Err(refused.to_string()),
    };
    match listed {
        Ok(entries) => {
            if wants_html {
                let html = render_directory_html(&entries, None);
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                    .body(Body::from(html))
                    .unwrap()
            } else {
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(serde_json::to_string(&entries).unwrap()))
                    .unwrap()
            }
        }
        Err(e) => {
            let error_msg = format!("Failed to list directory: {}", e);
            if wants_html {
                let html = render_error_html(StatusCode::INTERNAL_SERVER_ERROR, &error_msg);
                Response::builder()
                    .status(StatusCode::INTERNAL_SERVER_ERROR)
                    .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                    .body(Body::from(html))
                    .unwrap()
            } else {
                Response::builder()
                    .status(StatusCode::INTERNAL_SERVER_ERROR)
                    .header(header::CONTENT_TYPE, "text/plain")
                    .body(Body::from(error_msg))
                    .unwrap()
            }
        }
    }
}

/// GET /contracts/{contract_id} - Get a specific contract or list directory
///
/// The path arrives decoded once, by the `Path` extractor, and is asked the
/// name rule as a directory path: the name alone cannot say whether it is a
/// directory or a contract. A file is served only when the path is a contract
/// path too.
///
/// The store is then asked once what the path holds (`Store::get`): it
/// reaches the path on disk, reading the listing of each directory on the way
/// once, and gives the listing or the text, or why it is refused. That one
/// question is all: every `GET` looks at the disk, so a contract made at any
/// time is served, and nothing is remembered of it. The lock for a
/// contract's text is shared while the store is asked. Only a capital in
/// lowercase mode and another spelling on disk are answered with their
/// reason; every other refusal, a failure of the disk among them, is the
/// plain not-found until #77.
async fn get_contract(
    State(state): State<AppState>,
    Path(contract_id): Path<String>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let wants_html = prefers_html(&headers);

    let dir = match DirPath::parse(&contract_id, state.names) {
        Ok(dir) => dir,
        Err(reason) => {
            return get_refused(wants_html, &contract_id, &Refused::NotAPath(reason));
        }
    };
    let contract = dir.as_contract().ok();

    let found = {
        let _reading = state.contract_text.read().await;
        state.store.get(&dir)
    };
    let found = match found {
        Ok(found) => found,
        Err(Refused::Disk(_)) => return get_nothing_there(wants_html, &contract_id),
        Err(refused) => return get_refused(wants_html, &contract_id, &refused),
    };

    match (found, contract) {
        (Found::Directory(entries), _) => {
            if wants_html {
                let current_path = (!dir.is_root()).then(|| dir.as_str());
                let html = render_directory_html(&entries, current_path);
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                    .body(Body::from(html))
                    .unwrap()
            } else {
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(serde_json::to_string(&entries).unwrap()))
                    .unwrap()
            }
        }
        (Found::Contract(content), Some(contract)) => {
            if wants_html {
                let html = render_contract_html(contract.as_str(), &content);
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                    .body(Body::from(html))
                    .unwrap()
            } else {
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "application/x-yaml")
                    .body(Body::from(content))
                    .unwrap()
            }
        }
        // Nothing there, or a file that is not a contract.
        _ => get_nothing_there(wants_html, &contract_id),
    }
}

/// PUT /contracts/{contract_id} - Create or update a contract
///
/// The text is looked at first, then the name: the path arrives decoded
/// once, by the `Path` extractor, and is asked the name rule.
async fn put_contract(
    State(state): State<AppState>,
    Path(contract_id): Path<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    let form = response_form(&headers);

    // Parse the request body as string
    let content = match String::from_utf8(body.to_vec()) {
        Ok(content) => content,
        Err(e) => {
            let error_msg = format!("Invalid UTF-8 in request body: {}", e);
            return put_error(form, StatusCode::BAD_REQUEST, error_msg, None);
        }
    };

    // Validate the contract
    match validate_contract(&content) {
        Ok(_) => {
            let contract = match ContractPath::parse(&contract_id, state.names) {
                Ok(contract) => contract,
                Err(reason) => return put_refused(form, &Refused::NotAPath(reason)),
            };

            // Save the contract, with the lock for a contract's text held
            // alone. The store refuses a link in the way, and a path that is
            // on disk under another spelling. Nothing is told of the new
            // file: the watcher hears of it from the disk, as of any other.
            let saved = {
                let _writing = state.contract_text.write().await;
                state.store.write(&contract, &content)
            };
            match saved {
                Ok(_) => {
                    // A success is plain text unless HTML is asked for,
                    // whatever else Accept names.
                    if form == ResponseForm::Html {
                        let html = render_error_html(StatusCode::OK, "Contract saved successfully");
                        Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                            .body(Body::from(html))
                            .unwrap()
                    } else {
                        Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "text/plain")
                            .body(Body::from("Contract saved successfully"))
                            .unwrap()
                    }
                }
                Err(refused) => put_refused(form, &refused),
            }
        }
        Err(rejection) => {
            let error_msg = format!("Validation error: {}", rejection);
            put_error(
                form,
                StatusCode::BAD_REQUEST,
                error_msg,
                Some(rejection.problems()),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn accept(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT, HeaderValue::from_str(value).unwrap());
        headers
    }

    async fn parts(response: Response) -> (StatusCode, String, String) {
        let status = response.status();
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            content_type,
            String::from_utf8(bytes.to_vec()).unwrap(),
        )
    }

    #[test]
    fn the_form_follows_accept() {
        assert_eq!(response_form(&HeaderMap::new()), ResponseForm::Plain);
        assert_eq!(response_form(&accept("text/plain")), ResponseForm::Plain);
        assert_eq!(response_form(&accept("*/*")), ResponseForm::Plain);
        assert_eq!(response_form(&accept("text/html")), ResponseForm::Html);
        assert_eq!(
            response_form(&accept("application/json")),
            ResponseForm::Json
        );
        assert_eq!(
            response_form(&accept("Application/JSON")),
            ResponseForm::Json
        );
        assert_eq!(
            response_form(&accept("application/json, text/html;q=0.1")),
            ResponseForm::Html
        );
        assert_eq!(
            response_form(&accept("text/html,application/xhtml+xml,application/json")),
            ResponseForm::Html
        );
    }

    #[tokio::test]
    async fn a_json_error_carries_the_plain_sentence() {
        let (status, content_type, body) = parts(put_error(
            ResponseForm::Json,
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to save contract: disk full".to_string(),
            None,
        ))
        .await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(content_type, "application/json");
        assert_eq!(body, r#"{"error":"Failed to save contract: disk full"}"#);
    }

    #[tokio::test]
    async fn a_json_rejection_carries_its_problems() {
        let content = "kind: Agent\nname: a\n---\nkind: Agent\nname: b\nprovides:\n  - name: s\n    bogus: 1\n";
        let rejection = validate_contract(content).unwrap_err();
        let problem = &rejection.problems()[0];
        let sentence = format!("Validation error: {}", rejection);

        let (status, content_type, body) = parts(put_error(
            ResponseForm::Json,
            StatusCode::BAD_REQUEST,
            sentence.clone(),
            Some(rejection.problems()),
        ))
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(content_type, "application/json");
        let expected = format!(
            r#"{{"error":{},"problems":[{{"kind":"not-an-item","document":2,"line":{},"column":{},"message":{}}}]}}"#,
            serde_json::to_string(&sentence).unwrap(),
            problem.line.unwrap(),
            problem.column.unwrap(),
            serde_json::to_string(&problem.message).unwrap(),
        );
        assert_eq!(body, expected);

        let semantic =
            validate_contract("kind: Agent\nname: a\nprovides:\n  - name: \"{{?svc}} is up\"\n")
                .unwrap_err();
        let (_, _, body) = parts(put_error(
            ResponseForm::Json,
            StatusCode::BAD_REQUEST,
            format!("Validation error: {}", semantic),
            Some(semantic.problems()),
        ))
        .await;
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(value["problems"][0]["kind"], "semantic");
        assert_eq!(value["problems"][0]["document"], 1);
        assert!(value["problems"][0]["line"].is_null());
        assert!(value["problems"][0]["column"].is_null());
    }

    #[tokio::test]
    async fn plain_and_html_errors_are_unchanged() {
        let message = "Validation error: YAML parsing error: x".to_string();
        let (status, content_type, body) = parts(put_error(
            ResponseForm::Plain,
            StatusCode::BAD_REQUEST,
            message.clone(),
            Some(vec![]),
        ))
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(content_type, "text/plain");
        assert_eq!(body, message);

        let (status, content_type, body) = parts(put_error(
            ResponseForm::Html,
            StatusCode::BAD_REQUEST,
            message.clone(),
            Some(vec![]),
        ))
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(content_type, "text/html; charset=utf-8");
        assert_eq!(body, render_error_html(StatusCode::BAD_REQUEST, &message));
    }

    /// A base dir of its own for one test, removed when the test ends.
    struct BaseDir(std::path::PathBuf);

    impl BaseDir {
        fn new(test: &str) -> BaseDir {
            let path = std::env::temp_dir().join(format!("pt-put-{}-{}", std::process::id(), test));
            std::fs::create_dir_all(&path).unwrap();
            BaseDir(path)
        }
    }

    impl Drop for BaseDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A directory closed to whoever is not root, and opened again when this
    /// is dropped: an assertion that fails meanwhile leaves nothing behind
    /// that cannot be deleted.
    #[cfg(unix)]
    struct Closed(std::path::PathBuf);

    #[cfg(unix)]
    impl Closed {
        /// `None` for whoever may read it all the same (root): the test has
        /// nothing to show there.
        fn new(path: std::path::PathBuf) -> Option<Closed> {
            Closed::to(path, 0o000)
        }

        /// The same, closed to `mode`, which takes its listing away.
        fn to(path: std::path::PathBuf, mode: u32) -> Option<Closed> {
            let closed = Closed(path);
            closed.set(mode);
            std::fs::read_dir(&closed.0).is_err().then_some(closed)
        }

        fn set(&self, mode: u32) {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(mode));
        }
    }

    #[cfg(unix)]
    impl Drop for Closed {
        fn drop(&mut self) {
            self.set(0o755);
        }
    }

    /// What `PUT /contracts/{path}` answers over `dir`.
    async fn put(
        dir: &BaseDir,
        path: &str,
        headers: HeaderMap,
        body: &[u8],
    ) -> (StatusCode, String, String) {
        put_to(&state(dir), path, headers, body).await
    }

    fn state(dir: &BaseDir) -> AppState {
        state_in(dir, NameMode::AsWritten)
    }

    /// A server over `dir` that takes names in `mode`, as the switch or the
    /// file system would have it.
    fn state_in(dir: &BaseDir, mode: NameMode) -> AppState {
        AppState::new(Store::open(&dir.0, mode).unwrap(), false, String::new()).unwrap()
    }

    /// The same, from a server already running.
    async fn put_to(
        state: &AppState,
        path: &str,
        headers: HeaderMap,
        body: &[u8],
    ) -> (StatusCode, String, String) {
        let response = put_contract(
            State(state.clone()),
            Path(path.to_string()),
            headers,
            axum::body::Bytes::copy_from_slice(body),
        )
        .await
        .into_response();
        parts(response).await
    }

    const UNREADABLE: &str = "kind: Agent\nname: [x\n";

    #[tokio::test]
    async fn put_saves_text_that_reads_and_answers_in_plain_text() {
        let dir = BaseDir::new("saves");
        for (path, text) in [("a.yaml", "kind: Agent\nname: a\n"), ("empty.yaml", "")] {
            let (status, content_type, body) =
                put(&dir, path, accept("application/json"), text.as_bytes()).await;
            assert_eq!(status, StatusCode::OK, "{}", body);
            assert_eq!(content_type, "text/plain");
            assert_eq!(body, "Contract saved successfully");
            assert_eq!(std::fs::read_to_string(dir.0.join(path)).unwrap(), text);
        }
    }

    #[tokio::test]
    async fn put_rejects_text_that_does_not_read_and_saves_nothing() {
        let dir = BaseDir::new("rejects");
        let (status, content_type, plain) =
            put(&dir, "a.yaml", HeaderMap::new(), UNREADABLE.as_bytes()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(content_type, "text/plain");
        assert!(
            plain.starts_with("Validation error: YAML parsing error: "),
            "{}",
            plain
        );

        let (status, content_type, body) = put(
            &dir,
            "a.yaml",
            accept("application/json"),
            UNREADABLE.as_bytes(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(content_type, "application/json");
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(value["error"], plain.as_str());
        assert_eq!(value["problems"].as_array().unwrap().len(), 1);
        assert_eq!(value["problems"][0]["kind"], "syntax");

        let (status, content_type, _) =
            put(&dir, "a.yaml", accept("text/html"), UNREADABLE.as_bytes()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(content_type, "text/html; charset=utf-8");

        assert!(!dir.0.join("a.yaml").exists());
    }

    #[tokio::test]
    async fn put_errors_that_are_not_validation_carry_no_problems() {
        let dir = BaseDir::new("others");
        let (status, content_type, body) =
            put(&dir, "a.yaml", accept("application/json"), &[0xff, 0xfe]).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(content_type, "application/json");
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        let error = value["error"].as_str().unwrap();
        assert!(
            error.starts_with("Invalid UTF-8 in request body: "),
            "{}",
            error
        );
        assert!(value.get("problems").is_none(), "{}", body);

        let (status, content_type, body) = put(
            &dir,
            ".hidden.yaml",
            accept("application/json"),
            b"kind: Agent\nname: a\n",
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(content_type, "application/json");
        assert_eq!(
            body,
            r#"{"error":"Cannot save contract: '.hidden.yaml' starts with '.'"}"#
        );
    }

    const READABLE: &[u8] = b"kind: Agent\nname: a\n";

    /// `PUT` refuses `path` for `reason`, in all three forms, and no more
    /// contracts are on disk than before: `GET` serves nothing at the path.
    async fn assert_refused(state: &AppState, path: &str, reason: &str) {
        let before = on_disk(state);
        let sentence = format!("Cannot save contract: {}", reason);

        let (status, content_type, body) = put_to(state, path, HeaderMap::new(), READABLE).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{}: {}", path, body);
        assert_eq!(content_type, "text/plain");
        assert_eq!(body, sentence);

        let (status, content_type, body) =
            put_to(state, path, accept("application/json"), READABLE).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(content_type, "application/json");
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(value, serde_json::json!({ "error": sentence }));

        let (status, content_type, body) = put_to(state, path, accept("text/html"), READABLE).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(content_type, "text/html; charset=utf-8");
        assert_eq!(body, render_error_html(StatusCode::BAD_REQUEST, &sentence));

        assert_eq!(on_disk(state), before);
        let (status, _, body) = get_from(state, path, HeaderMap::new()).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{}: {}", path, body);
    }

    /// The cases are the rule's own (`contract_path.rs`); this one shows that
    /// `PUT` asks it.
    #[tokio::test]
    async fn put_refuses_a_name_that_is_not_a_contract_path() {
        let dir = BaseDir::new("names");
        let state = state(&dir);
        let reason = "' ' is not allowed in a contract path, only a-z, A-Z, 0-9, '-', '_' and '.'";
        assert_refused(&state, "new/a b.yaml", reason).await;
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 0);
    }

    /// What `GET /contracts/{path}` answers from a server already running.
    async fn get_from(
        state: &AppState,
        path: &str,
        headers: HeaderMap,
    ) -> (StatusCode, String, String) {
        let response = get_contract(State(state.clone()), Path(path.to_string()), headers)
            .await
            .into_response();
        parts(response).await
    }

    /// `GET` answers that nothing is at `path`, in both of its forms.
    async fn assert_nothing_there(state: &AppState, path: &str) {
        let sentence = format!("Contract not found: {}", path);

        let (status, content_type, body) = get_from(state, path, HeaderMap::new()).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{}: {}", path, body);
        assert_eq!(content_type, "text/plain");
        assert_eq!(body, sentence);

        let (status, content_type, body) = get_from(state, path, accept("text/html")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(content_type, "text/html; charset=utf-8");
        assert_eq!(body, render_error_html(StatusCode::NOT_FOUND, &sentence));
    }

    /// `GET` answers that `path` is not found for `reason`, in both of its
    /// forms: the two refusals about case say why.
    async fn assert_not_found_for(state: &AppState, path: &str, reason: &str) {
        let sentence = format!("Contract not found: {}", reason);

        let (status, content_type, body) = get_from(state, path, HeaderMap::new()).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{}: {}", path, body);
        assert_eq!(content_type, "text/plain");
        assert_eq!(body, sentence);

        let (status, content_type, body) = get_from(state, path, accept("text/html")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(content_type, "text/html; charset=utf-8");
        assert_eq!(body, render_error_html(StatusCode::NOT_FOUND, &sentence));
    }

    /// The follow query is refused with `reason` alone, and takes no watch.
    async fn assert_not_followed(state: &AppState, query: &str, reason: &str) {
        let (status, content_type, body) = follow(state, query).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{}: {}", query, body);
        assert_eq!(content_type, "text/plain");
        assert_eq!(body, reason);
        assert!(state.watcher.watched().is_empty(), "{}", query);
    }

    /// The contract paths the store's walk finds, sorted. The server keeps
    /// no record of its own: this is all there is to serve.
    fn on_disk(state: &AppState) -> Vec<String> {
        let walked = state.store.walk(&DirPath::root()).expect("walk");
        let contracts = walked.contracts.iter();
        contracts.map(|path| path.to_string()).collect()
    }

    /// What `GET /contracts` answers, as JSON.
    async fn base_listing(state: &AppState) -> String {
        let listing = get_base_directory(State(state.clone()), HeaderMap::new()).await;
        let (status, content_type, body) = parts(listing.into_response()).await;
        assert_eq!(status, StatusCode::OK, "{}", body);
        assert_eq!(content_type, "application/json");
        body
    }

    /// Whether the file system `dir` is on tells `probe` from `PROBE`: found
    /// out by making one and looking for the other, following nothing.
    fn tells_case_apart(dir: &std::path::Path) -> bool {
        std::fs::write(dir.join("probe"), "").expect("probe");
        let other = std::fs::symlink_metadata(dir.join("PROBE")).is_ok();
        std::fs::remove_file(dir.join("probe")).expect("remove probe");
        !other
    }

    /// `GET /store` through the router, with `Accept` as given.
    async fn store_says(state: &AppState, accepts: Option<&str>) -> (StatusCode, String, String) {
        use axum::http::Request;
        use tower::ServiceExt;

        let mut request = Request::builder().uri("/store");
        if let Some(accepts) = accepts {
            request = request.header(header::ACCEPT, accepts);
        }
        let request = request.body(Body::empty()).unwrap();
        parts(create_router(state.clone()).oneshot(request).await.unwrap()).await
    }

    #[tokio::test]
    async fn the_store_says_which_name_mode_the_server_is_in() {
        let dir = BaseDir::new("store-mode");
        for (mode, body) in [
            (NameMode::Lowercase, r#"{"names":"lowercase"}"#),
            (NameMode::AsWritten, r#"{"names":"as-written"}"#),
        ] {
            let state = state_in(&dir, mode);
            // As JSON, whatever is asked for.
            for accepts in [
                None,
                Some("application/json"),
                Some("text/html"),
                Some("*/*"),
            ] {
                let said = store_says(&state, accepts).await;
                let json = "application/json".to_string();
                assert_eq!(
                    said,
                    (StatusCode::OK, json, body.to_string()),
                    "{:?}",
                    accepts
                );
            }
        }
    }

    const CAPITAL: &str = "has a capital letter, and this server takes lowercase names";

    /// Lowercase mode, which `--lowercase-names` gives on any file system: a
    /// name with a capital is refused by `PUT`, `GET` and the follow query,
    /// each with the rule's sentence.
    #[tokio::test]
    async fn in_lowercase_mode_a_name_with_a_capital_is_refused() {
        let dir = BaseDir::new("lowercase-names");
        let state = state_in(&dir, NameMode::Lowercase);

        for path in ["A.yaml", "Sub/a.yaml", "sub/A.yaml", "new/Deep/a.yml"] {
            let reason = format!("'{}' {}", path, CAPITAL);
            assert_refused(&state, path, &reason).await;
            assert_not_found_for(&state, path, &reason).await;
            assert_not_followed(&state, &format!("file={}", path), &reason).await;
            assert_not_followed(&state, &format!("file=a.yaml&dir={}", path), &reason).await;
        }
        // A directory path.
        let reason = format!("'Sub/deep' {}", CAPITAL);
        assert_not_found_for(&state, "Sub/deep", &reason).await;
        assert_not_followed(&state, "dir=Sub/deep", &reason).await;
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 0);

        // A name with another fault is refused for that, and the character
        // lists the letters this mode takes.
        let reason = "' ' is not allowed in a contract path, only a-z, 0-9, '-', '_' and '.'";
        assert_refused(&state, "A b.yaml", reason).await;
        assert_nothing_there(&state, "A b.yaml").await;
        assert_refused(&state, "Sub/.a.yaml", "'.a.yaml' starts with '.'").await;
        assert_nothing_there(&state, "Sub/.a.yaml").await;

        // A lowercase name is taken as ever.
        let (status, _, body) = put_to(&state, "new/a.yaml", HeaderMap::new(), READABLE).await;
        assert_eq!(status, StatusCode::OK, "{}", body);
        let (status, _, body) = get_from(&state, "new/a.yaml", HeaderMap::new()).await;
        assert_eq!(status, StatusCode::OK, "{}", body);
        let (status, _, _) = follow(&state, "file=new/a.yaml&dir=new").await;
        assert_eq!(status, StatusCode::OK);
    }

    /// Lowercase mode: a file and a directory with a capital on disk are not
    /// listed and not served, under their own names or a lowercase spelling.
    #[tokio::test]
    async fn in_lowercase_mode_a_capital_on_disk_is_not_listed_or_served() {
        let dir = BaseDir::new("lowercase-disk");
        for file in [
            "ok.yaml",
            "low/b.yaml",
            "Upper.yaml",
            "Caps/a.yaml",
            "low/Deep/c.yaml",
        ] {
            let target = dir.0.join(file);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(target, READABLE).unwrap();
        }
        let state = state_in(&dir, NameMode::Lowercase);
        assert_eq!(on_disk(&state), ["low/b.yaml", "ok.yaml"]);

        assert_eq!(
            base_listing(&state).await,
            r#"[{"name":"low","type":"directory"},{"name":"ok.yaml","type":"contract"}]"#
        );
        let (status, _, body) = get_from(&state, "low", HeaderMap::new()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, r#"[{"name":"b.yaml","type":"contract"}]"#);

        for path in [
            "Upper.yaml",
            "Caps",
            "Caps/a.yaml",
            "low/Deep",
            "low/Deep/c.yaml",
        ] {
            let reason = format!("'{}' {}", path, CAPITAL);
            assert_not_found_for(&state, path, &reason).await;
            assert_not_followed(&state, &format!("dir={}", path), &reason).await;
        }
        // The lowercase spelling finds nothing where the file system tells
        // case apart, and is refused by the guard where it does not.
        let apart = tells_case_apart(&dir.0);
        for (path, on_disk) in [
            ("upper.yaml", "Upper.yaml"),
            ("caps", "Caps"),
            ("caps/a.yaml", "Caps/a.yaml"),
            ("low/deep/c.yaml", "low/Deep/c.yaml"),
        ] {
            if apart {
                assert_nothing_there(&state, path).await;
            } else {
                let reason = format!("'{}' is spelled '{}' on disk", path, on_disk);
                assert_not_found_for(&state, path, &reason).await;
                assert_not_followed(&state, &format!("dir={}", path), &reason).await;
            }
        }
        assert_eq!(
            base_listing(&state).await,
            r#"[{"name":"low","type":"directory"},{"name":"ok.yaml","type":"contract"}]"#
        );
    }

    /// The guard, through the whole request, as written: where the file
    /// system does not tell case apart, another spelling of a file, or of a
    /// directory on the way, is refused by `GET`, `PUT` and the follow query,
    /// each naming the spelling on disk. Nothing is written or watched.
    #[tokio::test]
    async fn another_spelling_of_a_name_on_disk_is_refused() {
        let dir = BaseDir::new("spelling");
        std::fs::create_dir_all(dir.0.join("Sub/deep")).unwrap();
        std::fs::write(dir.0.join("Sub/a.yaml"), "kept").unwrap();
        std::fs::write(dir.0.join("Sub/deep/B.yaml"), "kept").unwrap();
        let state = state(&dir);
        // Made after the start, while nothing watched.
        std::fs::write(dir.0.join("Sub/late.yaml"), READABLE).unwrap();
        if tells_case_apart(&dir.0) {
            println!("this file system tells case apart: the test does not apply");
            assert_nothing_there(&state, "sub/a.yaml").await;
            return;
        }
        println!("this file system does not tell case apart: the test applies");
        let there = ["Sub/a.yaml", "Sub/deep/B.yaml", "Sub/late.yaml"];
        assert_eq!(on_disk(&state), there);

        for (path, on_disk) in [
            // A file, a directory on the way, and both.
            ("Sub/A.yaml", "Sub/a.yaml"),
            ("sub/a.yaml", "Sub/a.yaml"),
            ("SUB/DEEP/b.yaml", "Sub/deep/B.yaml"),
            ("sub/late.yaml", "Sub/late.yaml"),
            ("Sub/Late.yaml", "Sub/late.yaml"),
            // Nothing is at the end of these: `PUT` would make it.
            ("sub/new.yaml", "Sub/new.yaml"),
            ("Sub/DEEP/new/c.yaml", "Sub/deep/new/c.yaml"),
        ] {
            let reason = format!("'{}' is spelled '{}' on disk", path, on_disk);
            assert_not_found_for(&state, path, &reason).await;
            assert_refused(&state, path, &reason).await;
            assert_not_followed(&state, &format!("file={}", path), &reason).await;
            assert_not_followed(&state, &format!("dir=Sub&file={}", path), &reason).await;
        }
        // A directory.
        for (path, on_disk) in [
            ("sub", "Sub"),
            ("Sub/Deep", "Sub/deep"),
            ("SUB/nope", "Sub/nope"),
        ] {
            let reason = format!("'{}' is spelled '{}' on disk", path, on_disk);
            assert_not_found_for(&state, path, &reason).await;
            assert_not_followed(&state, &format!("dir={}", path), &reason).await;
        }

        // Nothing was written or made, and nothing is watched.
        let read = |path: &str| std::fs::read_to_string(dir.0.join(path)).unwrap();
        assert_eq!(read("Sub/a.yaml"), "kept");
        assert_eq!(read("Sub/deep/B.yaml"), "kept");
        let mut in_sub: Vec<_> = std::fs::read_dir(dir.0.join("Sub"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        in_sub.sort();
        assert_eq!(in_sub, ["a.yaml", "deep", "late.yaml"]);
        assert_eq!(
            std::fs::read_dir(dir.0.join("Sub/deep")).unwrap().count(),
            1
        );
        assert_eq!(on_disk(&state), there);
        assert!(state.watcher.watched().is_empty());

        // As the disk spells it, each is served, saved and followed.
        let (status, _, body) = get_from(&state, "Sub/late.yaml", HeaderMap::new()).await;
        assert_eq!(status, StatusCode::OK, "{}", body);
        let (status, _, body) = put_to(&state, "Sub/deep/B.yaml", HeaderMap::new(), READABLE).await;
        assert_eq!(status, StatusCode::OK, "{}", body);
        let (status, _, _) = follow(&state, "file=Sub/a.yaml&dir=Sub/deep").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(on_disk(&state), there);
    }

    /// A file that is not a contract is passed by without a word, so nothing
    /// is said of how it is spelled either: `GET` answers the plain not-found
    /// and a follow of it is taken and not watched, as for any path with no
    /// directory at it. A directory on the way is still asked about, and so
    /// is a file at a contract path.
    #[tokio::test]
    async fn nothing_is_said_of_how_a_file_that_is_not_a_contract_is_spelled() {
        let dir = BaseDir::new("quiet");
        std::fs::create_dir_all(dir.0.join("Sub")).unwrap();
        std::fs::write(dir.0.join("Notes.txt"), "x").unwrap();
        std::fs::write(dir.0.join("Sub/Notes.txt"), "x").unwrap();
        std::fs::write(dir.0.join("Sub/a.yaml"), READABLE).unwrap();
        let state = state(&dir);

        let mut paths = vec!["Notes.txt", "Sub/Notes.txt", "Notes.txt/x.yaml"];
        if tells_case_apart(&dir.0) {
            println!("this file system tells case apart: other spellings do not apply");
        } else {
            println!("this file system does not tell case apart: other spellings apply");
            paths.extend([
                "notes.txt",
                "NOTES.TXT",
                "Sub/notes.txt",
                "notes.txt/x.yaml",
            ]);
        }
        for path in paths {
            assert_nothing_there(&state, path).await;
            let kind = if path.ends_with(".yaml") {
                "file"
            } else {
                "dir"
            };
            let query = format!("{}={}", kind, path);
            let (status, _, body) = follow(&state, &query).await;
            assert_eq!(status, StatusCode::OK, "{}: {}", query, body);
            // Taken, and nothing is watched for it while it is held.
            let follow = FollowSet::from_query(&query, state.names).unwrap();
            let held = state.watcher.subscribe(follow).await.expect("taken");
            assert!(state.watcher.watched().is_empty(), "{}", query);
            drop(held);
        }
        if tells_case_apart(&dir.0) {
            return;
        }

        for (path, on_disk) in [
            ("sub/Notes.txt", "Sub/Notes.txt"),
            ("sub/notes.txt", "Sub/notes.txt"),
            ("Sub/A.yaml", "Sub/a.yaml"),
        ] {
            let reason = format!("'{}' is spelled '{}' on disk", path, on_disk);
            assert_not_found_for(&state, path, &reason).await;
        }
        let reason = "'sub/notes.txt' is spelled 'Sub/notes.txt' on disk";
        assert_not_followed(&state, "dir=sub/notes.txt", reason).await;
    }

    /// A directory that may be gone into and not listed: the guard cannot
    /// say how a name in it is spelled, so the disk has failed. `PUT` and the
    /// follow query answer `500`; `GET` answers the plain `404` until its
    /// statuses follow the table (#77).
    #[tokio::test]
    #[cfg(unix)]
    async fn a_directory_that_cannot_be_listed_is_a_disk_failure() {
        let dir = BaseDir::new("unlistable");
        std::fs::create_dir_all(dir.0.join("xo/sub")).unwrap();
        std::fs::write(dir.0.join("xo/a.yaml"), "kept").unwrap();
        std::fs::write(dir.0.join("xo/sub/b.yaml"), "kept").unwrap();
        let state = state(&dir);
        let Some(closed) = Closed::to(dir.0.join("xo"), 0o333) else {
            return;
        };

        for path in ["xo/a.yaml", "xo/sub/b.yaml", "xo/sub/new.yaml"] {
            let (status, content_type, body) =
                put_to(&state, path, HeaderMap::new(), READABLE).await;
            assert_eq!(
                status,
                StatusCode::INTERNAL_SERVER_ERROR,
                "{}: {}",
                path,
                body
            );
            assert_eq!(content_type, "text/plain");
            assert!(
                body.starts_with("Failed to save contract: Failed to list 'xo': "),
                "{}",
                body
            );
            assert!(!body.contains(dir.0.to_str().unwrap()), "{}", body);
        }
        for query in [
            "file=xo/a.yaml",
            "dir=xo/sub",
            "file=xo/sub/b.yaml",
            "dir=&dir=xo/sub",
        ] {
            let (status, content_type, body) = follow(&state, query).await;
            assert_eq!(
                status,
                StatusCode::INTERNAL_SERVER_ERROR,
                "{}: {}",
                query,
                body
            );
            assert_eq!(content_type, "text/plain");
            assert!(body.starts_with("Failed to list 'xo': "), "{}", body);
            for base in [dir.0.clone(), dir.0.canonicalize().unwrap()] {
                assert!(!body.contains(base.to_str().unwrap()), "{}", body);
            }
            assert!(state.watcher.watched().is_empty(), "{}", query);
        }
        for path in ["xo/a.yaml", "xo/sub", "xo/sub/b.yaml"] {
            assert_nothing_there(&state, path).await;
        }

        drop(closed);
        let read = |path: &str| std::fs::read_to_string(dir.0.join(path)).unwrap();
        assert_eq!(read("xo/a.yaml"), "kept");
        assert_eq!(read("xo/sub/b.yaml"), "kept");
        assert!(!dir.0.join("xo/sub/new.yaml").exists());
    }

    #[tokio::test]
    async fn get_serves_a_contract_and_lists_a_directory() {
        let dir = BaseDir::new("get");
        std::fs::create_dir(dir.0.join("sub")).unwrap();
        std::fs::write(dir.0.join("sub/a.yaml"), READABLE).unwrap();
        std::fs::write(dir.0.join("sub/notes.txt"), "x").unwrap();
        let state = state(&dir);

        let (status, content_type, body) = get_from(&state, "sub/a.yaml", HeaderMap::new()).await;
        assert_eq!(status, StatusCode::OK, "{}", body);
        assert_eq!(content_type, "application/x-yaml");
        assert_eq!(body.as_bytes(), READABLE);

        let (status, content_type, body) = get_from(&state, "sub", HeaderMap::new()).await;
        assert_eq!(status, StatusCode::OK, "{}", body);
        assert_eq!(content_type, "application/json");
        assert_eq!(body, r#"[{"name":"a.yaml","type":"contract"}]"#);

        // A contract path with nothing there, and a file that is not a
        // contract, get the plain not-found.
        assert_nothing_there(&state, "sub/b.yaml").await;
        assert_nothing_there(&state, "sub/notes.txt").await;
    }

    /// Every `GET` looks at the disk: a contract made after the server
    /// started, with nothing watching, is served and listed, one changed is
    /// served as it is now, and one removed is not found. Nothing is kept of
    /// any of it, and no watch is taken.
    #[tokio::test]
    async fn get_serves_a_contract_made_after_the_start() {
        let dir = BaseDir::new("get-late");
        std::fs::write(dir.0.join("old.yaml"), READABLE).unwrap();
        let state = state(&dir);

        std::fs::create_dir_all(dir.0.join("new/deep")).unwrap();
        std::fs::write(dir.0.join("late.yaml"), "kind: Agent\nname: late\n").unwrap();
        std::fs::write(dir.0.join("new/deep/b.yml"), "kind: Agent\nname: b\n").unwrap();
        for (path, text) in [
            ("late.yaml", "kind: Agent\nname: late\n"),
            ("new/deep/b.yml", "kind: Agent\nname: b\n"),
        ] {
            let (status, content_type, body) = get_from(&state, path, HeaderMap::new()).await;
            assert_eq!(status, StatusCode::OK, "{}: {}", path, body);
            assert_eq!(content_type, "application/x-yaml");
            assert_eq!(body, text);
        }
        assert_eq!(
            base_listing(&state).await,
            concat!(
                r#"[{"name":"late.yaml","type":"contract"},{"name":"new","type":"directory"},"#,
                r#"{"name":"old.yaml","type":"contract"}]"#
            )
        );
        let (status, _, body) = get_from(&state, "new/deep", HeaderMap::new()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, r#"[{"name":"b.yml","type":"contract"}]"#);

        // Changed, and then gone.
        std::fs::write(dir.0.join("late.yaml"), "kind: Agent\nname: later\n").unwrap();
        let (status, _, body) = get_from(&state, "late.yaml", HeaderMap::new()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "kind: Agent\nname: later\n");
        std::fs::remove_file(dir.0.join("late.yaml")).unwrap();
        std::fs::remove_file(dir.0.join("old.yaml")).unwrap();
        assert_nothing_there(&state, "late.yaml").await;
        assert_nothing_there(&state, "old.yaml").await;
        assert!(state.watcher.watched().is_empty());
    }

    /// The watcher is told nothing by `PUT`: it hears of the file from the
    /// disk, and compares it with what it remembers. So a new file saved
    /// under a followed directory is `added`, and one saved over is
    /// `changed`.
    #[tokio::test]
    async fn a_new_file_saved_with_put_is_added_and_one_saved_over_is_changed() {
        use crate::watch::ChangeBatch;
        use std::time::Duration;

        let dir = BaseDir::new("put-added");
        std::fs::create_dir(dir.0.join("sub")).unwrap();
        std::fs::write(dir.0.join("sub/old.yaml"), READABLE).unwrap();
        let state = state(&dir);
        let follow = FollowSet::from_query("dir=sub", state.names).unwrap();
        let mut events = state.watcher.subscribe(follow).await.expect("taken");
        // Let the native watcher settle, so that what was made above is not
        // heard of.
        tokio::time::sleep(Duration::from_millis(300)).await;

        // Everything heard until `done` holds for it, and for a while after.
        async fn heard(
            events: &mut crate::watch::Subscription,
            done: impl Fn(&ChangeBatch) -> bool,
        ) -> ChangeBatch {
            let mut all = ChangeBatch::default();
            loop {
                let wait = if done(&all) { 1500 } else { 10_000 };
                match tokio::time::timeout(Duration::from_millis(wait), events.next()).await {
                    Ok(Some(batch)) => {
                        all.added.extend(batch.added);
                        all.changed.extend(batch.changed);
                        all.removed.extend(batch.removed);
                    }
                    _ if done(&all) => return all,
                    _ => panic!("timed out waiting; got so far: {:?}", all),
                }
            }
        }
        let only = |path: &str| [path.to_string()].into_iter().collect();

        // A new file, in a new directory too.
        for path in ["sub/new.yaml", "sub/deep/new.yaml"] {
            let (status, _, body) = put_to(&state, path, HeaderMap::new(), READABLE).await;
            assert_eq!(status, StatusCode::OK, "{}", body);
            let got = heard(&mut events, |b| b.added.contains(path)).await;
            assert_eq!(got.added, only(path), "{:?}", got);
            assert!(got.removed.is_empty(), "{:?}", got);
            // Written once more by its own event at most, and nothing else.
            assert!(got.changed.is_subset(&got.added), "{:?}", got);
        }

        // Saved over: the new one, and the one that was there at the start.
        for path in ["sub/new.yaml", "sub/old.yaml"] {
            let text = b"kind: Agent\nname: over\n";
            let (status, _, body) = put_to(&state, path, HeaderMap::new(), text).await;
            assert_eq!(status, StatusCode::OK, "{}", body);
            let got = heard(&mut events, |b| b.changed.contains(path)).await;
            assert_eq!(got.changed, only(path), "{:?}", got);
            assert!(got.added.is_empty() && got.removed.is_empty(), "{:?}", got);
        }
    }

    #[tokio::test]
    async fn get_of_a_hidden_directory_answers_as_for_one_that_is_not_there() {
        let dir = BaseDir::new("get-hidden");
        std::fs::create_dir_all(dir.0.join(".git/refs")).unwrap();
        std::fs::write(dir.0.join(".git/a.yaml"), READABLE).unwrap();
        std::fs::create_dir(dir.0.join("sub")).unwrap();
        let state = state(&dir);

        // The two answers differ only in the path each was asked for.
        for form in [HeaderMap::new(), accept("text/html"), accept("application/json")] {
            let hidden = get_from(&state, ".git", form.clone()).await;
            let missing = get_from(&state, "nope", form).await;
            assert_eq!(hidden.0, StatusCode::NOT_FOUND);
            assert_eq!((hidden.0, &hidden.1), (missing.0, &missing.1));
            assert_eq!(hidden.2.replace(".git", "nope"), missing.2);
        }
        for path in [".git", ".git/refs", ".git/a.yaml", "sub/..", "nope", "nope/a.yaml"] {
            assert_nothing_there(&state, path).await;
        }
    }

    #[tokio::test]
    async fn get_does_not_serve_a_file_under_a_name_the_rule_refuses() {
        let dir = BaseDir::new("get-refused");
        std::fs::write(dir.0.join("a b.yaml"), READABLE).unwrap();
        std::fs::create_dir(dir.0.join("my docs")).unwrap();
        std::fs::write(dir.0.join("my docs/a.yaml"), READABLE).unwrap();
        let state = state(&dir);

        for path in ["a b.yaml", "my docs", "my docs/a.yaml"] {
            assert_nothing_there(&state, path).await;
        }
        assert_eq!(base_listing(&state).await, "[]");
    }

    #[tokio::test]
    async fn get_answers_not_found_for_a_contract_it_cannot_read() {
        let dir = BaseDir::new("get-unreadable");
        std::fs::write(dir.0.join("a.yaml"), [0xff, 0xfe]).unwrap();
        std::fs::create_dir(dir.0.join("gone")).unwrap();
        std::fs::write(dir.0.join("gone/b.yaml"), READABLE).unwrap();
        let state = state(&dir);

        // One is not text, and the other's directory has become a file.
        std::fs::remove_dir_all(dir.0.join("gone")).unwrap();
        std::fs::write(dir.0.join("gone"), "a file").unwrap();
        for path in ["a.yaml", "gone/b.yaml"] {
            assert_nothing_there(&state, path).await;
        }
    }

    /// The handlers above are called with the path already taken out of the
    /// URL. This one goes through the router, which decodes it, to show that
    /// nothing decodes it a second time.
    #[tokio::test]
    async fn a_path_is_decoded_once() {
        use axum::http::{Method, Request};
        use tower::ServiceExt;

        let dir = BaseDir::new("decoded-once");
        std::fs::write(dir.0.join("a-b.yaml"), READABLE).unwrap();
        let state = state(&dir);
        let ask = |method: Method, uri: &str, body: &'static [u8]| {
            let request = Request::builder()
                .method(method)
                .uri(uri)
                .body(Body::from(body))
                .unwrap();
            let router = create_router(state.clone());
            async move { parts(router.oneshot(request).await.unwrap()).await }
        };

        // `%2D` is `-`: decoded once it names the file, in a directory too.
        let (status, _, body) = ask(Method::GET, "/contracts/a%2Db.yaml", b"").await;
        assert_eq!(status, StatusCode::OK, "{}", body);
        let (status, _, body) = ask(Method::PUT, "/contracts/new%2Fc%2Dd.yaml", READABLE).await;
        assert_eq!(status, StatusCode::OK, "{}", body);
        assert_eq!(std::fs::read(dir.0.join("new/c-d.yaml")).unwrap(), READABLE);

        // `%252D` is `%2D` once decoded, and `%` is outside the rule. Decoded
        // twice it would be `a-b.yaml`.
        let (status, content_type, body) =
            ask(Method::PUT, "/contracts/a%252Db.yaml", b"kind: Agent\nname: b\n").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(content_type, "text/plain");
        assert_eq!(
            body,
            "Cannot save contract: '%' is not allowed in a contract path, only a-z, A-Z, 0-9, '-', '_' and '.'"
        );
        assert_eq!(std::fs::read(dir.0.join("a-b.yaml")).unwrap(), READABLE);
        assert!(!dir.0.join("a%2Db.yaml").exists());

        let (status, _, body) = ask(Method::GET, "/contracts/a%252Db.yaml", b"").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body, "Contract not found: a%2Db.yaml");
        let (status, _, body) = ask(Method::GET, "/contracts/new%252Fc-d.yaml", b"").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body, "Contract not found: new%2Fc-d.yaml");
    }

    #[tokio::test]
    async fn the_follow_query_is_refused_with_the_reason_alone() {
        let dir = BaseDir::new("follow-query");
        let state = state(&dir);
        for (query, reason) in [
            ("dir=sub/", "'sub/' has an empty path segment"),
            ("file=.a.yaml", "'.a.yaml' starts with '.'"),
            ("other=x", "Unknown parameter: 'other'"),
        ] {
            let response =
                follow_events(State(state.clone()), RawQuery(Some(query.to_string()))).await;
            let (status, content_type, body) = parts(response).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{}", query);
            assert_eq!(content_type, "text/plain");
            assert_eq!(body, reason);
        }
    }

    /// What `GET /events` answers `query`.
    async fn follow(state: &AppState, query: &str) -> (StatusCode, String, String) {
        let response = follow_events(State(state.clone()), RawQuery(Some(query.to_string()))).await;
        let status = response.status();
        let content_type = response.headers().get(header::CONTENT_TYPE).unwrap();
        let content_type = content_type.to_str().unwrap().to_string();
        // A stream that was taken has no end to read to.
        if status == StatusCode::OK {
            return (status, content_type, String::new());
        }
        parts(response).await
    }

    /// `docs/design/contract-store.md`, "Links": the tree the store's own
    /// test has, asked through the handlers. No kind of link is there.
    #[tokio::test]
    #[cfg(unix)]
    async fn get_and_the_follow_query_follow_no_link() {
        use std::os::unix::fs::symlink;

        let dir = BaseDir::new("get-links");
        let outside = BaseDir::new("get-links-outside");
        std::fs::create_dir(dir.0.join("real")).unwrap();
        std::fs::write(dir.0.join("real/inside.yaml"), READABLE).unwrap();
        std::fs::write(dir.0.join("plain.yaml"), READABLE).unwrap();
        std::fs::write(outside.0.join("secret.yaml"), READABLE).unwrap();
        // To a file and to a directory inside the base directory, out of it,
        // one that loops and a broken one.
        symlink("plain.yaml", dir.0.join("linkfile.yaml")).unwrap();
        symlink("real", dir.0.join("linkdir")).unwrap();
        symlink(outside.0.join("secret.yaml"), dir.0.join("out.yaml")).unwrap();
        symlink(&outside.0, dir.0.join("outdir")).unwrap();
        symlink("..", dir.0.join("real/loop")).unwrap();
        symlink("nowhere.yaml", dir.0.join("broken.yaml")).unwrap();
        let state = state(&dir);

        assert_eq!(on_disk(&state), ["plain.yaml", "real/inside.yaml"]);

        let links = [
            ("linkfile.yaml", "linkfile.yaml"),
            ("linkdir", "linkdir"),
            ("linkdir/inside.yaml", "linkdir"),
            ("out.yaml", "out.yaml"),
            ("outdir", "outdir"),
            ("outdir/secret.yaml", "outdir"),
            ("real/loop", "real/loop"),
            ("real/loop/plain.yaml", "real/loop"),
            ("real/loop/real/inside.yaml", "real/loop"),
            ("broken.yaml", "broken.yaml"),
        ];
        for (path, link) in links {
            assert_nothing_there(&state, path).await;

            // The follow query is refused, of a file and of a directory.
            let sentence = format!("'{}' is a link", link);
            let mut queries = vec![format!("dir={}", path)];
            if path.ends_with(".yaml") {
                queries.push(format!("file={}&dir=real", path));
            }
            for query in queries {
                let (status, content_type, body) = follow(&state, &query).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{}", query);
                assert_eq!(content_type, "text/plain");
                assert_eq!(body, sentence);
            }
        }

        // No listing shows one.
        assert_eq!(
            base_listing(&state).await,
            r#"[{"name":"plain.yaml","type":"contract"},{"name":"real","type":"directory"}]"#
        );
        let (status, _, body) = get_from(&state, "real", HeaderMap::new()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, r#"[{"name":"inside.yaml","type":"contract"}]"#);

        // What is really there is served, and followed. So is a path with
        // nothing there, or with a file on the way: it is not watched.
        let (status, _, body) = get_from(&state, "real/inside.yaml", HeaderMap::new()).await;
        assert_eq!(status, StatusCode::OK, "{}", body);
        for query in ["file=real/inside.yaml&dir=real", "dir=nope", "file=plain.yaml/x.yaml"] {
            let (status, content_type, _) = follow(&state, query).await;
            assert_eq!(status, StatusCode::OK, "{}", query);
            assert_eq!(content_type, "text/event-stream");
        }
    }

    /// `docs/design/contract-store.md`, "Refusals": the disk failing is a
    /// refusal of the follow query too.
    #[tokio::test]
    #[cfg(unix)]
    async fn the_follow_query_answers_500_when_the_disk_fails() {
        let dir = BaseDir::new("follow-disk");
        std::fs::create_dir_all(dir.0.join("closed/sub")).unwrap();
        std::fs::write(dir.0.join("closed/sub/a.yaml"), READABLE).unwrap();
        std::fs::write(dir.0.join("b.yaml"), READABLE).unwrap();
        let state = state(&dir);
        let Some(_closed) = Closed::new(dir.0.join("closed")) else {
            return;
        };

        for query in [
            "dir=closed/sub",
            "file=closed/sub/a.yaml",
            "file=b.yaml&dir=closed/sub",
        ] {
            let (status, content_type, body) = follow(&state, query).await;
            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{}: {}", query, body);
            assert_eq!(content_type, "text/plain");
            assert!(body.starts_with("Failed to look at 'closed/sub': "), "{}", body);
            // Where the base directory is stays the server's own.
            for base in [dir.0.clone(), dir.0.canonicalize().unwrap()] {
                assert!(!body.contains(base.to_str().unwrap()), "{}", body);
            }
            assert!(state.watcher.watched().is_empty(), "{}", query);
        }
    }

    #[test]
    fn a_refusal_has_one_status_for_each_way_in() {
        let refusals = [
            Refused::NotAPath(NotAPath::Hidden(".git".to_string())),
            Refused::Link("in.yaml".to_string()),
            Refused::NotADirectory("a.yaml".to_string()),
        ];
        for refused in &refusals {
            assert_eq!(refused_status(refused, Way::Put), StatusCode::BAD_REQUEST);
            assert_eq!(refused_status(refused, Way::Get), StatusCode::NOT_FOUND);
        }
        // The follow query is refused for a name and for a link. A file on
        // the way it takes, and watches nothing.
        for refused in &refusals[..2] {
            assert_eq!(refused_status(refused, Way::Follow), StatusCode::BAD_REQUEST);
        }
        let disk = Refused::Disk(anyhow::anyhow!("disk full"));
        for way in [Way::Put, Way::Follow, Way::Get] {
            assert_eq!(refused_status(&disk, way), StatusCode::INTERNAL_SERVER_ERROR);
        }
    }

    #[test]
    fn the_two_refusals_about_case_have_one_status_for_each_way_in() {
        let refusals = [
            Refused::NotAPath(NotAPath::Capital("Sub/a.yaml".to_string())),
            Refused::Spelling {
                asked: "sub/a.yaml".to_string(),
                on_disk: Some("Sub/a.yaml".to_string()),
            },
            Refused::Spelling {
                asked: "sub/a.yaml".to_string(),
                on_disk: None,
            },
        ];
        for refused in &refusals {
            assert_eq!(refused_status(refused, Way::Put), StatusCode::BAD_REQUEST);
            assert_eq!(
                refused_status(refused, Way::Follow),
                StatusCode::BAD_REQUEST
            );
            assert_eq!(refused_status(refused, Way::Get), StatusCode::NOT_FOUND);
        }
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn put_refuses_to_write_through_a_link() {
        use std::os::unix::fs::symlink;

        let dir = BaseDir::new("links");
        let outside = BaseDir::new("links-outside");
        let state = state(&dir);
        std::fs::create_dir(dir.0.join("real")).unwrap();
        std::fs::write(dir.0.join("real/in.yaml"), "inside").unwrap();
        std::fs::write(outside.0.join("out.yaml"), "outside").unwrap();
        symlink("real/in.yaml", dir.0.join("in.yaml")).unwrap();
        symlink("in.yaml", dir.0.join("real/again.yaml")).unwrap();
        symlink(outside.0.join("out.yaml"), dir.0.join("out.yaml")).unwrap();
        symlink("nowhere.yaml", dir.0.join("dangling.yaml")).unwrap();
        symlink("real", dir.0.join("linked")).unwrap();
        symlink(&outside.0, dir.0.join("away")).unwrap();

        for (path, link) in [
            ("in.yaml", "in.yaml"),
            ("real/again.yaml", "real/again.yaml"),
            ("out.yaml", "out.yaml"),
            ("dangling.yaml", "dangling.yaml"),
            ("linked/in.yaml", "linked"),
            ("linked/new/b.yaml", "linked"),
            ("away/new/b.yaml", "away"),
        ] {
            assert_refused(&state, path, &format!("'{}' is a link", link)).await;
        }

        let read = |path: std::path::PathBuf| std::fs::read_to_string(path).unwrap();
        assert_eq!(read(dir.0.join("real/in.yaml")), "inside");
        assert_eq!(read(outside.0.join("out.yaml")), "outside");
        assert!(!dir.0.join("nowhere.yaml").exists());
        assert!(!dir.0.join("real/new").exists());
        assert!(!outside.0.join("new").exists());
    }

    #[tokio::test]
    async fn put_refuses_a_file_on_the_way() {
        let dir = BaseDir::new("file-on-the-way");
        let state = state(&dir);
        std::fs::write(dir.0.join("a.yaml"), "kept").unwrap();
        assert_refused(&state, "a.yaml/new/b.yaml", "'a.yaml' is not a directory").await;
        assert_eq!(
            std::fs::read_to_string(dir.0.join("a.yaml")).unwrap(),
            "kept"
        );
    }

    #[tokio::test]
    async fn put_saves_every_allowed_kind_of_name_in_new_directories_too() {
        let dir = BaseDir::new("allowed");
        let state = state(&dir);
        let names = [
            "Az-09_.b.yaml",
            "a..yml",
            "new.dir/Deep_er/a.yaml",
            "new.dir/b.yml",
        ];
        for path in names {
            let (status, _, body) = put_to(&state, path, HeaderMap::new(), READABLE).await;
            assert_eq!(status, StatusCode::OK, "{}: {}", path, body);
            assert_eq!(std::fs::read(dir.0.join(path)).unwrap(), READABLE);
            // And is served under the same name.
            let (status, _, body) = get_from(&state, path, HeaderMap::new()).await;
            assert_eq!(status, StatusCode::OK, "{}: {}", path, body);
            assert_eq!(body.as_bytes(), READABLE);
        }
        assert_eq!(on_disk(&state), names);
    }

    #[tokio::test]
    async fn put_answers_500_when_the_disk_fails() {
        let dir = BaseDir::new("disk");
        let state = state(&dir);
        std::fs::create_dir(dir.0.join("a.yaml")).unwrap();
        let (status, _, body) =
            put_to(&state, "a.yaml", accept("application/json"), READABLE).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        let error = value["error"].as_str().unwrap();
        assert!(error.starts_with("Failed to save contract: "), "{}", error);
        assert!(value.get("problems").is_none(), "{}", body);
        assert!(on_disk(&state).is_empty());
    }
}
