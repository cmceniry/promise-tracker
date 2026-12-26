use gloo_net::http::Request;
use promise_tracker::contract_path::NameMode;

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

/// Ask the server which name mode it is in (`GET /store`). An answer that
/// names neither mode is an error: no mode was heard.
pub async fn fetch_name_mode() -> Result<NameMode, String> {
    let url = format!("{}/store", get_api_base_url());
    match Request::get(&url)
        .header("Accept", "application/json")
        .send()
        .await
    {
        Ok(response) if response.ok() => match response.text().await {
            Ok(body) => name_mode_in(&body),
            Err(e) => Err(format!("Failed to read response: {}", e)),
        },
        Ok(response) => Err(format!(
            "Failed to ask the name mode: {} {}",
            response.status(),
            response.status_text()
        )),
        Err(e) => Err(format!("Network error: {}", e)),
    }
}

/// The name mode an answer of `GET /store` names: `{"names":"lowercase"}` or
/// `{"names":"as-written"}`. The object may say more. Anything else is no
/// mode, and the error says what came.
fn name_mode_in(body: &str) -> Result<NameMode, String> {
    let names = match serde_json::from_str(body) {
        Ok(serde_json::Value::Object(object)) => match object.get("names") {
            Some(serde_json::Value::String(names)) => NameMode::parse(names),
            _ => None,
        },
        _ => None,
    };
    names.ok_or_else(|| format!("The server's answer names no name mode: {}", body.trim()))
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
    fn the_store_answer_names_one_of_the_two_modes_and_anything_else_is_none() {
        assert_eq!(
            name_mode_in(r#"{"names":"lowercase"}"#),
            Ok(NameMode::Lowercase)
        );
        assert_eq!(
            name_mode_in(r#"{"names":"as-written"}"#),
            Ok(NameMode::AsWritten)
        );
        // The object leaves room for more about the store.
        assert_eq!(
            name_mode_in("{\"links\": false, \"names\": \"as-written\"}\n"),
            Ok(NameMode::AsWritten)
        );
        for body in [
            "",
            "lowercase",
            r#""lowercase""#,
            r#"{"names":"Lowercase"}"#,
            r#"{"names":"uppercase"}"#,
            r#"{"names":true}"#,
            r#"{"name":"lowercase"}"#,
            r#"["lowercase"]"#,
            "<!DOCTYPE html><html></html>",
        ] {
            assert_eq!(
                name_mode_in(body),
                Err(format!("The server's answer names no name mode: {}", body)),
                "{body:?}"
            );
        }
    }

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
