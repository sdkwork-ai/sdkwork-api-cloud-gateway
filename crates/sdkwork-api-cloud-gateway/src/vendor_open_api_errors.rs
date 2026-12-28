//! Vendor-compatible error presentation for Cloud Router's open-api prefixes.
//!
//! `API_SPEC.md` §4.5.2 lets a vendor-compatibility operation mirror the
//! upstream wire. `/anthropic/v1/messages` declares
//! `x-sdkwork-wire-protocol: external` with `anthropic-messages`, and the
//! OpenAI-compatible `/v1` surface declares the same exemption, so their
//! failures must use the vendor's own error schema:
//!
//! * Anthropic — `{"type":"error","error":{"type":"<type>","message":"..."}}`
//! * OpenAI — `{"error":{"message":"...","type":"<type>","param":null,"code":null}}`
//! * Google — `{"error":{"code":<http-status>,"message":"...","status":"<grpc>"}}`
//!
//! Without this layer the composed Web Framework pipeline normalized every
//! non-2xx answer to `application/problem+json`, including a provider refusal
//! that the vendor had already shaped. Anthropic and OpenAI SDK clients branch
//! on `error.type` (`rate_limit_error`, `overloaded_error`, ...) and surfaced
//! the gateway's `40002` envelope as an opaque failure instead. The gateway
//! access log still records the original problem envelope and the
//! `x-sdkwork-route-stage` / `x-sdkwork-route-reason` headers because this
//! layer runs after the dependency observer.
//!
//! Only a response that the pipeline actually normalized (`problem+json`) is
//! rewritten. A real vendor error body the dependency passed through is left
//! untouched, so a provider that ships a richer schema keeps it.

use axum::body::Body;
use axum::http::{header, HeaderName, HeaderValue, StatusCode};
use axum::response::Response;
use serde_json::{json, Value};

/// Largest problem body this layer will buffer to reshape.
///
/// A normalized gateway error body is far below this bound; anything larger is
/// forwarded unchanged rather than read into memory.
const MAX_PROBLEM_BODY_BYTES: usize = 64 * 1024;

/// Vendor wire whose error schema the path publishes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum VendorErrorProtocol {
    /// Anthropic Messages (`/anthropic/v1/...`).
    AnthropicMessages,
    /// OpenAI `/v1/...` (chat completions, responses, models, files, ...).
    OpenAiV1,
    /// Google Generative Language (`/v1beta/...`, legacy `/google/v1beta/...`).
    GoogleGenerativeAi,
}

/// Resolves the vendor error protocol for a vendor-compatible open-api path.
///
/// Matching is segment-aware so `/v10/...` never matches `/v1`.
pub(crate) fn vendor_error_protocol(path: &str) -> Option<VendorErrorProtocol> {
    if path_under(path, "/anthropic/v1") {
        return Some(VendorErrorProtocol::AnthropicMessages);
    }
    if path_under(path, "/v1beta") || path_under(path, "/google/v1beta") {
        return Some(VendorErrorProtocol::GoogleGenerativeAi);
    }
    if path_under(path, "/v1") {
        return Some(VendorErrorProtocol::OpenAiV1);
    }
    None
}

