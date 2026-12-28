//! Failure observability for embedded dependency surfaces.
//!
//! The gateway access log records the response status but not the failure
//! reason. When an embedded dependency rejects a request, the SDKWork
//! problem-details envelope carries the machine-readable cause (`code`,
//! `detail`, `operationId`, `i18nKey`, `failedStage`, `reason`), but nothing
//! logged it — forcing log archaeology through container stdout. This
//! middleware buffers failure response bodies (capped) and emits one
//! structured event with the parsed envelope so on-call triage starts from the
//! log line, not from guesswork.
//!
//! Both 5xx and 4xx are observed. A rejected upstream provider call answers
//! 4xx — `400 provider_http_400` for a request the vendor refused, `402` for an
//! admission refusal — and that is the class an operator most needs explained.
//! The middleware previously returned every non-5xx before reading it, which is
//! why a provider rejection left an access event with a status and no cause
//! anywhere in the log. Successful responses still pass through untouched and
//! unbuffered.

use axum::body::Body;
use axum::extract::Request;
use axum::middleware::Next;
use axum::response::Response;
use serde_json::Value;

const MAX_BUFFERED_ERROR_BODY_BYTES: usize = 16 * 1024;
const LOG_TARGET: &str = "sdkwork.api.cloud_gateway.dependency_error";

/// Upstream route headers the Cloud Router attaches to a rejected dependency
/// answer (`invocation_http::attach_route_failure_headers`).
const ROUTE_STAGE_HEADER: &str = "x-sdkwork-route-stage";
const ROUTE_REASON_HEADER: &str = "x-sdkwork-route-reason";

/// Problem-details fields (RFC 9457 style) the gateway emits on failures.
const ENVELOPE_FIELDS: &[&str] = &[
    "type",
    "title",
    "status",
    "detail",
    "instance",
    "code",
    "traceId",
    "operationId",
    "i18nKey",
    // The machine stage and the human reason. `failedStage` names where the
    // request actually broke (`provider_http_400`, `pricing_failed`, ...) and
    // `reason` carries the upstream's own words about it; without them a
    // logged failure says a status but never a cause.
    "failedStage",
    "reason",
];

