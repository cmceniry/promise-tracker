use gloo_net::http::Request;

/// Get the API base URL
fn get_api_base_url() -> String {
    // In development via Trunk, we proxy through the dev server
    // In production, we're served from the same origin as the API
    String::new() // Empty string means same origin
}

/// Fetch contract content from the server API
pub async fn fetch_server_contract(contract_path: &str) -> Result<Option<String>, String> {
    if contract_path.trim().is_empty() {
        return Ok(None);
    }

    let base_url = get_api_base_url();
    // URL encode each path segment
    let encoded_path = contract_path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .map(|segment| {
            js_sys::encode_uri_component(segment)
                .as_string()
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join("/");

    let url = format!("{}/contracts/{}", base_url, encoded_path);

    match Request::get(&url)
        .header("Accept", "application/x-yaml")
        .send()
        .await
    {
        Ok(response) => {
            if response.status() == 404 {
                Ok(None) // Contract not found on server
            } else if response.ok() {
                match response.text().await {
                    Ok(text) => Ok(Some(text)),
                    Err(e) => Err(format!("Failed to read response: {}", e)),
                }
            } else {
                Err(format!(
                    "Failed to fetch contract: {} {}",
                    response.status(),
                    response.status_text()
                ))
            }
        }
        Err(e) => Err(format!("Network error: {}", e)),
    }
}

/// Push contract content to the server API
pub async fn push_contract_to_server(contract_path: &str, content: &str) -> Result<(), String> {
    let base_url = get_api_base_url();
    // URL encode each path segment
    let encoded_path = contract_path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .map(|segment| {
            js_sys::encode_uri_component(segment)
                .as_string()
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join("/");

    let url = format!("{}/contracts/{}", base_url, encoded_path);

    match Request::put(&url)
        .header("Content-Type", "application/x-yaml")
        .header("Accept", "application/json")
        .body(content)
        .map_err(|e| format!("Failed to create request: {}", e))?
        .send()
        .await
    {
        Ok(response) => {
            if response.ok() {
                Ok(())
            } else {
                let body = response.text().await.unwrap_or_default();
                Err(failed_push_text(
                    response.status(),
                    &response.status_text(),
                    &body,
                ))
            }
        }
        Err(e) => Err(format!("Network error: {}", e)),
    }
}

/// What a failed push says: the server's `error` from a JSON body, else the
/// body's text, else the status line.
fn failed_push_text(status: u16, status_text: &str, body: &str) -> String {
    if let Ok(serde_json::Value::Object(object)) = serde_json::from_str(body) {
        if let Some(serde_json::Value::String(error)) = object.get("error") {
            return error.clone();
        }
    }
    let text = body.trim();
    if !text.is_empty() {
        return text.to_string();
    }
    format!("Failed to push contract: {} {}", status, status_text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_json_body_gives_its_error() {
        let body = r#"{"error":"Validation error: YAML parsing error: bad at line 2 column 1","problems":[]}"#;
        assert_eq!(
            failed_push_text(400, "Bad Request", body),
            "Validation error: YAML parsing error: bad at line 2 column 1"
        );
    }

    #[test]
    fn a_plain_body_gives_its_text() {
        assert_eq!(
            failed_push_text(
                500,
                "Internal Server Error",
                "Failed to save contract: disk full\n"
            ),
            "Failed to save contract: disk full"
        );
    }

    #[test]
    fn an_empty_body_gives_the_status_line() {
        assert_eq!(
            failed_push_text(502, "Bad Gateway", "  \n"),
            "Failed to push contract: 502 Bad Gateway"
        );
        assert_eq!(
            failed_push_text(400, "Bad Request", ""),
            "Failed to push contract: 400 Bad Request"
        );
    }

    #[test]
    fn a_json_body_without_an_error_gives_its_text() {
        assert_eq!(
            failed_push_text(400, "Bad Request", r#"{"message":"nope"}"#),
            r#"{"message":"nope"}"#
        );
        assert_eq!(
            failed_push_text(400, "Bad Request", r#"{"error":3}"#),
            r#"{"error":3}"#
        );
    }
}