fn path_under(path: &str, prefix: &str) -> bool {
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Rewrites a normalized `problem+json` failure into the vendor's error wire.
///
/// Success responses, real vendor bodies (not `problem+json`), and oversized
/// bodies are forwarded untouched. The HTTP status is preserved because the
/// vendor schemas are keyed by it; only the representation changes.
pub(crate) async fn present(path: &str, response: &mut Response) {
    let Some(protocol) = vendor_error_protocol(path) else {
        return;
    };
    let status = response.status();
    if !status.is_client_error() && !status.is_server_error() {
        return;
    }
    if !is_problem_json(response) {
        return;
    }
    // Decide before polling: a body that cannot be proven to fit the budget
    // cannot be replayed once read, so leave it intact instead of truncating it.
    if !sdkwork_web_core::body_contract::may_buffer_whole(response.body(), MAX_PROBLEM_BODY_BYTES) {
        return;
    }

    let (parts, body) = std::mem::replace(response, Response::new(Body::empty())).into_parts();
    let bytes = match axum::body::to_bytes(body, MAX_PROBLEM_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(_) => {
            // Observation must not cost the caller its response: emit the
            // vendor shape with a generic message instead of an empty body.
            *response = build_response(
                protocol,
                status,
                "the upstream request failed",
                None,
                parts.headers,
            );
            return;
        }
    };
    let problem = serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
    let message = problem_message(&problem);
    let trace_id = problem
        .get("traceId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let headers = parts.headers;
    *response = build_response(protocol, status, &message, trace_id.as_deref(), headers);
}

fn is_problem_json(response: &Response) -> bool {
    response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            value
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .eq_ignore_ascii_case("application/problem+json")
        })
        .unwrap_or(false)
}

/// Client-safe placeholders the framework substitutes for internal failure
/// text. When one of them is the only `detail`, a present machine `reason`
/// names the actual cause and is more useful to a vendor-wire caller than the
/// generic placeholder.
const GENERIC_CLIENT_SAFE_DETAILS: &[&str] = &[
    "A required dependency is temporarily unavailable",
    "An internal error occurred",
];

/// The most specific human text the normalized envelope still carries.
///
/// `detail` is the provider's own sentence for a provider refusal (the
/// framework copies it from `x-sdkwork-route-reason`) and the caller-facing
/// explanation for a gateway-generated rejection; `reason` is the machine code.
/// Prefer a specific `detail`, then `reason`, then the generic `detail`, then
/// `title`.
fn problem_message(problem: &Value) -> String {
    let detail = problem
        .get("detail")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let reason = problem
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(detail) = detail.filter(|value| !GENERIC_CLIENT_SAFE_DETAILS.contains(value)) {
        return detail.to_owned();
    }
    if let Some(reason) = reason {
        return reason.to_owned();
    }
    if let Some(detail) = detail {
        return detail.to_owned();
    }
    problem
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("the upstream request failed")
        .to_owned()
}

fn build_response(
    protocol: VendorErrorProtocol,
    status: StatusCode,
    message: &str,
    trace_id: Option<&str>,
    mut headers: axum::http::HeaderMap,
) -> Response {
    for name in [
        header::CONTENT_TYPE,
        header::CONTENT_LENGTH,
        header::CONTENT_ENCODING,
    ] {
        headers.remove(name);
    }
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    if let Some(trace_id) = trace_id {
        attach_trace_headers(&mut headers, trace_id, protocol);
    }
    let mut body = vendor_error_body(protocol, status.as_u16(), message);
    if protocol == VendorErrorProtocol::AnthropicMessages {
        if let (Some(trace_id), Some(object)) = (trace_id, body.as_object_mut()) {
            // Anthropic carries the request correlation id both in the
            // `request-id` header and in the error body; synthesize the body
            // field as well so a caller reading only the body can quote it.
            object.insert("request_id".to_owned(), Value::String(trace_id.to_owned()));
        }
    }
    let encoded = serde_json::to_vec(&body).unwrap_or_else(|_| b"{}".to_vec());
    let mut response = Response::new(Body::from(encoded));
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    response
}

/// The vendor's request-correlation header, so a client can quote the failed
/// call even though the body no longer carries the SDKWork `traceId`.
fn attach_trace_headers(
    headers: &mut axum::http::HeaderMap,
    trace_id: &str,
    protocol: VendorErrorProtocol,
) {
    let Ok(value) = HeaderValue::from_str(trace_id) else {
        return;
    };
    if !headers.contains_key("x-request-id") {
        headers.insert(HeaderName::from_static("x-request-id"), value.clone());
    }
    if protocol == VendorErrorProtocol::AnthropicMessages && !headers.contains_key("request-id") {
        headers.insert(HeaderName::from_static("request-id"), value);
    }
}