/// Observes dependency failures (4xx and 5xx) and logs their problem-details
/// envelope, replaying the body byte for byte so the caller keeps its detail.
pub async fn observe_dependency_server_errors(request: Request, next: Next) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let response = next.run(request).await;

    // Observe client errors too, not only 5xx.
    //
    // A rejected provider call answers 4xx (`400 provider_http_400` for a
    // malformed upstream request, `402` for an admission refusal), and that is
    // exactly the class an operator most needs explained: the access event
    // records the status, and with 4xx skipped here no log line anywhere
    // carried the reason. Only the *failure* class is widened; successful
    // responses still return untouched before any buffering.
    if !response.status().is_client_error() && !response.status().is_server_error() {
        return response;
    }

    // Observation must not cost the caller its error detail. Decide before
    // polling: a body that cannot be proven to fit the observation budget cannot
    // be replayed once it has been read, so it is forwarded untouched instead of
    // being replaced with nothing.
    if !sdkwork_web_core::body_contract::may_buffer_whole(
        response.body(),
        MAX_BUFFERED_ERROR_BODY_BYTES,
    ) {
        tracing::error!(
            target: LOG_TARGET,
            method = %method,
            path = %path,
            status = response.status().as_u16(),
            "embedded dependency returned a server error; body exceeds the observation budget and is forwarded unread"
        );
        return response;
    }

    let status = response.status();
    let (parts, body) = response.into_parts();
    let bytes = match axum::body::to_bytes(body, MAX_BUFFERED_ERROR_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(error) => {
            tracing::error!(
                target: LOG_TARGET,
                method = %method,
                path = %path,
                status = status.as_u16(),
                body_buffer_error = %error,
                "embedded dependency returned a server error; response body could not be buffered"
            );
            // Never hand the client an empty body where a real one was: state the
            // transport failure explicitly instead.
            let mut parts = parts;
            // The replacement body has its own length; the buffered response's
            // `content-length` no longer describes it.
            parts.headers.remove(axum::http::header::CONTENT_LENGTH);
            parts.headers.remove(axum::http::header::CONTENT_ENCODING);
            return Response::from_parts(
                parts,
                Body::from(
                    r#"{"type":"about:blank","title":"Bad gateway","status":502,"detail":"the dependency response body could not be read"}"#,
                ),
            );
        }
    };

    // 401/403/404 are answered long before an invocation exists (credential
    // rejection, unknown route) and would otherwise log a line per unauthenticated
    // probe. They still fail, so they are reported at DEBUG; every other 4xx
    // class names a real downstream refusal and is reported at WARN.
    let client_error_is_expected = matches!(status.as_u16(), 401 | 403 | 404);

    let body_text = String::from_utf8_lossy(&bytes).into_owned();
    let route_stage = header_text(&parts.headers, ROUTE_STAGE_HEADER);
    let route_reason = header_text(&parts.headers, ROUTE_REASON_HEADER);
    // The headers are logged in their own right, not only through the envelope:
    // a dependency that predates the reason-carrying envelope still reports the
    // exact stage and the vendor's sentence here. Without these fields the log
    // line for a `400 provider_http_400` was the generic
    // "upstream invocation failed" and the real cause appeared nowhere.
    let logged_route_stage = route_stage.as_deref().unwrap_or("");
    let logged_route_reason = route_reason.as_deref().unwrap_or("");
    let translated = match serde_json::from_slice::<Value>(&bytes) {
        Ok(serde_json::Value::Object(envelope)) => {
            let fields = envelope_log_fields(&envelope);
            let diagnostics = EnvelopeDiagnostics::from_envelope(&envelope);
            if client_error_is_expected {
                tracing::debug!(
                    target: LOG_TARGET,
                    method = %method,
                    path = %path,
                    status = status.as_u16(),
                    route_stage = logged_route_stage,
                    route_reason = logged_route_reason,
                    error_code = diagnostics.code.as_deref().unwrap_or(""),
                    error_type = diagnostics.kind.as_deref().unwrap_or(""),
                    error_message = diagnostics.message.as_deref().unwrap_or(""),
                    trace_id = diagnostics.trace_id.as_deref().unwrap_or(""),
                    error_envelope = %fields,
                    "embedded dependency rejected the request"
                );
            } else {
                tracing::warn!(
                    target: LOG_TARGET,
                    method = %method,
                    path = %path,
                    status = status.as_u16(),
                    route_stage = logged_route_stage,
                    route_reason = logged_route_reason,
                    error_code = diagnostics.code.as_deref().unwrap_or(""),
                    error_type = diagnostics.kind.as_deref().unwrap_or(""),
                    error_message = diagnostics.message.as_deref().unwrap_or(""),
                    trace_id = diagnostics.trace_id.as_deref().unwrap_or(""),
                    error_envelope = %fields,
                    "embedded dependency rejected the request"
                );
            }
            let mut envelope = envelope;
            if restore_provider_reason(
                &mut envelope,
                route_stage.as_deref(),
                route_reason.as_deref(),
            ) {
                serde_json::to_vec(&Value::Object(envelope)).ok()
            } else {
                None
            }
        }
        _ => {
            tracing::warn!(
                target: LOG_TARGET,
                method = %method,
                path = %path,
                status = status.as_u16(),
                body = %body_text,
                "embedded dependency returned a non-JSON error"
            );
            None
        }
    };

    // The observed body is replayed byte for byte unless `restore_provider_reason`
    // rewrote the envelope. A rewrite changes the length, so the original
    // `content-length` (and any `content-encoding`) must be dropped with it —
    // keeping them makes the client read a truncated body or fail on framing,
    // which is exactly the detail this middleware exists to preserve.
    let mut parts = parts;
    if translated.is_some() {
        parts.headers.remove(axum::http::header::CONTENT_LENGTH);
        parts.headers.remove(axum::http::header::CONTENT_ENCODING);
    }
    Response::from_parts(
        parts,
        Body::from(translated.unwrap_or_else(|| bytes.to_vec())),
    )
}

