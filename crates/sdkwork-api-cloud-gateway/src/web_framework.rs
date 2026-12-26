//! SDKWork web-framework integration for the embedded platform gateway.

use axum::response::IntoResponse as _;
use axum::Router;
use sdkwork_api_cloud_gateway_config::GatewayRuntimeConfig;
use sdkwork_web_axum::with_server_request_identity;
use sdkwork_web_core::CorsPolicy;

pub fn parse_web_framework_toggle(value: &str) -> bool {
    sdkwork_utils_rust::boolean::parse_bool(value).unwrap_or(false)
}

pub fn web_framework_enabled() -> bool {
    match std::env::var("SDKWORK_API_CLOUD_GATEWAY_WEB_FRAMEWORK_ENABLED") {
        Ok(value) => parse_web_framework_toggle(value.as_str()),
        Err(_) => true,
    }
}

pub fn finalize_gateway_router(config: &GatewayRuntimeConfig, router: Router) -> Router {
    // Request identity supplies a raw fallback WebRequestContext. It cannot prove
    // a credential or a session and must not short-circuit the dual-token gate.
    attach_vendor_credential_bridge(config, router)
}

pub async fn finalize_gateway_router_async(
    config: &GatewayRuntimeConfig,
    router: Router,
) -> Router {
    attach_vendor_credential_bridge(config, router)
}

/// Presents a vendor-compatible surface's published bearer credential as the
/// canonical `X-API-Key` credential, and restores the vendor error wire on the
/// way out.
///
/// OpenAI/Anthropic-compatible operations publish `Authorization: Bearer <key>`
/// (`API_SPEC.md` §4.5.2); the profile that serves them reads `X-API-Key`. The
/// bridge keeps the published wire usable without relaxing that profile, and it
/// is scoped to the composed dependency prefixes that actually speak that wire.
///
/// Both assembled outer routers need this layer: the registry-only assemblies go
/// through [`finalize_gateway_router`], while the embedded platform composition
/// assembles its router directly and applies the bridge itself. Without it a
/// vendor client's single bearer is rejected as an incomplete credential profile
/// before any credential channel runs.
///
/// The same layer owns the outbound half of `API_SPEC.md` §4.5.2: the composed
/// Web Framework pipeline normalizes every 4xx/5xx to `application/problem+json`,
/// including a provider refusal that already carried the vendor schema. For a
/// declared vendor prefix that envelope is reshaped back to the Anthropic,
/// OpenAI, or Google error contract so the SDK client can branch on
/// `error.type`. See [`crate::vendor_open_api_errors`].
pub(crate) fn attach_vendor_credential_bridge(
    config: &GatewayRuntimeConfig,
    router: Router,
) -> Router {
    let prefixes = std::sync::Arc::new(crate::vendor_open_api_auth::vendor_open_api_prefixes(
        config,
    ));
    if prefixes.is_empty() {
        return router;
    }
    router.layer(axum::middleware::from_fn(
        move |mut request: axum::extract::Request, next: axum::middleware::Next| {
            let prefixes = std::sync::Arc::clone(&prefixes);
            async move {
                let path = request.uri().path().to_owned();
                let is_vendor_path = crate::vendor_open_api_auth::is_vendor_open_api_path(
                    &path,
                    prefixes.as_slice(),
                );
                if is_vendor_path {
                    crate::vendor_open_api_auth::bridge_vendor_authorization(request.headers_mut());
                }
                let mut response = next.run(request).await;
                if is_vendor_path {
                    crate::vendor_open_api_errors::present(&path, &mut response).await;
                }
                response
            }
        },
    ))
}