fn vendor_error_body(protocol: VendorErrorProtocol, status: u16, message: &str) -> Value {
    match protocol {
        VendorErrorProtocol::AnthropicMessages => json!({
            "type": "error",
            "error": {
                "type": anthropic_error_type(status),
                "message": message,
            }
        }),
        VendorErrorProtocol::OpenAiV1 => json!({
            "error": {
                "message": message,
                "type": openai_error_type(status),
                "param": Value::Null,
                "code": Value::Null,
            }
        }),
        VendorErrorProtocol::GoogleGenerativeAi => json!({
            "error": {
                "code": status,
                "message": message,
                "status": google_error_status(status),
            }
        }),
    }
}

/// Anthropic error vocabulary keyed by HTTP status.
///
/// Kept in lockstep with `sdkwork-cloudrouter-edge-runtime::protocol_error`
/// (the mapping follows the official Messages API table): 400/422
/// `invalid_request_error`, 401 `authentication_error`, 402 `billing_error`,
/// 403 `permission_error`, 404 `not_found_error`, 408/504 `timeout_error`, 409
/// `conflict_error`, 413 `request_too_large`, 429 `rate_limit_error`, 503/529
/// `overloaded_error`, and `api_error` for other server faults.
fn anthropic_error_type(status: u16) -> &'static str {
    match status {
        400 | 422 => "invalid_request_error",
        401 => "authentication_error",
        402 => "billing_error",
        403 => "permission_error",
        404 => "not_found_error",
        408 | 504 => "timeout_error",
        409 => "conflict_error",
        413 => "request_too_large",
        429 => "rate_limit_error",
        503 | 529 => "overloaded_error",
        _ => "api_error",
    }
}

fn openai_error_type(status: u16) -> &'static str {
    match status {
        400 | 404 | 409 | 422 => "invalid_request_error",
        401 => "authentication_error",
        402 => "insufficient_quota",
        403 => "permission_error",
        429 => "rate_limit_error",
        500..=599 => "server_error",
        _ => "invalid_request_error",
    }
}