fn header_text(headers: &axum::http::HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// Formats one dependency error envelope for the structured warning line.
///
/// SDKWork-owned dependencies answer `ProblemDetail` (top-level `code` /
/// `detail`), while vendor-compatible external-wire surfaces (`API_SPEC.md`
/// §4.5.2) answer the upstream error schema (`{"error":{"message","type",
/// "code"}}` or Anthropic `{"type":"error","error":{...}}`). Both shapes must
/// name their cause in the log line; otherwise preserving the vendor body in
/// the client response would leave the server with an opaque status.
fn envelope_log_fields(envelope: &serde_json::Map<String, Value>) -> String {
    let mut fields = ENVELOPE_FIELDS
        .iter()
        .filter_map(|field| {
            envelope.get(*field).map(|value| match value.as_str() {
                Some(text) => format!("{field}={text}"),
                None => format!("{field}={value}"),
            })
        })
        .collect::<Vec<_>>();
    if let Some(error) = envelope.get("error").and_then(Value::as_object) {
        for (key, label) in [
            ("type", "vendor_error_type"),
            ("code", "vendor_error_code"),
            ("status", "vendor_error_status"),
            ("message", "vendor_error_message"),
        ] {
            let Some(value) = error.get(key).filter(|value| !value.is_null()) else {
                continue;
            };
            let text = value
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| value.to_string());
            if !text.trim().is_empty() {
                fields.push(format!("{label}={text}"));
            }
        }
    }
    if let Some(request_id) = envelope
        .get("request_id")
        .or_else(|| envelope.get("requestId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        fields.push(format!("vendor_request_id={request_id}"));
    }
    fields.join(" ")
}

fn json_scalar_text(value: &Value) -> Option<String> {
    if value.is_null() {
        return None;
    }
    let text = value
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| value.to_string());
    (!text.trim().is_empty()).then_some(text)
}

/// Structured failure identity extracted from either a `ProblemDetail` or a
/// vendor error envelope, so the WARN record carries the stable code, type,
/// message, and correlation id required by `LOG_SPEC.md` §6.
struct EnvelopeDiagnostics {
    code: Option<String>,
    kind: Option<String>,
    message: Option<String>,
    trace_id: Option<String>,
}

impl EnvelopeDiagnostics {
    fn from_envelope(envelope: &serde_json::Map<String, Value>) -> Self {
        let vendor = envelope.get("error").and_then(Value::as_object);
        let code = envelope.get("code").and_then(json_scalar_text).or_else(|| {
            vendor
                .and_then(|error| error.get("code"))
                .and_then(json_scalar_text)
        });
        let kind = vendor
            .and_then(|error| error.get("type").or_else(|| error.get("status")))
            .and_then(json_scalar_text)
            .or_else(|| envelope.get("title").and_then(json_scalar_text))
            .or_else(|| {
                envelope
                    .get("type")
                    .and_then(Value::as_str)
                    .filter(|value| *value != "error")
                    .map(str::to_owned)
            });
        let message = vendor
            .and_then(|error| error.get("message"))
            .and_then(json_scalar_text)
            .or_else(|| envelope.get("detail").and_then(json_scalar_text))
            .or_else(|| envelope.get("reason").and_then(json_scalar_text))
            .or_else(|| envelope.get("title").and_then(json_scalar_text));
        let trace_id = envelope
            .get("traceId")
            .and_then(Value::as_str)
            .or_else(|| envelope.get("request_id").and_then(Value::as_str))
            .or_else(|| envelope.get("requestId").and_then(Value::as_str))
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        Self {
            code,
            kind,
            message,
            trace_id,
        }
    }
}

/// Placeholder the Cloud Router substitutes when it has no provider-authored
/// reason to report. It asserts nothing about the cause, so it must never be
/// what the caller is told once a real reason exists.
const GENERIC_ROUTE_REASON: &str = "upstream invocation failed";