/// Builds the platform CORS settings contribution.
pub(crate) fn gateway_cors_policy(config: &GatewayRuntimeConfig) -> CorsPolicy {
    let environment = config.service.environment.trim().to_ascii_lowercase();
    let development_like = matches!(
        environment.as_str(),
        "dev" | "development" | "test" | "testing" | "local"
    );
    let mut policy = if development_like {
        CorsPolicy::development_private_network()
    } else {
        CorsPolicy::default()
    };
    for origin in &config.cors.allowed_origins {
        if !policy.allowed_origins.contains(origin) {
            policy.allowed_origins.push(origin.clone());
        }
    }
    // Local debug console origins (the CORS_SPEC section 4.2 loopback
    // exception): exact loopback origins a browser dev server calls this edge
    // from. The config layer rejects anything that is not localhost/127.0.0.1/
    // [::1] with an explicit port, so this merge cannot reach a remote origin.
    for origin in &config.cors.local_debug_origins {
        if !policy.allowed_origins.contains(origin) {
            policy.allowed_origins.push(origin.clone());
        }
    }
    if !config.cors.local_debug_origins.is_empty() && !development_like {
        tracing::warn!(
            origins = ?config.cors.local_debug_origins,
            "local debug CORS origins are enabled; unset SDKWORK_CORS_LOCAL_DEBUG_ORIGINS to restore the strict allowlist"
        );
    }
    for method in &config.cors.allowed_methods {
        if let Ok(method) = method.trim().parse::<axum::http::Method>() {
            if !policy.allowed_methods.contains(&method) {
                policy.allowed_methods.push(method);
            }
        }
    }
    // The complete response contract is configurable from the deployment file
    // exactly like the stored layer: additions merge onto the framework
    // defaults, and a production profile never accepts the `*` header wildcard.
    for (key, target) in [
        ("cors.allowedHeaders", &mut policy.allowed_headers),
        ("cors.exposeHeaders", &mut policy.expose_headers),
    ] {
        let source = if key == "cors.allowedHeaders" {
            &config.cors.allowed_headers
        } else {
            &config.cors.expose_headers
        };
        for header in source {
            let header = header.trim();
            if header.is_empty() {
                continue;
            }
            if header == "*" && !development_like {
                tracing::warn!(
                    config_key = key,
                    "ignoring '*' header from a production CORS profile; declare explicit headers"
                );
                continue;
            }
            if !target
                .iter()
                .any(|known| known.eq_ignore_ascii_case(header))
            {
                target.push(header.to_owned());
            }
        }
    }
    if let Some(max_age) = config.cors.max_age_seconds {
        policy.max_age = Some(max_age.min(86_400));
    }
    if let Some(allow_credentials) = config.cors.allow_credentials {
        policy.allow_credentials = allow_credentials;
    }
    if config.cors.allow_private_network {
        policy.allow_private_network = true;
    }
    policy = policy.with_registered_sdkwork_client_origins();
    // The registered console host pattern is validated by the config layer, so a
    // failure here is unreachable; degrade to the exact-origin policy rather
    // than panicking inside request-path assembly.
    if let Some(hosts) = config.cors.registered_console_hosts.clone() {
        match policy.clone().with_registered_console_hosts(hosts) {
            Ok(configured) => policy = configured,
            Err(error) => {
                tracing::error!(error = %error, "registered console host pattern rejected; falling back to exact origins");
            }
        }
    }
    // CORS_SPEC §5.1: the sub-domain rule lives on the policy itself (not only
    // in this module) so the edge layer, the response-header writer and the
    // embedded framework pipeline all evaluate the same allowlist. Without this
    // the edge admitted `https://mall.sdkwork.com` while the pipeline rejected
    // the same origin with 40301 `failedStage: cors`.
    if let Some(hosts) = config.cors.registered_subdomain_hosts.clone() {
        match policy.clone().with_registered_subdomain_hosts(hosts) {
            Ok(configured) => policy = configured,
            Err(error) => {
                tracing::error!(error = %error, "registered sub-domain host pattern rejected; falling back to exact origins");
            }
        }
    }
    policy
}

/// Builds the gateway CORS layer over the static configuration floor.
///
/// Production runtime uses [`gateway_cors_layer_with_policy`], which consults
/// the live (static floor + admin-managed) snapshot; this helper is the
/// static-only form used by tests and by assemblies without a database.
#[cfg(test)]
pub(crate) fn gateway_cors_layer(config: &GatewayRuntimeConfig) -> tower_http::cors::CorsLayer {
    let live = crate::cors_dynamic::GatewayCorsPolicy::new(gateway_cors_policy(config));
    gateway_cors_layer_with_policy(config, live)
}

