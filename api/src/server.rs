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
use promise_tracker::contract_path::{ContractPath, DirPath, NameMode};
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
    /// store writes, and every `GET` under `/contracts` shares it while the
    /// store reads or lists, the base directory's listing included. So a
    /// `GET` is never given text a `PUT` to this server has half written,
    /// two `PUT`s do not write at once, and a `PUT` waits for the reads and
    /// the listings in flight.
    ///
    /// It is between this server's own requests and nothing else: another
    /// program that writes a file (an editor, `git checkout`) is not held
    /// back by it. Nothing but `GET` and `PUT` takes it: not the watcher,
    /// not the start.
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
/// (`docs/design/contract-store.md`, "Refusals"). A failure of the disk is
/// the server's fault on every way in. Any other refusal is the request's,
/// but that `GET` answers it as a path with nothing there.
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

/// What `GET` answers for a `path` that is refused. A failure of the disk is
/// the store's sentence alone, which names the path from the base directory
/// and never where that is. The two reasons about case say why (the store
/// says which they are). Every other one has the same sentence as for
/// nothing there, so the server does not describe what it passes by.
fn get_refused(wants_html: bool, path: &str, refused: &Refused) -> Response {
    let message = match refused {
        Refused::Disk(_) => refused.to_string(),
        _ if refused.is_about_case() => format!("Contract not found: {}", refused),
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

/// Where the directory `path` is listed, and where each directory on the way
/// down to it is, with its name: `/contracts`, then one segment more for
/// each. The segments are the parsed path's own.
fn links_down(path: &DirPath) -> Vec<(String, &str)> {
    let mut href = String::from("/contracts");
    let mut links = Vec::new();
    for name in path.segments() {
        href.push('/');
        href.push_str(name);
        links.push((href.clone(), name));
    }
    links
}

/// Render directory listing as HTML
fn render_directory_html(entries: &[DirectoryEntry], path: &DirPath) -> String {
    let links = links_down(path);
    let path_display = if path.is_root() {
        "/contracts"
    } else {
        path.as_str()
    };
    // Where this directory is listed, and the one above it.
    let (here, above) = match links.as_slice() {
        [] => ("/contracts", None),
        [(here, _)] => (here.as_str(), Some("/contracts")),
        [.., (above, _), (here, _)] => (here.as_str(), Some(above.as_str())),
    };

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
    if let Some(above) = above {
        html.push_str("<li class=\"parent\"><a href=\"");
        html.push_str(above);
        html.push_str("\">..</a></li>\n");
    }

    // Add directory entries
    for entry in entries {
        let entry_name = &entry.name;
        let entry_url = format!("{}/{}", here, entry_name);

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

/// Render contract content as HTML. `path` is where the contract is.
fn render_contract_html(path: &DirPath, content: &str) -> String {
    let mut html = String::from("<!DOCTYPE html>\n<html>\n<head>\n");
    html.push_str("<meta charset=\"utf-8\">\n");
    html.push_str("<title>Contract - ");
    html.push_str(&html_escape(path.as_str()));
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

    // Breadcrumb navigation: a link to each directory on the way down, and
    // then the contract's own name.
    html.push_str("<a href=\"/contracts\">/contracts</a>");
    let links = links_down(path);
    for (at, (href, name)) in links.iter().enumerate() {
        html.push_str(" / ");
        if at + 1 == links.len() {
            html.push_str(&html_escape(name));
        } else {
            html.push_str("<a href=\"");
            html.push_str(href);
            html.push_str("\">");
            html.push_str(&html_escape(name));
            html.push_str("</a>");
        }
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

/// GET /contracts - What the base directory holds: the empty path.
async fn get_base_directory(State(state): State<AppState>, headers: HeaderMap) -> Response {
    get_path(&state, "", &headers).await
}

/// GET /contracts/{contract_id} - Get a specific contract or list directory.
/// The path arrives decoded once, by the `Path` extractor.
async fn get_contract(
    State(state): State<AppState>,
    Path(contract_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    get_path(&state, &contract_id, &headers).await
}

/// What `GET` answers for `asked`, a path from the base directory: the one
/// function under both `GET` routes. The empty path is the base directory.
///
/// The path is asked the name rule as a directory path: the name alone
/// cannot say whether it is a directory or a contract. The store is then
/// asked once what the path holds (`Store::get`): it reaches the path on
/// disk, reading the listing of each directory on the way once, and gives
/// the listing or the text, or why it is refused. It gives text only at a
/// contract path. That one question is all: every `GET` looks at the disk,
/// so a contract made at any time is served, and nothing is remembered of
/// it. The lock for a contract's text is shared while the store is asked.
///
/// No status is written here but for what is found. Nothing there is the
/// plain not-found, and a refusal has the status `refused_status` gives it
/// and the sentence `get_refused` does.
async fn get_path(state: &AppState, asked: &str, headers: &HeaderMap) -> Response {
    let wants_html = prefers_html(headers);

    let path = match DirPath::parse(asked, state.names) {
        Ok(path) => path,
        Err(reason) => return get_refused(wants_html, asked, &reason.into()),
    };
    let found = {
        let _reading = state.contract_text.read().await;
        state.store.get(&path)
    };
    let (content_type, body) = match found {
        Ok(Found::Directory(entries)) if wants_html => (
            "text/html; charset=utf-8",
            render_directory_html(&entries, &path),
        ),
        Ok(Found::Directory(entries)) => {
            ("application/json", serde_json::to_string(&entries).unwrap())
        }
        Ok(Found::Contract(content)) if wants_html => (
            "text/html; charset=utf-8",
            render_contract_html(&path, &content),
        ),
        Ok(Found::Contract(content)) => ("application/x-yaml", content),
        Ok(Found::Nothing) => return get_nothing_there(wants_html, asked),
        Err(refused) => return get_refused(wants_html, asked, &refused),
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(body))
        .unwrap()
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
                Err(reason) => return put_refused(form, &reason.into()),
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
    }

    const READABLE: &[u8] = b"kind: Agent\nname: a\n";

    /// `PUT` of text that reads, to `path`, answers `status` and `sentence`,
    /// in each of its three forms.
    async fn assert_put_says(state: &AppState, path: &str, status: StatusCode, sentence: &str) {
        let (said, content_type, body) = put_to(state, path, HeaderMap::new(), READABLE).await;
        assert_eq!(said, status, "{}: {}", path, body);
        assert_eq!(content_type, "text/plain");
        assert_eq!(body, sentence);

        let (said, content_type, body) =
            put_to(state, path, accept("application/json"), READABLE).await;
        assert_eq!(said, status, "{}: {}", path, body);
        assert_eq!(content_type, "application/json");
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(value, serde_json::json!({ "error": sentence }));

        let (said, content_type, body) = put_to(state, path, accept("text/html"), READABLE).await;
        assert_eq!(said, status, "{}: {}", path, body);
        assert_eq!(content_type, "text/html; charset=utf-8");
        assert_eq!(body, render_error_html(status, sentence));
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

    /// `GET` of `path` answers `status` and `sentence`, in both of its forms:
    /// as plain text, which one that asks for JSON is given too, and as HTML.
    async fn assert_get_says(state: &AppState, path: &str, status: StatusCode, sentence: &str) {
        for accepts in [HeaderMap::new(), accept("application/json")] {
            let (said, content_type, body) = get_from(state, path, accepts).await;
            assert_eq!(said, status, "{}: {}", path, body);
            assert_eq!(content_type, "text/plain");
            assert_eq!(body, sentence);
        }
        let (said, content_type, body) = get_from(state, path, accept("text/html")).await;
        assert_eq!(said, status, "{}: {}", path, body);
        assert_eq!(content_type, "text/html; charset=utf-8");
        assert_eq!(body, render_error_html(status, sentence));
    }

    /// `GET` answers that nothing is at `path`: the plain not-found, which
    /// says no more than the path asked for.
    async fn assert_nothing_there(state: &AppState, path: &str) {
        let sentence = format!("Contract not found: {}", path);
        assert_get_says(state, path, StatusCode::NOT_FOUND, &sentence).await;
    }

    /// The follow query is not taken: it answers `status` and `reason` alone,
    /// as plain text, and no watch is taken.
    async fn assert_not_followed(state: &AppState, query: &str, status: StatusCode, reason: &str) {
        let (said, content_type, body) = follow(state, query).await;
        assert_eq!(said, status, "{}: {}", query, body);
        assert_eq!(content_type, "text/plain");
        assert_eq!(body, reason);
        assert!(state.watcher.watched().is_empty(), "{}", query);
    }

    /// The follow query is taken, and `watched` directories are watched for
    /// it while it is held.
    async fn assert_followed(state: &AppState, query: &str, watched: usize) {
        let (said, content_type, body) = follow(state, query).await;
        assert_eq!(said, StatusCode::OK, "{}: {}", query, body);
        assert_eq!(content_type, "text/event-stream");
        let follow = FollowSet::from_query(query, state.names).unwrap();
        let held = state.watcher.subscribe(follow).await.expect("taken");
        assert_eq!(state.watcher.watched().len(), watched, "{}", query);
        drop(held);
    }

    /// The store's sentence for `path`, where the disk fails. It must not
    /// say where the base directory is, as given or resolved (`bases`).
    fn disk_sentence(state: &AppState, path: &str, bases: &[std::path::PathBuf]) -> String {
        let asked = DirPath::parse(path, state.names).unwrap();
        let sentence = match state.store.get(&asked) {
            Err(refused @ Refused::Disk(_)) => refused.to_string(),
            other => panic!("{:?}: not a failure of the disk: {:?}", path, other),
        };
        for base in bases {
            assert!(!sentence.contains(base.to_str().unwrap()), "{}", sentence);
        }
        sentence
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

    /// What the table has for one way in: the status, and the sentence.
    type Cell = (StatusCode, String);

    /// What the follow query does with a row's path.
    enum Followed {
        /// It is refused, with the reason alone.
        Not(Cell),
        /// It is taken, with this many directories watched for it.
        Taken { watched: usize },
    }

    /// One row of the table: a path, the server it is asked of, and what
    /// each way in answers. `put` is `None` where the row is not for `PUT`.
    struct Row<'a> {
        reason: &'static str,
        state: &'a AppState,
        path: &'static str,
        put: Option<Cell>,
        follow: Followed,
        /// A directory path the same reason refuses, and what the follow
        /// query answers `dir=` of it. `None` where the reason is of a
        /// contract path alone, or the directory is taken.
        follow_dir: Option<(&'static str, Cell)>,
        get: Cell,
    }

    /// Every name under `dir`, from it, sorted: what is on disk, following
    /// no link. A directory that cannot be listed is named and not gone
    /// into.
    fn tree(dir: &std::path::Path) -> Vec<String> {
        fn names(root: &std::path::Path, dir: &std::path::Path, found: &mut Vec<String>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries {
                let path = entry.unwrap().path();
                found.push(path.strip_prefix(root).unwrap().display().to_string());
                if std::fs::symlink_metadata(&path).unwrap().is_dir() {
                    names(root, &path, found);
                }
            }
        }
        let mut found = Vec::new();
        names(dir, dir, &mut found);
        found.sort();
        found
    }

    /// Ask for a row's path on each way in. Whatever `PUT` answers, the file
    /// at the path is as it was, and nothing was made: the base directory
    /// holds the names it held.
    async fn assert_row(dir: &BaseDir, row: &Row<'_>) {
        let Row {
            reason,
            state,
            path,
            put,
            follow,
            follow_dir,
            get,
        } = row;
        println!("{}: {}", reason, path);

        let on_disk = || (std::fs::read(dir.0.join(path)).ok(), tree(&dir.0));
        let before = on_disk();
        if let Some((status, sentence)) = put {
            assert_put_says(state, path, *status, sentence).await;
        }
        assert_eq!(on_disk(), before, "{}: {}", reason, path);

        let query = format!("file={}", path);
        match follow {
            Followed::Not((status, reason)) => {
                assert_not_followed(state, &query, *status, reason).await
            }
            Followed::Taken { watched } => assert_followed(state, &query, *watched).await,
        }
        if let Some((directory, (status, reason))) = follow_dir {
            let query = format!("dir={}", directory);
            assert_not_followed(state, &query, *status, reason).await;
        }

        let (status, sentence) = get;
        assert_get_says(state, path, *status, sentence).await;
    }

    /// `docs/design/contract-store.md`, "Refusals": the table, with one path
    /// for each row, asked through `PUT`, the follow query and `GET`.
    ///
    /// The cases behind a row are the rule's (`contract_path.rs`) and the
    /// store's, and so is each reason, which is taken from them and not
    /// spelled out here. What this shows is the server's own: that each way
    /// in asks, and the status and the words it puts to the answer.
    #[tokio::test]
    async fn each_row_of_the_refusals_table_is_answered_on_each_way_in() {
        const KEPT: &str = "kept";
        let dir = BaseDir::new("refusals");
        // On disk, and not served: the rule refuses the first name, and the
        // second is hidden.
        let files = [
            "a b.yaml",
            ".git/a.yaml",
            "Sub/a.yaml",
            "real/in.yaml",
            "a.yaml",
            "xo/a.yaml",
        ];
        for file in files {
            let target = dir.0.join(file);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(target, KEPT).unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink("real", dir.0.join("linked")).unwrap();
        let as_written = state(&dir);
        let lowercase = state_in(&dir, NameMode::Lowercase);

        let rule = |path: &str, mode: NameMode| {
            let reason = ContractPath::parse(path, mode).unwrap_err();
            reason.to_string()
        };
        // A directory the same reason refuses, for `dir=`, with the rule's
        // sentence for it.
        let dir_rule = |path: &'static str, mode: NameMode| {
            let reason = DirPath::parse(path, mode).unwrap_err();
            Some((path, (StatusCode::BAD_REQUEST, reason.to_string())))
        };
        let dir_refused = |path: &'static str, refused: Refused| {
            Some((path, (StatusCode::BAD_REQUEST, refused.to_string())))
        };
        let cannot_save = |why: &str| {
            let sentence = format!("Cannot save contract: {}", why);
            Some((StatusCode::BAD_REQUEST, sentence))
        };
        let not_followed = |why: &str| Followed::Not((StatusCode::BAD_REQUEST, why.to_string()));
        let not_found = |what: &str| {
            let sentence = format!("Contract not found: {}", what);
            (StatusCode::NOT_FOUND, sentence)
        };

        let mut rows = Vec::new();

        // On disk, and in a directory that is not: `PUT` makes no directory
        // on the way to a name it refuses.
        for path in ["a b.yaml", "new/a b.yaml"] {
            let why = rule(path, NameMode::AsWritten);
            rows.push(Row {
                reason: "not a contract name",
                state: &as_written,
                path,
                put: cannot_save(&why),
                follow: not_followed(&why),
                follow_dir: None,
                get: not_found(path),
            });
        }

        // `GET` answers as for a path with nothing there: the last row.
        let path = ".git/a.yaml";
        let why = rule(path, NameMode::AsWritten);
        rows.push(Row {
            reason: "a hidden name",
            state: &as_written,
            path,
            put: cannot_save(&why),
            follow: not_followed(&why),
            follow_dir: dir_rule(".git", NameMode::AsWritten),
            get: not_found(path),
        });

        // The two about case: `GET` says why.
        let path = "Sub/a.yaml";
        let why = rule(path, NameMode::Lowercase);
        rows.push(Row {
            reason: "a capital, in lowercase mode",
            state: &lowercase,
            path,
            put: cannot_save(&why),
            follow: not_followed(&why),
            follow_dir: dir_rule("Sub", NameMode::Lowercase),
            get: not_found(&why),
        });

        if tells_case_apart(&dir.0) {
            println!("this file system tells case apart: no other spelling answers");
        } else {
            let path = "sub/a.yaml";
            let spelled = |asked: &str, on_disk: &str| Refused::Spelling {
                asked: asked.to_string(),
                on_disk: Some(on_disk.to_string()),
            };
            let why = spelled(path, "Sub/a.yaml").to_string();
            rows.push(Row {
                reason: "another spelling of the name is on disk",
                state: &as_written,
                path,
                put: cannot_save(&why),
                follow: not_followed(&why),
                follow_dir: dir_refused("sub", spelled("sub", "Sub")),
                get: not_found(&why),
            });
        }

        #[cfg(unix)]
        {
            let path = "linked/in.yaml";
            let why = Refused::Link("linked".to_string()).to_string();
            rows.push(Row {
                reason: "a link is in the way",
                state: &as_written,
                path,
                put: cannot_save(&why),
                follow: not_followed(&why),
                follow_dir: dir_refused("linked", Refused::Link("linked".to_string())),
                get: not_found(path),
            });
        }

        // The follow query takes these two. For the first nothing is
        // watched: no directory is at `a.yaml`. For the second the base
        // directory is, for the file that may come.
        let path = "a.yaml/b.yaml";
        let why = Refused::NotADirectory("a.yaml".to_string()).to_string();
        rows.push(Row {
            reason: "a file is in the way",
            state: &as_written,
            path,
            put: cannot_save(&why),
            follow: Followed::Taken { watched: 0 },
            follow_dir: None,
            get: not_found(path),
        });

        let path = "nope.yaml";
        rows.push(Row {
            reason: "nothing there",
            state: &as_written,
            path,
            put: None,
            follow: Followed::Taken { watched: 1 },
            follow_dir: None,
            get: not_found(path),
        });

        for row in &rows {
            assert_row(&dir, row).await;
        }

        // The hidden directory itself, which is on disk with a file in it:
        // `GET` answers word for word as for a path with nothing there.
        assert_nothing_there(&as_written, ".git").await;
        assert_nothing_there(&as_written, "nope").await;

        // The disk failed: a directory that may be gone into and not listed,
        // so the store cannot say how a name in it is spelled. The store's
        // sentence, alone but for `PUT`'s own words before it.
        #[cfg(unix)]
        if let Some(_closed) = Closed::to(dir.0.join("xo"), 0o333) {
            let path = "xo/a.yaml";
            let bases = [dir.0.clone(), dir.0.canonicalize().unwrap()];
            let why = disk_sentence(&as_written, path, &bases);
            let failed = (StatusCode::INTERNAL_SERVER_ERROR, why.clone());
            let row = Row {
                reason: "the disk failed",
                state: &as_written,
                path,
                put: Some((failed.0, format!("Failed to save contract: {}", why))),
                follow: Followed::Not(failed.clone()),
                follow_dir: None,
                get: failed,
            };
            assert_row(&dir, &row).await;
        }

        // What is on disk under a name of these rows is not listed either:
        // the name the rule refuses, the hidden directory, the link, and in
        // lowercase mode the directory with a capital.
        assert_eq!(
            base_listing(&as_written).await,
            concat!(
                r#"[{"name":"Sub","type":"directory"},{"name":"a.yaml","type":"contract"},"#,
                r#"{"name":"real","type":"directory"},{"name":"xo","type":"directory"}]"#
            )
        );
        assert_eq!(
            base_listing(&lowercase).await,
            concat!(
                r#"[{"name":"a.yaml","type":"contract"},"#,
                r#"{"name":"real","type":"directory"},{"name":"xo","type":"directory"}]"#
            )
        );

        // Nothing was written, made or watched.
        for file in files {
            assert_eq!(std::fs::read_to_string(dir.0.join(file)).unwrap(), KEPT);
        }
        assert!(!dir.0.join("nope.yaml").exists());
        assert!(as_written.watcher.watched().is_empty());
        assert!(lowercase.watcher.watched().is_empty());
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

    /// `docs/design/contract-store.md`, "Refusals": where the disk fails,
    /// `GET` answers `500` with the store's sentence alone, in both of its
    /// forms, and does not say where the base directory is. (It answered the
    /// plain `404` until its statuses followed the table.)
    #[tokio::test]
    async fn get_answers_500_with_the_stores_sentence_when_the_disk_fails() {
        let dir = BaseDir::new("get-disk");
        std::fs::write(dir.0.join("bad.yaml"), [0xff, 0xfe]).unwrap();
        std::fs::create_dir(dir.0.join("xo")).unwrap();
        std::fs::write(dir.0.join("xo/a.yaml"), READABLE).unwrap();
        let state = state(&dir);
        let bases = [dir.0.clone(), dir.0.canonicalize().unwrap()];
        let failed = StatusCode::INTERNAL_SERVER_ERROR;

        // A contract that is not text.
        let sentence = disk_sentence(&state, "bad.yaml", &bases);
        assert_get_says(&state, "bad.yaml", failed, &sentence).await;

        // A path in a directory that may be gone into and not listed.
        #[cfg(unix)]
        if let Some(_closed) = Closed::to(dir.0.join("xo"), 0o333) {
            let sentence = disk_sentence(&state, "xo/a.yaml", &bases);
            assert_get_says(&state, "xo/a.yaml", failed, &sentence).await;
        }

        // Beside them, what is there is served.
        let (status, _, body) = get_from(&state, "xo/a.yaml", HeaderMap::new()).await;
        assert_eq!(status, StatusCode::OK, "{}", body);
    }

    /// A base directory that is gone, or has a file or a link in its place,
    /// is a failure of the disk, which the store says: `500` for every path,
    /// from `GET`, `PUT` and the follow query. Nothing is read or written
    /// through the link, and once the directory is back it is served again,
    /// with no restart.
    #[tokio::test]
    async fn a_base_directory_that_is_gone_is_a_disk_failure_on_each_way_in() {
        use axum::http::Request;
        use tower::ServiceExt;

        async fn assert_all_gone(state: &AppState, bases: &[std::path::PathBuf]) {
            let gone = disk_sentence(state, "", bases);
            let failed = StatusCode::INTERNAL_SERVER_ERROR;

            // `GET` of each path, and `GET /contracts` through the router.
            for path in ["", "a.yaml", "sub", "sub/b.yaml", "no.yaml", "no/way.yaml"] {
                assert_get_says(state, path, failed, &gone).await;
            }
            let request = Request::builder().uri("/contracts");
            let request = request.body(Body::empty()).unwrap();
            let routed = parts(create_router(state.clone()).oneshot(request).await.unwrap()).await;
            assert_eq!(routed, (failed, "text/plain".to_string(), gone.clone()));

            for query in [
                "dir=",
                "file=a.yaml",
                "dir=sub",
                "file=sub/b.yaml",
                "file=no/way.yaml",
                "dir=sub&dir=",
            ] {
                assert_not_followed(state, query, failed, &gone).await;
            }

            // `PUT` has its own words before the sentence.
            for path in ["a.yaml", "sub/b.yaml", "no.yaml", "no/way.yaml"] {
                let (status, _, body) = put_to(state, path, HeaderMap::new(), READABLE).await;
                assert_eq!(status, failed, "{}: {}", path, body);
                assert_eq!(body, format!("Failed to save contract: {}", gone));
            }
        }
        async fn assert_serves(state: &AppState) {
            assert_eq!(on_disk(state), ["a.yaml", "sub/b.yaml"]);
            for path in ["a.yaml", "sub/b.yaml"] {
                let (status, _, body) = get_from(state, path, HeaderMap::new()).await;
                assert_eq!(status, StatusCode::OK, "{}: {}", path, body);
                assert_eq!(body, OLD);
            }
            let (status, _, body) = put_to(state, "a.yaml", HeaderMap::new(), OLD.as_bytes()).await;
            assert_eq!(status, StatusCode::OK, "{}", body);
            assert_followed(state, "file=sub/b.yaml&dir=sub", 1).await;
        }
        // Not what `PUT` is given, so a write through the link would show.
        const OLD: &str = "kind: Agent\nname: old\n";

        // The base directory is one inside `dir`, so that what takes its
        // place goes with `dir`.
        let dir = BaseDir::new("base-gone");
        let base = dir.0.join("base");
        let real = dir.0.join("real");
        std::fs::create_dir_all(base.join("sub")).unwrap();
        std::fs::write(base.join("a.yaml"), OLD).unwrap();
        std::fs::write(base.join("sub/b.yaml"), OLD).unwrap();
        let store = Store::open(&base, NameMode::AsWritten).unwrap();
        let state = AppState::new(store, false, String::new()).unwrap();
        let bases = [base.clone(), base.canonicalize().unwrap()];
        let away = || std::fs::rename(&base, &real).unwrap();
        let back = || std::fs::rename(&real, &base).unwrap();
        assert_serves(&state).await;

        away();
        assert_all_gone(&state, &bases).await;
        assert!(!base.exists(), "made again");
        back();
        assert_serves(&state).await;

        away();
        std::fs::write(&base, "a file").unwrap();
        assert_all_gone(&state, &bases).await;
        std::fs::remove_file(&base).unwrap();
        back();
        assert_serves(&state).await;

        #[cfg(unix)]
        {
            away();
            std::os::unix::fs::symlink("real", &base).unwrap();
            assert_all_gone(&state, &bases).await;
            assert_eq!(tree(&real), ["a.yaml", "sub", "sub/b.yaml"]);
            std::fs::remove_file(&base).unwrap();
            back();
            assert_serves(&state).await;
        }
    }

    /// Lowercase mode refuses a capital and nothing else the rule takes: a
    /// lowercase name is saved, served and followed in it.
    #[tokio::test]
    async fn in_lowercase_mode_a_lowercase_name_is_saved_served_and_followed() {
        let dir = BaseDir::new("lowercase-takes");
        let state = state_in(&dir, NameMode::Lowercase);
        let path = "sub/a-b_1.yaml";

        let (status, _, body) = put_to(&state, path, HeaderMap::new(), READABLE).await;
        assert_eq!(status, StatusCode::OK, "{}", body);
        assert_eq!(std::fs::read(dir.0.join(path)).unwrap(), READABLE);

        let (status, content_type, body) = get_from(&state, path, HeaderMap::new()).await;
        assert_eq!(status, StatusCode::OK, "{}", body);
        assert_eq!(content_type, "application/x-yaml");
        assert_eq!(body.as_bytes(), READABLE);

        // The file and its directory: one watch, on the directory.
        assert_followed(&state, "file=sub/a-b_1.yaml&dir=sub", 1).await;
    }

    /// `GET /contracts`, through the router, is the base directory's listing,
    /// as JSON and as HTML: the answer the one function under both `GET`
    /// routes gives for the empty path, which is how it is asked here. No
    /// request reaches that function with the empty path by the other route.
    #[tokio::test]
    async fn get_contracts_is_the_listing_the_one_function_gives_for_the_empty_path() {
        use axum::http::Request;
        use tower::ServiceExt;

        let dir = BaseDir::new("get-base");
        std::fs::create_dir(dir.0.join("sub")).unwrap();
        std::fs::write(dir.0.join("sub/a.yaml"), READABLE).unwrap();
        std::fs::write(dir.0.join("b.yaml"), READABLE).unwrap();
        let state = state(&dir);

        for (accepts, content_type) in [
            (None, "application/json"),
            (Some("application/json"), "application/json"),
            (Some("text/html"), "text/html; charset=utf-8"),
        ] {
            let mut request = Request::builder().uri("/contracts");
            if let Some(accepts) = accepts {
                request = request.header(header::ACCEPT, accepts);
            }
            let request = request.body(Body::empty()).unwrap();
            let routed = parts(create_router(state.clone()).oneshot(request).await.unwrap()).await;
            let headers = accepts.map(accept).unwrap_or_default();
            let direct = get_from(&state, "", headers).await;
            assert_eq!(routed, direct, "{:?}", accepts);
            assert_eq!(routed.0, StatusCode::OK, "{}", routed.2);
            assert_eq!(routed.1, content_type);
        }
        assert_eq!(
            base_listing(&state).await,
            r#"[{"name":"b.yaml","type":"contract"},{"name":"sub","type":"directory"}]"#
        );

        // A trailing `/` is no path of the store's. No route takes the empty
        // path after it, so it is not the listing: the fallback that serves
        // the page answers, and it has nothing under `/contracts`.
        let request = Request::builder().uri("/contracts/");
        let request = request.body(Body::empty()).unwrap();
        let response = create_router(state.clone()).oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(response.headers().get(header::CONTENT_TYPE).is_none());
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await;
        assert_eq!(body.unwrap().as_ref(), b"Not Found");
    }

    /// The HTML pages link each directory on the way down to the path, and
    /// what a directory holds, by the segments of the parsed path.
    #[tokio::test]
    async fn the_html_pages_link_the_directories_on_the_way_down() {
        let dir = BaseDir::new("get-html");
        std::fs::create_dir_all(dir.0.join("sub/deep")).unwrap();
        std::fs::write(dir.0.join("sub/deep/a.yaml"), READABLE).unwrap();
        let state = state(&dir);
        let page = |path: &'static str| {
            let state = state.clone();
            async move {
                let (status, content_type, body) =
                    get_from(&state, path, accept("text/html")).await;
                assert_eq!(status, StatusCode::OK, "{}: {}", path, body);
                assert_eq!(content_type, "text/html; charset=utf-8");
                body
            }
        };
        let up = |href: &str| format!(r#"<li class="parent"><a href="{}">..</a></li>"#, href);

        // The base directory has none above it.
        let base = page("").await;
        let shown = r#"<div class="path">/contracts</div>"#;
        assert!(base.contains(shown), "{}", base);
        assert!(base.contains(r#"<li class="dir"><a href="/contracts/sub">sub</a></li>"#));
        assert!(!base.contains(r#"<li class="parent">"#), "{}", base);

        let sub = page("sub").await;
        assert!(sub.contains(r#"<div class="path">sub</div>"#), "{}", sub);
        assert!(sub.contains(&up("/contracts")), "{}", sub);
        assert!(sub.contains(r#"<li class="dir"><a href="/contracts/sub/deep">deep</a></li>"#));

        let deep = page("sub/deep").await;
        let shown = r#"<div class="path">sub/deep</div>"#;
        assert!(deep.contains(shown), "{}", deep);
        assert!(deep.contains(&up("/contracts/sub")), "{}", deep);
        let file = r#"<li class="file"><a href="/contracts/sub/deep/a.yaml">a.yaml</a></li>"#;
        assert!(deep.contains(file), "{}", deep);

        // A contract: a link to each directory, then its own name.
        let contract = page("sub/deep/a.yaml").await;
        let crumbs = concat!(
            r#"<div class="path"><a href="/contracts">/contracts</a>"#,
            r#" / <a href="/contracts/sub">sub</a>"#,
            r#" / <a href="/contracts/sub/deep">deep</a> / a.yaml</div>"#
        );
        assert!(contract.contains(crumbs), "{}", contract);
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

    /// A key the follow query does not know is refused with the reason
    /// alone, as a path the rule refuses is (the table, above).
    #[tokio::test]
    async fn the_follow_query_refuses_a_parameter_it_does_not_know() {
        let dir = BaseDir::new("follow-query");
        let state = state(&dir);
        let reason = "Unknown parameter: 'other'";
        assert_not_followed(&state, "dir=&other=x", StatusCode::BAD_REQUEST, reason).await;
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

    /// The one place a refusal gets its status: each kind of refusal there
    /// is, on each way in. One the rule gives is got by asking the rule.
    #[test]
    fn a_refusal_has_one_status_for_each_way_in() {
        let rule = |path: &str, mode: NameMode| {
            let reason = ContractPath::parse(path, mode).unwrap_err();
            Refused::from(reason)
        };
        let spelled = |on_disk: Option<&str>| Refused::Spelling {
            asked: "sub/a.yaml".to_string(),
            on_disk: on_disk.map(str::to_string),
        };
        let refusals = [
            rule(".git/a.yaml", NameMode::AsWritten),
            rule("Sub/a.yaml", NameMode::Lowercase),
            spelled(Some("Sub/a.yaml")),
            spelled(None),
            Refused::Link("in.yaml".to_string()),
            Refused::NotADirectory("a.yaml".to_string()),
        ];
        for refused in &refusals {
            assert_eq!(refused_status(refused, Way::Put), StatusCode::BAD_REQUEST);
            assert_eq!(refused_status(refused, Way::Get), StatusCode::NOT_FOUND);
        }
        // The follow query is refused for all but the last: a file on the
        // way it takes, and watches nothing.
        for refused in &refusals[..5] {
            assert_eq!(
                refused_status(refused, Way::Follow),
                StatusCode::BAD_REQUEST
            );
        }
        let disk = Refused::Disk(anyhow::anyhow!("disk full"));
        for way in [Way::Put, Way::Follow, Way::Get] {
            assert_eq!(
                refused_status(&disk, way),
                StatusCode::INTERNAL_SERVER_ERROR
            );
        }
    }

    /// The names are the rule's (`contract_path.rs`). This one shows that a
    /// name the rule takes is saved, in directories that are new too, and is
    /// served under the same name.
    #[tokio::test]
    async fn put_saves_a_name_the_rule_takes_in_new_directories_too() {
        let dir = BaseDir::new("allowed");
        let state = state(&dir);
        let path = "new.dir/Deep_er/a.yaml";
        let (status, _, body) = put_to(&state, path, HeaderMap::new(), READABLE).await;
        assert_eq!(status, StatusCode::OK, "{}: {}", path, body);
        assert_eq!(std::fs::read(dir.0.join(path)).unwrap(), READABLE);
        let (status, _, body) = get_from(&state, path, HeaderMap::new()).await;
        assert_eq!(status, StatusCode::OK, "{}: {}", path, body);
        assert_eq!(body.as_bytes(), READABLE);
        assert_eq!(on_disk(&state), [path]);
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