/// Google RPC status for the HTTP code, per the canonical error model.
fn google_error_status(status: u16) -> &'static str {
    match status {
        400 | 413 | 422 => "INVALID_ARGUMENT",
        401 => "UNAUTHENTICATED",
        402 => "FAILED_PRECONDITION",
        403 => "PERMISSION_DENIED",
        404 => "NOT_FOUND",
        408 | 504 => "DEADLINE_EXCEEDED",
        409 => "ABORTED",
        429 => "RESOURCE_EXHAUSTED",
        499 => "CANCELLED",
        500 => "INTERNAL",
        501 => "UNIMPLEMENTED",
        502 | 503 => "UNAVAILABLE",
        _ => "UNKNOWN",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Bytes;
    use axum::http::HeaderMap;

    /// Reads a response body for assertions without consuming the original.
    async fn response_json(response: Response) -> (StatusCode, HeaderMap, Bytes) {
        let status = response.status();
        let headers = response.headers().clone();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("response body");
        (status, headers, body)
    }

    fn problem_response(status: u16, detail: &str) -> Response {
        let body = json!({
            "type": "https://docs.sdkwork.com/problems/40002",
            "title": "Malformed request",
            "status": status,
            "detail": detail,
            "code": 40002,
            "traceId": "3f09ab08-b267-4d38-a367-255e8956221d",
            "failedStage": "provider_http_400",
            "reason": "unclassified_provider_rejection"
        });
        let mut response =
            Response::new(Body::from(serde_json::to_vec(&body).expect("problem body")));
        *response.status_mut() = StatusCode::from_u16(status).expect("status");
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json"),
        );
        response.headers_mut().insert(
            HeaderName::from_static("x-sdkwork-route-stage"),
            HeaderValue::from_static("provider_http_400"),
        );
        response
    }

    #[test]
    fn vendor_protocol_matching_is_segment_aware() {
        assert_eq!(
            Some(VendorErrorProtocol::AnthropicMessages),
            vendor_error_protocol("/anthropic/v1/messages")
        );
        assert_eq!(
            Some(VendorErrorProtocol::OpenAiV1),
            vendor_error_protocol("/v1/chat/completions")
        );
        assert_eq!(
            Some(VendorErrorProtocol::GoogleGenerativeAi),
            vendor_error_protocol("/v1beta/models/x:generateContent")
        );
        assert_eq!(
            Some(VendorErrorProtocol::GoogleGenerativeAi),
            vendor_error_protocol("/google/v1beta/models/x:generateContent")
        );
        assert_eq!(None, vendor_error_protocol("/v10/chat/completions"));
        assert_eq!(None, vendor_error_protocol("/app/v3/api/ai"));
        assert_eq!(None, vendor_error_protocol("/anthropic/v1beta"));
    }

    #[test]
    fn vendor_error_type_tables_match_the_protocol_contract() {
        for (status, expected) in [
            (400, "invalid_request_error"),
            (401, "authentication_error"),
            (402, "billing_error"),
            (403, "permission_error"),
            (404, "not_found_error"),
            (408, "timeout_error"),
            (409, "conflict_error"),
            (413, "request_too_large"),
            (429, "rate_limit_error"),
            (500, "api_error"),
            (503, "overloaded_error"),
            (504, "timeout_error"),
            (529, "overloaded_error"),
        ] {
            assert_eq!(
                expected,
                anthropic_error_type(status),
                "Anthropic status {status}"
            );
        }
        assert_eq!("insufficient_quota", openai_error_type(402));
        assert_eq!("server_error", openai_error_type(503));
        assert_eq!("UNAVAILABLE", google_error_status(503));
        assert_eq!("DEADLINE_EXCEEDED", google_error_status(504));
    }

    #[tokio::test]
    async fn anthropic_provider_refusal_keeps_the_official_error_wire() {
        let mut response = problem_response(
            400,
            "The `content[].thinking` in the thinking mode must be passed back to the API.",
        );
        present("/anthropic/v1/messages", &mut response).await;

        let (status, headers, bytes) = response_json(response).await;
        assert_eq!(StatusCode::BAD_REQUEST, status);
        assert_eq!(
            "application/json",
            headers
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .unwrap()
        );
        assert_eq!(
            "3f09ab08-b267-4d38-a367-255e8956221d",
            headers
                .get("request-id")
                .and_then(|value| value.to_str().ok())
                .unwrap()
        );
        assert_eq!(
            "provider_http_400",
            headers
                .get("x-sdkwork-route-stage")
                .and_then(|value| value.to_str().ok())
                .unwrap()
        );
        let body: Value = serde_json::from_slice(&bytes).expect("vendor error json");
        assert_eq!("error", body["type"]);
        assert_eq!("invalid_request_error", body["error"]["type"]);
        assert_eq!(
            "The `content[].thinking` in the thinking mode must be passed back to the API.",
            body["error"]["message"]
        );
        assert_eq!(
            "3f09ab08-b267-4d38-a367-255e8956221d",
            body["request_id"].as_str().expect("request_id")
        );
        assert!(body.get("code").is_none(), "SDKWork fields must not leak");
    }

    #[tokio::test]
    async fn openai_authentication_failure_keeps_the_official_error_wire() {
        let mut response = problem_response(401, "missing credentials");
        present("/v1/chat/completions", &mut response).await;

        let (status, headers, bytes) = response_json(response).await;
        assert_eq!(StatusCode::UNAUTHORIZED, status);
        assert_eq!(
            "application/json",
            headers
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .unwrap()
        );
        let body: Value = serde_json::from_slice(&bytes).expect("vendor error json");
        assert_eq!("authentication_error", body["error"]["type"]);
        assert_eq!("missing credentials", body["error"]["message"]);
        assert!(body["error"]["param"].is_null());
        assert!(body["error"]["code"].is_null());
    }

    #[tokio::test]
    async fn google_rate_limit_maps_to_resource_exhausted() {
        let mut response = problem_response(429, "too many requests");
        present(
            "/google/v1beta/models/gemini-2.5-pro:generateContent",
            &mut response,
        )
        .await;

        let (status, _, bytes) = response_json(response).await;
        assert_eq!(StatusCode::TOO_MANY_REQUESTS, status);
        let body: Value = serde_json::from_slice(&bytes).expect("vendor error json");
        assert_eq!(429, body["error"]["code"]);
        assert_eq!("RESOURCE_EXHAUSTED", body["error"]["status"]);
        assert_eq!("too many requests", body["error"]["message"]);
    }

    #[tokio::test]
    async fn success_and_non_problem_bodies_are_not_rewritten() {
        let mut success = Response::new(Body::from(r#"{"id":"msg_1"}"#));
        *success.status_mut() = StatusCode::OK;
        success.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        present("/anthropic/v1/messages", &mut success).await;
        let (status, _, bytes) = response_json(success).await;
        assert_eq!(StatusCode::OK, status);
        assert_eq!(br#"{"id":"msg_1"}"#.as_slice(), bytes.as_ref());

        // A real vendor error that the dependency passed through is richer than
        // this layer could reconstruct; it must survive untouched.
        let vendor_error =
            br#"{"error":{"type":"invalid_request_error","message":"vendor","param":"model"}}"#;
        let mut passthrough = Response::new(Body::from(vendor_error.to_vec()));
        *passthrough.status_mut() = StatusCode::BAD_REQUEST;
        passthrough.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        present("/v1/chat/completions", &mut passthrough).await;
        let (status, _, bytes) = response_json(passthrough).await;
        assert_eq!(StatusCode::BAD_REQUEST, status);
        assert_eq!(vendor_error.as_slice(), bytes.as_ref());

        // The Anthropic wire (and every other external protocol) must keep the
        // dependency's own error code/message the same way: a 503 account-pool
        // refusal already carries the actionable sentence.
        let anthropic_error = br#"{"type":"error","error":{"type":"overloaded_error","message":"organization login scope has 16 organization-scoped upstream account group(s) serving capability 'llm' for model 'deepseek/deepseek-flash', but none is selected as the default for this request"},"request_id":"vendor-req-1"}"#;
        let mut anthropic_passthrough = Response::new(Body::from(anthropic_error.to_vec()));
        *anthropic_passthrough.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
        anthropic_passthrough.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        present("/anthropic/v1/messages", &mut anthropic_passthrough).await;
        let (status, _, bytes) = response_json(anthropic_passthrough).await;
        assert_eq!(StatusCode::SERVICE_UNAVAILABLE, status);
        assert_eq!(anthropic_error.as_slice(), bytes.as_ref());
    }

    #[tokio::test]
    async fn generic_dependency_detail_falls_back_to_the_machine_reason() {
        let payload = json!({
            "type": "https://docs.sdkwork.com/problems/50301",
            "title": "Service unavailable",
            "status": 503,
            "detail": "A required dependency is temporarily unavailable",
            "code": 50301,
            "reason": "deploy-app-status-unavailable",
            "traceId": "c1d0e4e8-4a64-4f85-8715-2f2f6fe17b6f"
        });
        let mut response = Response::new(Body::from(
            serde_json::to_vec(&payload).expect("problem body"),
        ));
        *response.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json"),
        );
        present("/anthropic/v1/messages", &mut response).await;

        let (status, _, bytes) = response_json(response).await;
        assert_eq!(StatusCode::SERVICE_UNAVAILABLE, status);
        let body: Value = serde_json::from_slice(&bytes).expect("vendor error json");
        assert_eq!("overloaded_error", body["error"]["type"]);
        assert_eq!("deploy-app-status-unavailable", body["error"]["message"]);
    }

    #[tokio::test]
    async fn non_vendor_paths_are_untouched() {
        let mut response = problem_response(400, "bad request");
        present("/app/v3/api/ai/chat", &mut response).await;
        let (status, headers, _) = response_json(response).await;
        assert_eq!(StatusCode::BAD_REQUEST, status);
        assert_eq!(
            "application/problem+json",
            headers
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .unwrap()
        );
    }
}
