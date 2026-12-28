use axum::{
    body::{to_bytes, Body},
    http::{header, HeaderMap, HeaderName, HeaderValue, Request, StatusCode},
    response::Response,
};

const COMMENTS_RUNTIME_DEFAULT: &str = "http://127.0.0.1:3901";
const COMMENTS_PATH_PREFIXES: [&str; 2] = ["/app/v3/api/comments", "/app/v3/api/engagement"];

/// The comments runtime origin for one proxied request.
///
/// identity:service pure-proxy — this is a transparent reverse proxy: every
/// inbound header (including the caller's `Authorization` / `Access-Token`) is
/// copied onto the upstream request below, so the caller's identity reaches the
/// destination unchanged. The proxy itself must not mint or substitute one.
///
/// `APP_SDK_INTEGRATION_SPEC.md` §5.2.2: the comments app-api is another SDKWork
/// surface, so a healthy registry instance wins and the configured/loopback
/// value is only the degradation tier.
fn comments_runtime_base() -> String {
    let configured = std::env::var("SDKWORK_COMMENTS_RUNTIME_URL")
        .ok()
        .map(|value| value.trim().trim_end_matches('/').to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| COMMENTS_RUNTIME_DEFAULT.to_owned());
    sdkwork_utils_rust::service_base_url::registry_base_url_or("sdkwork-comments", &configured)
}

pub(crate) fn is_comments_path(path: &str) -> bool {
    COMMENTS_PATH_PREFIXES
        .iter()
        .any(|prefix| path == *prefix || path.starts_with(&format!("{prefix}/")))
}

pub(crate) async fn proxy_comments_request(request: Request<Body>) -> Response {
    let method = request.method().clone();
    let uri = request.uri().clone();
    let headers: HeaderMap = request.headers().clone();
    let instance = format!("{} {}", method.as_str(), uri.path());
    let body = match to_bytes(request.into_body(), 4 * 1024 * 1024).await {
        Ok(body) => body,
        Err(error) => {
            tracing::warn!(
                target: "sdkwork_api_cloud_gateway::comments_proxy",
                %method,
                path = uri.path(),
                %error,
                "comments request body could not be buffered"
            );
            return crate::runtime::problem_response_with_request_headers(
                StatusCode::PAYLOAD_TOO_LARGE,
                "comments_request_body_invalid",
                "request body could not be read for the comments proxy",
                &headers,
                instance.as_str(),
            );
        }
    };
    let target = format!("{}{uri}", comments_runtime_base());
    let client = reqwest::Client::new();
    let mut upstream = client.request(
        reqwest::Method::from_bytes(method.as_str().as_bytes()).unwrap_or(reqwest::Method::GET),
        &target,
    );
    for (name, value) in headers.iter() {
        if name == header::HOST || name == header::CONTENT_LENGTH {
            continue;
        }
        if let Ok(value) = value.to_str() {
            upstream = upstream.header(name.as_str(), value);
        }
    }
    if !body.is_empty() {
        upstream = upstream.body(body);
    }
    match upstream.send().await {
        Ok(response) => {
            let status = response.status();
            let response_headers = response.headers().clone();
            match response.bytes().await {
                Ok(bytes) => {
                    let mut out = Response::new(Body::from(bytes));
                    *out.status_mut() = status;
                    for (name, value) in response_headers.iter() {
                        if name == header::TRANSFER_ENCODING || name == header::CONTENT_LENGTH {
                            continue;
                        }
                        if let (Ok(name), Ok(value)) = (
                            HeaderName::from_bytes(name.as_str().as_bytes()),
                            HeaderValue::from_bytes(value.as_bytes()),
                        ) {
                            out.headers_mut().append(name, value);
                        }
                    }
                    out
                }
                Err(error) => {
                    tracing::error!(
                        target: "sdkwork_api_cloud_gateway::comments_proxy",
                        %method,
                        path = uri.path(),
                        upstream_status = status.as_u16(),
                        %error,
                        "comments runtime response body could not be read"
                    );
                    crate::runtime::problem_response_with_request_headers(
                        StatusCode::BAD_GATEWAY,
                        "comments_runtime_response_failed",
                        "comments runtime response could not be read",
                        &headers,
                        instance.as_str(),
                    )
                }
            }
        }
        Err(error) => {
            tracing::error!(
                target: "sdkwork_api_cloud_gateway::comments_proxy",
                %method,
                path = uri.path(),
                %error,
                "comments runtime request failed"
            );
            crate::runtime::problem_response_with_request_headers(
                StatusCode::BAD_GATEWAY,
                "comments_runtime_unavailable",
                "comments runtime is unavailable",
                &headers,
                instance.as_str(),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use serde_json::Value;

    #[tokio::test]
    async fn oversized_comments_body_returns_standard_problem_detail() {
        let request = Request::builder()
            .method("POST")
            .uri("/app/v3/api/comments")
            .header("x-request-id", "req-comments-body")
            .body(Body::from(vec![0_u8; 4 * 1024 * 1024 + 1]))
            .expect("request");

        let response = proxy_comments_request(request).await;

        assert_eq!(StatusCode::PAYLOAD_TOO_LARGE, response.status());
        assert_eq!(
            "application/problem+json",
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
        );
        let bytes = to_bytes(response.into_body(), 64 * 1024)
            .await
            .expect("problem body");
        let body: Value = serde_json::from_slice(&bytes).expect("problem json");
        assert_eq!(41301, body["code"].as_i64().unwrap_or_default());
        assert_eq!(
            "comments_request_body_invalid",
            body["reason"].as_str().unwrap_or_default()
        );
        assert!(body["traceId"]
            .as_str()
            .is_some_and(|value| !value.is_empty()));
    }
}