/// Builds the gateway CORS layer over a live policy snapshot.
///
/// Same-origin requests (`Origin` authority == request `Host`) are always
/// accepted for dependency surfaces that declare `sameOriginAllowed`, on top of
/// the canonical policy (development private-network semantics + the
/// `SDKWORK_CORS_ALLOWED_ORIGINS` allowlist + the registered console host
/// pattern + the registered sub-domain rule + admin-managed origins). The
/// predicate reads one immutable snapshot per preflight, so an operator change
/// is visible on the next scan without restarting the process or the layer.
pub(crate) fn gateway_cors_layer_with_policy(
    config: &GatewayRuntimeConfig,
    live: std::sync::Arc<crate::cors_dynamic::GatewayCorsPolicy>,
) -> tower_http::cors::CorsLayer {
    let mut layer = sdkwork_web_axum::cors_layer_from_policy(live.snapshot().policy().clone());
    let same_origin_allowed = config
        .dependency_surfaces
        .iter()
        .any(|surface| surface.same_origin_allowed);
    layer = layer.allow_origin(tower_http::cors::AllowOrigin::predicate(
        move |origin, request_parts| {
            let origin = origin.to_str().unwrap_or_default();
            live.allows_origin(origin)
                || (same_origin_allowed
                    && request_parts
                        .headers
                        .get(axum::http::header::HOST)
                        .and_then(|host| host.to_str().ok())
                        .map(|host| same_origin(origin, host))
                        .unwrap_or(false))
        },
    ));
    layer
}

