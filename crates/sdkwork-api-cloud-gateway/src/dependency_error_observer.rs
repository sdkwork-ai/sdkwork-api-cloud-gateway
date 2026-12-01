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

const MAX_BUFFERED_ERROR_BODY_BYTES: usize = 16 * 1024;
const LOG_TARGET: &str = "sdkwork.api.cloud_gateway.dependency_error";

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
    match serde_json::from_slice::<serde_json::Value>(&bytes) {
        Ok(serde_json::Value::Object(envelope)) => {
            let fields = ENVELOPE_FIELDS
                .iter()
                .filter_map(|field| {
                    envelope.get(*field).map(|value| match value.as_str() {
                        Some(text) => format!("{field}={text}"),
                        None => format!("{field}={value}"),
                    })
                })
                .collect::<Vec<_>>()
                .join(" ");
            if client_error_is_expected {
                tracing::debug!(
                    target: LOG_TARGET,
                    method = %method,
                    path = %path,
                    status = status.as_u16(),
                    error_envelope = %fields,
                    "embedded dependency rejected the request"
                );
            } else {
                tracing::warn!(
                    target: LOG_TARGET,
                    method = %method,
                    path = %path,
                    status = status.as_u16(),
                    error_envelope = %fields,
                    "embedded dependency rejected the request"
                );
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
        }
    }

    Response::from_parts(parts, Body::from(bytes))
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
}
