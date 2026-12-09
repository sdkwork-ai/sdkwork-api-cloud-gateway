use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    routing::get,
    Json, Router,
};
use sdkwork_api_cloud_gateway::{
    build_sdkwork_api_cloud_gateway_router_with_embedded_routers, load_gateway_config,
};
use sdkwork_api_cloud_gateway_config::{
    DependencyApiSurfaceConfig, DependencyRuntimeMode, GatewayRuntimeConfig,
};
use sdkwork_api_cloud_gateway_registry::{GatewayRouteRegistry, RouteProtocol};
use serde_json::{json, Value};
use std::{collections::HashMap, path::Path};
use tower::ServiceExt;

fn surface(service_id: &str, prefix: &str) -> DependencyApiSurfaceConfig {
    DependencyApiSurfaceConfig {
        service_id: service_id.to_string(),
        workspace: "sdkwork-test".to_string(),
        sdk_family: "sdkwork-test-app-sdk".to_string(),
        api_authority: service_id.to_string(),
        surface: "app".to_string(),
        api_prefix: prefix.to_string(),
        runtime_mode: DependencyRuntimeMode::Embedded,
        same_origin_allowed: true,
        executable_export: Some("sdkwork_api_test_assembly::assemble_api_router".to_string()),
        cargo_feature: Some("foundation-test".to_string()),
        cargo_dependency: Some("sdkwork-api-test-assembly".to_string()),
        coverage: "embedded-assembly-routes".to_string(),
        route_generation: "dependency-surface-prefix-route".to_string(),
    }
}

fn config(surfaces: Vec<DependencyApiSurfaceConfig>) -> GatewayRuntimeConfig {
    GatewayRuntimeConfig {
        dependency_surfaces: surfaces,
        ..GatewayRuntimeConfig::default()
    }
}

#[test]
fn explicit_profile_configs_keep_component_dependency_surface_parity() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root");
    let manifest = GatewayRuntimeConfig::from_application_root(root).expect("load app manifest");
    let expected = manifest
        .dependency_surfaces
        .iter()
        .map(|surface| {
            (
                surface.service_id.as_str(),
                surface.api_prefix.as_str(),
                surface.surface.as_str(),
            )
        })
        .collect::<std::collections::BTreeSet<_>>();

    for profile in ["development", "production", "test"] {
        let config = load_gateway_config(
            [
                "--config".to_string(),
                format!("etc/sdkwork-api-cloud-gateway.{profile}.toml"),
            ],
            &HashMap::new(),
            root,
        )
        .unwrap_or_else(|error| panic!("load {profile} gateway config: {error}"));
        let actual = config
            .dependency_surfaces
            .iter()
            .map(|surface| {
                (
                    surface.service_id.as_str(),
                    surface.api_prefix.as_str(),
                    surface.surface.as_str(),
                )
            })
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            actual, expected,
            "{profile} config diverges from app manifest"
        );
    }
}

#[test]
fn application_manifest_declares_the_agents_backend_surface() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root");
    let manifest = GatewayRuntimeConfig::from_application_root(root).expect("load app manifest");
    let surface = manifest
        .dependency_surfaces
        .iter()
        .find(|surface| surface.service_id == "sdkwork-agent-backend-api")
        .expect("agents backend-api surface must be declared");

    assert_eq!(surface.workspace, "sdkwork-agents");
    assert_eq!(surface.sdk_family, "sdkwork-agent-backend-sdk");
    assert_eq!(surface.api_prefix, "/backend/v3/api/ai");
    assert_eq!(surface.surface, "backend");
    assert_eq!(surface.runtime_mode, DependencyRuntimeMode::Embedded);
    assert_eq!(surface.cargo_feature.as_deref(), Some("foundation-agents"));
    assert_eq!(
        surface.cargo_dependency.as_deref(),
        Some("sdkwork-api-agents-assembly")
    );
}

#[test]
fn application_manifest_declares_the_agents_realtime_websocket_surface() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root");
    let manifest = GatewayRuntimeConfig::from_application_root(root).expect("load app manifest");
    let surface = manifest
        .dependency_surfaces
        .iter()
        .find(|surface| surface.api_prefix == "/app/v3/api/ai/realtime/ws")
        .expect("agents realtime websocket surface must be declared");

    assert_eq!(surface.workspace, "sdkwork-agents");
    assert_eq!(surface.service_id, "sdkwork-agent-realtime-plane");
    assert_eq!(surface.surface, "app");
    assert!(surface.is_realtime_websocket_route());

    // The route registry must carry the declared protocol, not infer it from
    // the request: the gateway dispatches upgrades by descriptor.
    let registry = GatewayRouteRegistry::from_dependency_surfaces(&manifest.dependency_surfaces);
    let realtime = registry
        .resolve("GET", "/app/v3/api/ai/realtime/ws")
        .expect("the agents realtime surface resolves");
    assert_eq!(realtime.service_id, "sdkwork-agent-realtime-plane");
    assert_eq!(realtime.protocol, RouteProtocol::WebSocket);

    let device = manifest
        .dependency_surfaces
        .iter()
        .find(|surface| surface.api_prefix == "/app/v3/api/ai/devices/realtime/ws")
        .expect("the agents device realtime surface must be declared");
    assert!(device.is_realtime_websocket_route());
    assert_eq!(
        registry
            .resolve("GET", "/app/v3/api/ai/devices/realtime/ws")
            .expect("the device realtime surface resolves")
            .protocol,
        RouteProtocol::WebSocket
    );

    // The broad agents app-api surface stays a normal HTTP surface.
    let agents = registry
        .resolve("GET", "/app/v3/api/ai/agents")
        .expect("the agents app-api surface resolves");
    assert_eq!(agents.service_id, "sdkwork-agent-app-api");
    assert_eq!(agents.protocol, RouteProtocol::Http);
}