/// Compare an Origin authority with the request Host (case-insensitive,
/// port-sensitive like the browser's same-origin policy).
fn same_origin(origin: &str, host: &str) -> bool {
    let origin_host = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))
        .and_then(|authority| authority.split_once('/').map(|(host, _)| host))
        .unwrap_or(origin);
    origin_host.eq_ignore_ascii_case(host.trim())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sdkwork_api_cloud_gateway_config::{
        CorsConfig, DependencyApiSurfaceConfig, GatewayRuntimeConfig, GatewayServiceConfig,
    };
    use sdkwork_web_core::RegisteredSubdomainHosts;

    #[test]
    fn gateway_cors_policy_always_allows_registered_desktop_origins() {
        let config = GatewayRuntimeConfig {
            service: GatewayServiceConfig {
                name: "sdkwork-api-cloud-gateway".to_owned(),
                environment: "production".to_owned(),
            },
            cors: CorsConfig {
                allow_any_origin: false,
                allowed_origins: vec!["https://api.sdkwork.com".to_owned()],
                registered_console_hosts: None,
                registered_subdomain_hosts: None,
                ..CorsConfig::default()
            },
            ..GatewayRuntimeConfig::default()
        };
        let policy = gateway_cors_policy(&config);
        policy
            .validate_origin_value("app://dsh")
            .expect("registered desktop origin");
        policy
            .validate_origin_value("https://servicewechat.com")
            .expect("registered mini program origin");
        policy
            .validate_origin_value("https://api.sdkwork.com")
            .expect("configured production origin");
    }

    #[test]
    fn gateway_cors_policy_merges_local_debug_origins_only() {
        let config = GatewayRuntimeConfig {
            service: GatewayServiceConfig {
                name: "sdkwork-api-cloud-gateway".to_owned(),
                environment: "production".to_owned(),
            },
            cors: CorsConfig {
                allow_any_origin: false,
                allowed_origins: vec!["https://api.sdkwork.com".to_owned()],
                local_debug_origins: vec![
                    "http://127.0.0.1:4173".to_owned(),
                    "http://localhost:4173".to_owned(),
                ],
                ..CorsConfig::default()
            },
            ..GatewayRuntimeConfig::default()
        };
        let policy = gateway_cors_policy(&config);
        policy
            .validate_origin_value("http://127.0.0.1:4173")
            .expect("declared local debug ipv4 origin");
        policy
            .validate_origin_value("http://localhost:4173")
            .expect("declared local debug hostname origin");
        // The strict production floor is untouched for every other loopback port.
        assert!(policy
            .validate_origin_value("http://127.0.0.1:5173")
            .is_err());
    }

    #[test]
    fn gateway_cors_policy_loopback_wildcard_admits_every_local_port() {
        let config = GatewayRuntimeConfig {
            service: GatewayServiceConfig {
                name: "sdkwork-api-cloud-gateway".to_owned(),
                environment: "production".to_owned(),
            },
            cors: CorsConfig {
                allow_any_origin: false,
                allowed_origins: vec!["https://api.sdkwork.com".to_owned()],
                local_debug_origins: vec![
                    "http://localhost:*".to_owned(),
                    "https://localhost:*".to_owned(),
                    "http://127.0.0.1:*".to_owned(),
                    "http://[::1]:*".to_owned(),
                ],
                ..CorsConfig::default()
            },
            ..GatewayRuntimeConfig::default()
        };
        let policy = gateway_cors_policy(&config);

        for origin in [
            "http://localhost:3000",
            "http://localhost:5173",
            "https://localhost:8443",
            "http://127.0.0.1:8080",
            "http://[::1]:4173",
        ] {
            assert!(
                policy.validate_origin_value(origin).is_ok(),
                "loopback origin {origin} must be admitted"
            );
        }

        // The wildcard never widens the policy past the loopback host.
        for origin in [
            "http://localhost.example:5173",
            "http://10.0.0.5:5173",
            "http://localhost:5173/path",
        ] {
            assert!(
                policy.validate_origin_value(origin).is_err(),
                "non-loopback origin {origin} must stay rejected"
            );
        }
    }

    #[test]
    fn config_file_carries_the_complete_cors_contract() {
        let config = GatewayRuntimeConfig {
            service: GatewayServiceConfig {
                name: "sdkwork-api-cloud-gateway".to_owned(),
                environment: "production".to_owned(),
            },
            cors: CorsConfig {
                allow_any_origin: false,
                allowed_origins: vec!["https://api.sdkwork.com".to_owned()],
                allowed_methods: vec!["PATCH".to_owned()],
                allowed_headers: vec!["x-partner".to_owned(), "*".to_owned()],
                expose_headers: vec!["x-trace-id".to_owned()],
                max_age_seconds: Some(7200),
                allow_credentials: Some(false),
                allow_private_network: true,
                ..CorsConfig::default()
            },
            ..GatewayRuntimeConfig::default()
        };
        let policy = gateway_cors_policy(&config);
        assert!(policy.allowed_methods.contains(&axum::http::Method::PATCH));
        assert!(policy
            .allowed_headers
            .iter()
            .any(|header| header.eq_ignore_ascii_case("x-partner")));
        // The production profile drops the development wildcard.
        assert!(!policy.allowed_headers.iter().any(|header| header == "*"));
        assert!(policy.expose_headers.contains(&"x-trace-id".to_owned()));
        assert_eq!(Some(7200), policy.max_age);
        assert!(!policy.allow_credentials);
        assert!(policy.allow_private_network);
    }

    #[tokio::test]
    async fn gateway_cors_preflight_allows_registered_desktop_origin() {
        use axum::body::Body;
        use axum::http::{header, Method, Request, StatusCode};
        use axum::routing::get;
        use axum::Router;
        use sdkwork_web_axum::cors_layer_from_policy;
        use tower::ServiceExt;

        let config = GatewayRuntimeConfig {
            service: GatewayServiceConfig {
                name: "sdkwork-api-cloud-gateway".to_owned(),
                environment: "production".to_owned(),
            },
            cors: CorsConfig {
                allow_any_origin: false,
                allowed_origins: vec!["https://console.sdkwork.com".to_owned()],
                registered_console_hosts: None,
                registered_subdomain_hosts: None,
                ..CorsConfig::default()
            },
            ..GatewayRuntimeConfig::default()
        };
        let router = Router::new()
            .route(
                "/app/v3/api/auth/sessions/current",
                get(|| async { StatusCode::OK }),
            )
            .layer(cors_layer_from_policy(gateway_cors_policy(&config)));

        let response = router
            .oneshot(
                Request::builder()
                    .method(Method::OPTIONS)
                    .uri("/app/v3/api/auth/sessions/current")
                    .header(header::ORIGIN, "app://dsh")
                    .header(header::ACCESS_CONTROL_REQUEST_METHOD, "GET")
                    .body(Body::empty())
                    .expect("preflight request"),
            )
            .await
            .expect("preflight response");

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .and_then(|value| value.to_str().ok()),
            Some("app://dsh")
        );
    }

    #[tokio::test]
    async fn gateway_cors_preflight_allows_a_declared_local_debug_origin() {
        use axum::body::Body;
        use axum::http::{header, Method, Request, StatusCode};
        use axum::routing::get;
        use axum::Router;
        use sdkwork_web_axum::cors_layer_from_policy;
        use tower::ServiceExt;

        let config = GatewayRuntimeConfig {
            service: GatewayServiceConfig {
                name: "sdkwork-api-cloud-gateway".to_owned(),
                environment: "production".to_owned(),
            },
            cors: CorsConfig {
                allow_any_origin: false,
                allowed_origins: vec!["https://console.sdkwork.com".to_owned()],
                local_debug_origins: vec!["http://127.0.0.1:4173".to_owned()],
                registered_console_hosts: None,
                registered_subdomain_hosts: None,
                ..CorsConfig::default()
            },
            ..GatewayRuntimeConfig::default()
        };
        let router = Router::new()
            .route(
                "/app/v3/api/auth/sessions/current",
                get(|| async { StatusCode::OK }),
            )
            .layer(cors_layer_from_policy(gateway_cors_policy(&config)));

        let response = router
            .oneshot(
                Request::builder()
                    .method(Method::OPTIONS)
                    .uri("/app/v3/api/auth/sessions/current")
                    .header(header::ORIGIN, "http://127.0.0.1:4173")
                    .header(header::ACCESS_CONTROL_REQUEST_METHOD, "GET")
                    .body(Body::empty())
                    .expect("preflight request"),
            )
            .await
            .expect("preflight response");

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .and_then(|value| value.to_str().ok()),
            Some("http://127.0.0.1:4173")
        );
    }

    fn subdomain_config() -> GatewayRuntimeConfig {
        GatewayRuntimeConfig {
            service: GatewayServiceConfig {
                name: "sdkwork-api-cloud-gateway".to_owned(),
                environment: "production".to_owned(),
            },
            cors: CorsConfig {
                allow_any_origin: false,
                allowed_origins: vec!["http://localhost:3913".to_owned()],
                registered_console_hosts: None,
                registered_subdomain_hosts: Some(RegisteredSubdomainHosts::new(
                    vec![
                        "sdkwork.com".to_owned(),
                        "birdcoder.com".to_owned(),
                        "sdkwork.cn".to_owned(),
                        "birdcoder.cn".to_owned(),
                    ],
                    vec!["http".to_owned(), "https".to_owned()],
                )),
                ..CorsConfig::default()
            },
            ..GatewayRuntimeConfig::default()
        }
    }

    /// The middleware stack must hand an Anthropic SDK client the official
    /// error wire even though the composed pipeline normalized the provider
    /// refusal to Problem+json first (`API_SPEC.md` §4.5.2).
    #[tokio::test]
    async fn vendor_error_wire_is_restored_after_the_pipeline_normalizes_it() {
        use axum::body::Body;
        use axum::http::{header, Method, Request, StatusCode};
        use axum::routing::post;
        use axum::Router;
        use tower::ServiceExt;

        let config = GatewayRuntimeConfig {
            service: GatewayServiceConfig {
                name: "sdkwork-api-cloud-gateway".to_owned(),
                environment: "production".to_owned(),
            },
            dependency_surfaces: vec![DependencyApiSurfaceConfig {
                service_id: "sdkwork-cloudrouter-open-api".to_owned(),
                workspace: "sdkwork-cloudrouter".to_owned(),
                sdk_family: "cloudrouter-open-sdk".to_owned(),
                api_authority: "sdkwork-cloudrouter-open-api".to_owned(),
                surface: "open-api".to_owned(),
                api_prefix: "/anthropic/v1".to_owned(),
                runtime_mode: Default::default(),
                same_origin_allowed: true,
                executable_export: None,
                cargo_feature: None,
                cargo_dependency: None,
                coverage: String::new(),
                route_generation: "dependency-surface-prefix-route".to_owned(),
            }],
            ..GatewayRuntimeConfig::default()
        };
        let problem = serde_json::json!({
            "type": "https://docs.sdkwork.com/problems/40002",
            "title": "Malformed request",
            "status": 400,
            "detail": "The `content[].thinking` in the thinking mode must be passed back to the API.",
            "code": 40002,
            "traceId": "trace-vendor-1",
            "failedStage": "provider_http_400"
        });
        let router = attach_vendor_credential_bridge(
            &config,
            Router::new().route(
                "/anthropic/v1/messages",
                post(move || {
                    let problem = problem.clone();
                    async move {
                        (
                            StatusCode::BAD_REQUEST,
                            [(header::CONTENT_TYPE, "application/problem+json")],
                            problem.to_string(),
                        )
                    }
                }),
            ),
        );

        let response = router
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/anthropic/v1/messages")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .expect("request"),
            )
            .await
            .expect("response");

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            Some("application/json")
        );
        let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .expect("body");
        let body: serde_json::Value = serde_json::from_slice(&body).expect("json");
        assert_eq!("error", body["type"]);
        assert_eq!("invalid_request_error", body["error"]["type"]);
        assert!(body.get("code").is_none());
    }

    #[test]
    fn subdomain_rule_accepts_operator_hosts_and_rejects_others() {
        // The rule is attached to the policy itself, so the edge layer, the
        // response-header writer and the embedded pipeline share one answer.
        let policy = gateway_cors_policy(&subdomain_config());
        assert!(policy.allows_origin_value("https://platform.birdcoder.com"));
        assert!(policy.allows_origin_value("https://a.b.sdkwork.com"));
        assert!(policy.allows_origin_value("https://region.console.eu.sdkwork.com"));
        assert!(policy.allows_origin_value("https://sdkwork.com"));
        assert!(!policy.allows_origin_value("https://evil.example.com"));
        assert!(!policy.allows_origin_value("https://sdkwork.com.attacker.example"));
    }

    #[test]
    fn live_policy_admits_subdomain_origins_without_enumerating_them() {
        let config = subdomain_config();
        let live = crate::cors_dynamic::GatewayCorsPolicy::new(gateway_cors_policy(&config));
        assert!(live.allows_origin("https://a.b.sdkwork.com"));
        assert!(live.allows_origin("https://x.y.z.birdcoder.cn"));
        assert!(!live.allows_origin("https://other.example.com"));
        // Static floor only: no dynamic overrides in this snapshot.
        assert!(!live.snapshot().has_overrides());
    }

    #[tokio::test]
    async fn gateway_cors_preflight_allows_subdomain_origin_and_conditional_headers() {
        use axum::body::Body;
        use axum::http::{header, Method, Request, StatusCode};
        use axum::routing::put;
        use axum::Router;
        use tower::ServiceExt;

        let config = subdomain_config();
        let router = Router::new()
            .route(
                "/backend/v3/api/ai/upstream_accounts/1",
                put(|| async { StatusCode::OK }),
            )
            .layer(gateway_cors_layer(&config));

        let response = router
            .oneshot(
                Request::builder()
                    .method(Method::OPTIONS)
                    .uri("/backend/v3/api/ai/upstream_accounts/1")
                    .header(header::ORIGIN, "https://platform.birdcoder.com")
                    .header(header::ACCESS_CONTROL_REQUEST_METHOD, "PUT")
                    .header(header::ACCESS_CONTROL_REQUEST_HEADERS, "if-match")
                    .body(Body::empty())
                    .expect("preflight request"),
            )
            .await
            .expect("preflight response");

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .and_then(|value| value.to_str().ok()),
            Some("https://platform.birdcoder.com")
        );
        let allowed_headers = response
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_HEADERS)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        assert!(
            allowed_headers
                .split(',')
                .any(|value| value.trim() == "if-match"),
            "preflight must allow if-match, got: {allowed_headers}"
        );
    }

    #[tokio::test]
    async fn gateway_cors_preflight_allows_second_third_and_fourth_level_wildcard_origins() {
        use axum::body::Body;
        use axum::http::{header, Method, Request, StatusCode};
        use axum::routing::get;
        use axum::Router;
        use tower::ServiceExt;

        // One allowlist line covers the whole first-party sub-domain space:
        // `https://**.sdkwork.com` is the production-safe form an operator (or
        // the admin console) adds without enumerating every host.
        let mut config = subdomain_config();
        config.cors.registered_subdomain_hosts = None;
        config.cors.allowed_origins = vec![
            "https://api.sdkwork.com".to_owned(),
            "https://**.sdkwork.com".to_owned(),
        ];
        let live = crate::cors_dynamic::GatewayCorsPolicy::new(gateway_cors_policy(&config));
        let router = Router::new()
            .route("/app/v3/api/catalog/spus", get(|| async { StatusCode::OK }))
            .layer(gateway_cors_layer_with_policy(&config, live));

        for origin in [
            "https://mall.sdkwork.com",
            "https://admin.region.sdkwork.com",
            "https://x.y.z.sdkwork.com",
        ] {
            let response = router
                .clone()
                .oneshot(
                    Request::builder()
                        .method(Method::OPTIONS)
                        .uri("/app/v3/api/catalog/spus")
                        .header(header::ORIGIN, origin)
                        .header(header::ACCESS_CONTROL_REQUEST_METHOD, "GET")
                        .body(Body::empty())
                        .expect("preflight request"),
                )
                .await
                .expect("preflight response");
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                response
                    .headers()
                    .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                    .and_then(|value| value.to_str().ok()),
                Some(origin),
                "preflight must echo `{origin}`"
            );
        }

        let rejected = router
            .oneshot(
                Request::builder()
                    .method(Method::OPTIONS)
                    .uri("/app/v3/api/catalog/spus")
                    .header(header::ORIGIN, "https://evil-sdkwork.com")
                    .header(header::ACCESS_CONTROL_REQUEST_METHOD, "GET")
                    .body(Body::empty())
                    .expect("preflight request"),
            )
            .await
            .expect("preflight response");
        assert!(rejected
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .is_none());
    }
}
