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
use std::convert::Infallible;
use std::sync::Arc;
use tower_http::cors::CorsLayer;

use crate::static_files::serve_static_or_proxy;
use crate::storage::{DirectoryEntry, EntryType, SaveError, Storage};
use crate::validation::{validate_contract, ReportedProblem};
use crate::watch::{FollowSet, WatchManager};

/// Application state containing the storage
#[derive(Clone)]
pub struct AppState {
    storage: Arc<tokio::sync::RwLock<Storage>>,
    watcher: WatchManager,
    dev_mode: bool,
    dev_server_url: Arc<String>,
}

impl AppState {
    /// Must be called inside a Tokio runtime (the watcher spawns a task).
    pub fn new(storage: Storage, dev_mode: bool, dev_server_url: String) -> anyhow::Result<Self> {
        let base_dir = storage.base_dir().to_path_buf();
        let storage = Arc::new(tokio::sync::RwLock::new(storage));
        let watcher = WatchManager::new(storage.clone(), base_dir)?;
        Ok(Self {
            storage,
            watcher,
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
        .route("/contracts", get(list_contracts))
        .route(
            "/contracts/*contract_id",
            get(get_contract).put(put_contract),
        )
        .route("/events", get(follow_events))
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
async fn follow_events(State(state): State<AppState>, RawQuery(query): RawQuery) -> Response {
    let follow = match FollowSet::from_query(query.as_deref().unwrap_or("")) {
        Ok(follow) => follow,
        Err(msg) => {
            return Response::builder()
                .status(StatusCode::BAD_REQUEST)
                .header(header::CONTENT_TYPE, "text/plain")
                .body(Body::from(msg))
                .unwrap();
        }
    };

    // The subscription lives inside the stream, so the watches are released
    // when the client disconnects and axum drops the response body.
    let events = state.watcher.subscribe(follow).await.map(|batch| {
        let data = serde_json::to_string(&batch).unwrap_or_default();
        Ok::<_, Infallible>(Event::default().data(data))
    });

    Sse::new(events)
        .keep_alive(KeepAlive::default())
        .into_response()
}

/// GET /contracts - List contents of root directory (contracts and subdirectories)
async fn list_contracts(State(state): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    let storage = state.storage.read().await;
    let wants_html = prefers_html(&headers);

    match storage.list_directory(None) {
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
async fn get_contract(
    State(state): State<AppState>,
    Path(contract_id): Path<String>,
    headers: HeaderMap,
) -> impl IntoResponse {
    // URL decode the contract_id (axum Path doesn't decode automatically)
    let contract_id = urlencoding::decode(&contract_id)
        .map(|decoded| decoded.to_string())
        .unwrap_or(contract_id);

    // The path map follows the disk only while a watch covers the file, so a
    // contract created at any other time is listed but not yet in the map.
    let adoptable = {
        let storage = state.storage.read().await;
        !storage.knows_contract(&contract_id) && storage.is_scannable_contract(&contract_id)
    };
    if adoptable {
        state.storage.write().await.adopt_contract(&contract_id);
    }

    let storage = state.storage.read().await;
    let wants_html = prefers_html(&headers);

    // First, check if it's a directory
    if let Ok(entries) = storage.list_directory(Some(&contract_id)) {
        // It's a directory, return the listing
        if wants_html {
            let html = render_directory_html(&entries, Some(&contract_id));
            return Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                .body(Body::from(html))
                .unwrap();
        } else {
            return Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_string(&entries).unwrap()))
                .unwrap();
        }
    }

    // Otherwise, try to load it as a contract file
    match storage.load_contract(&contract_id) {
        Ok(content) => {
            if wants_html {
                let html = render_contract_html(&contract_id, &content);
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
        Err(e) => {
            let error_msg = format!("Contract not found: {}", e);
            if wants_html {
                let html = render_error_html(StatusCode::NOT_FOUND, &error_msg);
                Response::builder()
                    .status(StatusCode::NOT_FOUND)
                    .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                    .body(Body::from(html))
                    .unwrap()
            } else {
                Response::builder()
                    .status(StatusCode::NOT_FOUND)
                    .header(header::CONTENT_TYPE, "text/plain")
                    .body(Body::from(error_msg))
                    .unwrap()
            }
        }
    }
}

/// PUT /contracts/{contract_id} - Create or update a contract
async fn put_contract(
    State(state): State<AppState>,
    Path(contract_id): Path<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    // URL decode the contract_id (axum Path doesn't decode automatically)
    let contract_id = urlencoding::decode(&contract_id)
        .map(|decoded| decoded.to_string())
        .unwrap_or(contract_id);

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
            // Save the contract
            let mut storage = state.storage.write().await;
            match storage.save_contract(&contract_id, &content) {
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
                Err(SaveError::Refused(reason)) => {
                    let error_msg = format!("Cannot save contract: {}", reason);
                    put_error(form, StatusCode::BAD_REQUEST, error_msg, None)
                }
                Err(SaveError::Disk(e)) => {
                    let error_msg = format!("Failed to save contract: {}", e);
                    put_error(form, StatusCode::INTERNAL_SERVER_ERROR, error_msg, None)
                }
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
        AppState::new(Storage::new(&dir.0).unwrap(), false, String::new()).unwrap()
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

    /// `PUT` refuses `path` for `reason`, in all three forms, and the server
    /// knows no more contracts than before.
    async fn assert_refused(state: &AppState, path: &str, reason: &str) {
        let known = state.storage.read().await.list_contracts();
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

        assert_eq!(state.storage.read().await.list_contracts(), known);
    }

    #[tokio::test]
    async fn put_refuses_a_name_that_is_not_a_contract_path() {
        let dir = BaseDir::new("names");
        let state = state(&dir);
        for path in ["notes", "new/notes.txt", "a.YAML", "yaml"] {
            let reason = format!("'{}' does not end in .yaml or .yml", path);
            assert_refused(&state, path, &reason).await;
        }
        for path in ["new//b.yaml", "/b.yaml", "new/b.yaml/"] {
            let reason = format!("'{}' has an empty path segment", path);
            assert_refused(&state, path, &reason).await;
        }
        for (path, segment) in [
            (".yaml", ".yaml"),
            ("new/.b.yaml", ".b.yaml"),
            (".new/b.yaml", ".new"),
            ("new/./b.yaml", "."),
            ("new/../b.yaml", ".."),
        ] {
            let reason = format!("'{}' starts with '.'", segment);
            assert_refused(&state, path, &reason).await;
        }
        for (path, c) in [
            ("new/a b.yaml", ' '),
            ("n\u{e9}w/b.yaml", '\u{e9}'),
            ("new\\b.yaml", '\\'),
        ] {
            let reason = format!(
                "{:?} is not allowed in a contract path, only a-z, A-Z, 0-9, '-', '_' and '.'",
                c
            );
            assert_refused(&state, path, &reason).await;
        }
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 0);
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn put_refuses_to_write_through_a_link() {
        use std::os::unix::fs::symlink;

        let dir = BaseDir::new("links");
        let outside = BaseDir::new("links-outside");
        // Made after the scan, which would enter the links in the map.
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
        }
        assert_eq!(state.storage.read().await.list_contracts(), names);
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
        assert!(state.storage.read().await.list_contracts().is_empty());
    }
}