#[test]
fn shipped_component_spec_marks_every_realtime_websocket_surface() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root");
    let manifest = GatewayRuntimeConfig::from_application_root(root).expect("load app manifest");

    // The IM plane keeps its upgrade public because it authenticates in-band;
    // the agents surfaces keep their own route auth (dual-token handshake for
    // the browser/agent socket, in-band for the device socket). All three are
    // HTTP upgrade surfaces, not request/response operations.
    for prefix in [
        "/im/v3/api/realtime/ws",
        "/app/v3/api/ai/realtime/ws",
        "/app/v3/api/ai/devices/realtime/ws",
    ] {
        let surface = manifest
            .dependency_surfaces
            .iter()
            .find(|surface| surface.api_prefix == prefix)
            .unwrap_or_else(|| panic!("realtime websocket surface {prefix} must be declared"));
        assert!(
            surface.is_realtime_websocket_route(),
            "{prefix} must be generated as a realtime websocket route"
        );
    }
}

#[cfg(feature = "foundation-agents")]
#[test]
fn agents_backend_route_manifest_exposes_agent_category_operations() {
    let manifest = sdkwork_api_agents_assembly::backend_api_route_manifest();
    for (method, path, permission) in [
        (
            "GET",
            "/backend/v3/api/ai/agent_categories",
            "agent.business.category.read",
        ),
        (
            "PUT",
            "/backend/v3/api/ai/agent_categories/{categoryCode}",
            "agent.business.category.manage",
        ),
    ] {
        let route = manifest
            .match_route(method, path)
            .unwrap_or_else(|| panic!("{method} {path} must be in the agents backend manifest"));
        assert_eq!(
            route.auth,
            sdkwork_web_contract::RouteAuth::DualToken,
            "{method} {path} must keep dual-token auth"
        );
        assert_eq!(
            route.required_permission,
            Some(permission),
            "{method} {path} must keep its category permission"
        );
    }
}

#[test]
fn missing_embedded_router_fails_before_serving() {
    let result = build_sdkwork_api_cloud_gateway_router_with_embedded_routers(
        config(vec![surface("drive", "/app/v3/api/drive")]),
        std::iter::empty::<(&str, Router)>(),
    );
    assert!(result.is_err());
}

#[tokio::test]
async fn dependency_request_is_delegated_to_embedded_router() {
    let dependency = Router::new().route(
        "/app/v3/api/drive/sandboxes",
        get(|| async { Json(json!({"code": 0, "data": {"items": []}})) }),
    );
    let router = build_sdkwork_api_cloud_gateway_router_with_embedded_routers(
        config(vec![surface("drive", "/app/v3/api/drive")]),
        [("drive", dependency)],
    )
    .expect("embedded gateway router");

    let response = router
        .oneshot(
            Request::builder()
                .uri("/app/v3/api/drive/sandboxes?page=1&page_size=50")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body["code"], 0);
}

#[tokio::test]
async fn specific_dependency_prefix_wins_over_broad_prefix() {
    let iam = Router::new().fallback(|| async { (StatusCode::OK, "iam") });
    let drive = Router::new().fallback(|| async { (StatusCode::OK, "drive") });
    let router = build_sdkwork_api_cloud_gateway_router_with_embedded_routers(
        config(vec![
            surface("iam", "/app/v3/api"),
            surface("drive", "/app/v3/api/drive"),
        ]),
        [("iam", iam), ("drive", drive)],
    )
    .expect("embedded gateway router");

    let response = router
        .oneshot(
            Request::builder()
                .uri("/app/v3/api/drive/sandboxes")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(body.as_ref(), b"drive");
}

#[tokio::test]
async fn unknown_route_returns_standard_not_found_problem() {
    let router = build_sdkwork_api_cloud_gateway_router_with_embedded_routers(
        config(Vec::new()),
        std::iter::empty::<(&str, Router)>(),
    )
    .expect("empty embedded gateway router");
    let response = router
        .oneshot(
            Request::builder()
                .uri("/missing")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}