/// Copies the Cloud Router's upstream rejection reason into the problem-details
/// envelope handed to the caller.
///
/// The envelope answers `40002 Malformed request` with
/// `detail = "upstream invocation failed"` for every vendor 4xx, while the
/// vendor's own words — the only text that names the offending field — travel
/// back in `x-sdkwork-route-reason`. A caller that only reads the body cannot
/// tell a context-length overflow from an invalid model, so it cannot apply the
/// repair it already implements (DeepSeek Harness classifies a rejected turn by
/// matching `maximum context length` in the message and compacts on that match;
/// the generic detail never matches, so the turn fails permanently instead of
/// being recovered).
///
/// The reason is provider-authored, already redacted and truncated by the
/// router, and carries no credential or internal address, so it moves into
/// `error.message` — where OpenAI-compatible clients look — and `reason`.
/// Returns whether the envelope changed.
fn restore_provider_reason(
    envelope: &mut serde_json::Map<String, Value>,
    route_stage: Option<&str>,
    route_reason: Option<&str>,
) -> bool {
    let stage = route_stage.unwrap_or_default();
    // Only a routed upstream rejection has a vendor reason to restore. A stage
    // the gateway or router authored itself (`pricing_failed`,
    // `dispatch_failed`, ...) carries its own explanation in `detail`.
    if !stage.starts_with("provider_http_") {
        return false;
    }
    let Some(reason) = route_reason
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
        .filter(|reason| !reason.eq_ignore_ascii_case(GENERIC_ROUTE_REASON))
    else {
        return false;
    };

    let mut changed = false;
    if envelope.get("reason").and_then(Value::as_str) != Some(reason) {
        envelope.insert("reason".to_owned(), Value::String(reason.to_owned()));
        changed = true;
    }
    if envelope.get("detail").and_then(Value::as_str) != Some(reason) {
        envelope.insert("detail".to_owned(), Value::String(reason.to_owned()));
        changed = true;
    }
    // OpenAI-compatible callers read `error.message`; provider SDKs surface it
    // verbatim and the agent harnesses pattern-match it.
    let error = envelope
        .entry("error")
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    match error {
        Value::Object(error) => {
            if error.get("message").and_then(Value::as_str) != Some(reason) {
                error.insert("message".to_owned(), Value::String(reason.to_owned()));
                changed = true;
            }
        }
        other => {
            *other = Value::Object(serde_json::Map::new());
            if let Value::Object(error) = other {
                error.insert("message".to_owned(), Value::String(reason.to_owned()));
            }
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::get;
    use axum::Router;
    use tower::ServiceExt;

    async fn server_error_with_body(len: usize) -> Response {
        let mut body = b"{\"detail\":\"".to_vec();
        body.extend(std::iter::repeat_n(b'x', len));
        body.extend_from_slice(b"\"}");
        Response::builder()
            .status(axum::http::StatusCode::INTERNAL_SERVER_ERROR)
            .header(axum::http::header::CONTENT_TYPE, "application/problem+json")
            .body(Body::from(body))
            .expect("response")
    }

    async fn call_with_body(len: usize) -> (axum::http::StatusCode, Vec<u8>) {
        let app = Router::new()
            .route(
                "/boom",
                get(move || async move { server_error_with_body(len).await }),
            )
            .layer(axum::middleware::from_fn(observe_dependency_server_errors));
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/boom")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("call");
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        (status, bytes.to_vec())
    }

    /// The observer must never cost the caller its error detail: a 5xx body that
    /// cannot be buffered inside the observation budget is forwarded untouched.
    #[tokio::test]
    async fn oversized_server_error_body_reaches_the_client_unchanged() {
        let len = MAX_BUFFERED_ERROR_BODY_BYTES * 4;
        let (status, bytes) = call_with_body(len).await;

        assert_eq!(axum::http::StatusCode::INTERNAL_SERVER_ERROR, status);
        assert_eq!(
            b"{\"detail\":\"".len() + len + b"\"}".len(),
            bytes.len(),
            "an oversized 5xx body must not be truncated or emptied"
        );
        assert!(bytes.starts_with(b"{\"detail\":\""));
        assert!(bytes.ends_with(b"\"}"));
    }

    /// A body inside the budget is observed and still replayed byte for byte.
    #[tokio::test]
    async fn observed_server_error_body_is_replayed_unchanged() {
        let len = 32;
        let (status, bytes) = call_with_body(len).await;

        assert_eq!(axum::http::StatusCode::INTERNAL_SERVER_ERROR, status);
        let expected = format!("{{\"detail\":\"{}\"}}", "x".repeat(len));
        assert_eq!(expected.into_bytes(), bytes);
    }

    async fn call_problem(status: axum::http::StatusCode, payload: &'static str) -> Vec<u8> {
        let app = Router::new()
            .route(
                "/rejected",
                get(move || async move {
                    Response::builder()
                        .status(status)
                        .header(axum::http::header::CONTENT_TYPE, "application/problem+json")
                        .body(Body::from(payload))
                        .expect("response")
                }),
            )
            .layer(axum::middleware::from_fn(observe_dependency_server_errors));
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/rejected")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("call");
        axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body")
            .to_vec()
    }

    /// A 4xx is observed as well, because a rejected provider call lands there.
    ///
    /// Regression: the gateway skipped every non-5xx before reading it, so a
    /// `400 provider_http_400` produced an access event with a status and no
    /// log line anywhere carrying `failedStage`/`reason` — the caller saw
    /// "upstream invocation failed" and the operator had nothing to read.
    #[tokio::test]
    async fn client_errors_are_observed_and_replayed_unchanged() {
        let payload = r#"{"type":"https://docs.sdkwork.com/problems/40002","title":"Malformed request","status":400,"code":40002,"failedStage":"provider_http_400","reason":"invalid request body"}"#;
        let bytes = call_problem(axum::http::StatusCode::BAD_REQUEST, payload).await;

        assert_eq!(
            payload.as_bytes(),
            bytes.as_slice(),
            "the caller must still receive the dependency's own 4xx body"
        );
        let envelope: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(envelope["failedStage"], "provider_http_400");
        assert_eq!(envelope["reason"], "invalid request body");
    }

    /// The observation must not turn a successful answer into a buffered copy.
    #[tokio::test]
    async fn successful_responses_pass_through_untouched() {
        let bytes = call_problem(axum::http::StatusCode::OK, r#"{"code":0}"#).await;
        assert_eq!(r#"{"code":0}"#.as_bytes(), bytes.as_slice());
    }

    async fn call_routed(
        payload: &'static str,
        route_stage: Option<&'static str>,
        route_reason: Option<&'static str>,
    ) -> Vec<u8> {
        let app = Router::new()
            .route(
                "/chat",
                get(move || async move {
                    let mut builder = Response::builder()
                        .status(axum::http::StatusCode::BAD_REQUEST)
                        .header(axum::http::header::CONTENT_TYPE, "application/problem+json");
                    if let Some(stage) = route_stage {
                        builder = builder.header(ROUTE_STAGE_HEADER, stage);
                    }
                    if let Some(reason) = route_reason {
                        builder = builder.header(ROUTE_REASON_HEADER, reason);
                    }
                    builder.body(Body::from(payload)).expect("response")
                }),
            )
            .layer(axum::middleware::from_fn(observe_dependency_server_errors));
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/chat")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("call");
        axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body")
            .to_vec()
    }

    /// The vendor's own rejection reason must reach the caller's error body.
    ///
    /// Regression: production answered `40002 Malformed request` with
    /// `detail = "upstream invocation failed"` for a DeepSeek context-length
    /// overflow. The router carried the actionable sentence in
    /// `x-sdkwork-route-reason`, but the body never named it, so DeepSeek
    /// Harness could not classify the turn as `CONTEXT_WINDOW_EXCEEDED` and its
    /// compaction-and-retry recovery never ran.
    #[tokio::test]
    async fn provider_rejection_reason_reaches_the_caller_body() {
        let payload = r#"{"type":"https://docs.sdkwork.com/problems/40002","title":"Malformed request","status":400,"code":40002,"traceId":"40d17d41","operationId":"createChatCompletion","i18nKey":"errors.result.40002","failedStage":"provider_http_400","reason":"upstream invocation failed"}"#;
        let reason = "This model's maximum context length is 1048576 tokens. However, you requested 1077248 tokens (684032 in the messages, 393216 in the completion). Please reduce the length of the messages or completion.";
        let bytes = call_routed(payload, Some("provider_http_400"), Some(reason)).await;

        let envelope: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(envelope["detail"], reason);
        assert_eq!(envelope["reason"], reason);
        assert_eq!(envelope["error"]["message"], reason);
        // The machine fields a client branches on are preserved verbatim.
        assert_eq!(envelope["code"], 40002);
        assert_eq!(envelope["failedStage"], "provider_http_400");
        assert_eq!(envelope["traceId"], "40d17d41");
        assert_eq!(envelope["operationId"], "createChatCompletion");
    }

    /// A discarded placeholder is not a reason: without a provider-authored
    /// sentence the envelope is replayed unchanged rather than rewritten.
    #[tokio::test]
    async fn generic_route_reason_does_not_rewrite_the_envelope() {
        let payload = r#"{"type":"https://docs.sdkwork.com/problems/40002","status":400,"code":40002,"failedStage":"provider_http_400","reason":"upstream invocation failed"}"#;
        let bytes = call_routed(
            payload,
            Some("provider_http_400"),
            Some(GENERIC_ROUTE_REASON),
        )
        .await;
        assert_eq!(payload.as_bytes(), bytes.as_slice());
    }

    /// A gateway-authored stage explains itself in `detail` already; a leftover
    /// reason header must not overwrite it.
    #[tokio::test]
    async fn non_provider_stage_keeps_its_own_detail() {
        let payload = r#"{"type":"https://docs.sdkwork.com/problems/50301","status":503,"code":50301,"detail":"no route","failedStage":"pricing_failed"}"#;
        let bytes = call_routed(payload, Some("pricing_failed"), Some("a stale reason")).await;
        assert_eq!(payload.as_bytes(), bytes.as_slice());
    }

    /// Vendor-compatible external-wire errors carry the actionable cause in a
    /// nested `error` object (Anthropic/OpenAI) instead of top-level
    /// ProblemDetail fields. The observer must still surface that cause in the
    /// production log line.
    #[test]
    fn vendor_error_envelope_fields_reach_the_log_line() {
        let envelope = serde_json::json!({
            "type": "error",
            "error": {
                "type": "api_error",
                "message": "organization login scope has 16 organization-scoped upstream account group(s), but none is selected as the default"
            },
            "request_id": "vendor-req-1"
        });
        let object = envelope.as_object().expect("object");
        let line = envelope_log_fields(object);
        assert!(line.contains("vendor_error_type=api_error"), "{line}");
        assert!(
            line.contains("vendor_error_message=organization login scope has 16"),
            "{line}"
        );
        assert!(line.contains("vendor_request_id=vendor-req-1"), "{line}");

        let openai = serde_json::json!({
            "error": {
                "message": "api key default account group is not available",
                "type": "invalid_request_error",
                "param": null,
                "code": "invalid_api_key_scope"
            }
        });
        let line = envelope_log_fields(openai.as_object().expect("object"));
        assert!(
            line.contains("vendor_error_code=invalid_api_key_scope"),
            "{line}"
        );
        assert!(
            line.contains("vendor_error_message=api key default account group is not available"),
            "{line}"
        );
        let diagnostics = EnvelopeDiagnostics::from_envelope(openai.as_object().expect("object"));
        assert_eq!(Some("invalid_api_key_scope"), diagnostics.code.as_deref());
        assert_eq!(Some("invalid_request_error"), diagnostics.kind.as_deref());
        assert_eq!(
            Some("api key default account group is not available"),
            diagnostics.message.as_deref()
        );

        let problem = serde_json::json!({
            "type": "https://docs.sdkwork.com/problems/50301",
            "title": "Service unavailable",
            "status": 503,
            "code": 50301,
            "detail": "deploy-app-status-unavailable",
            "traceId": "3f09ab08-b267-4d38-a367-255e8956221d"
        });
        let diagnostics = EnvelopeDiagnostics::from_envelope(problem.as_object().expect("object"));
        assert_eq!(Some("50301"), diagnostics.code.as_deref());
        assert_eq!(Some("Service unavailable"), diagnostics.kind.as_deref());
        assert_eq!(
            Some("3f09ab08-b267-4d38-a367-255e8956221d"),
            diagnostics.trace_id.as_deref()
        );
    }

    /// The rewrite only touches the fields it owns; unrelated envelope entries
    /// survive intact.
    #[test]
    fn unrelated_envelope_fields_survive_the_rewrite() {
        let mut envelope = serde_json::json!({
            "type": "https://docs.sdkwork.com/problems/40002",
            "status": 400,
            "code": 40002,
            "locale": "zh-CN",
            "reason": "upstream invocation failed"
        });
        let object = envelope.as_object_mut().expect("object");

        assert!(restore_provider_reason(
            object,
            Some("provider_http_400"),
            Some("invalid model")
        ));
        assert_eq!(envelope["detail"], "invalid model");
        assert_eq!(envelope["type"], "https://docs.sdkwork.com/problems/40002");
        assert_eq!(envelope["locale"], "zh-CN");
        assert_eq!(envelope["code"], 40002);
    }
}
