//! WebSocket upgrade pass-through evidence for the platform gateway.
//!
//! A gateway route whose surface is a realtime WebSocket endpoint must reach the
//! composed dependency as an untouched HTTP upgrade. The gateway used to buffer
//! every matched dependency request and drop the hop-by-hop `Connection` /
//! `Upgrade` headers before the in-process handoff (RFC 9110 §7.6.1), which made
//! `axum::extract::ws::WebSocketUpgrade` reject the handshake with 400/426.
//!
//! `oneshot` cannot complete an upgrade (the upgraded stream is owned by the
//! listener connection), so this test serves the gateway on a real loopback
//! listener and drives it with a real WebSocket client.

use axum::{
    extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade},
    http::HeaderMap,
    response::Response,
    routing::get,
    Router,
};
use futures_util::{SinkExt, StreamExt};
use sdkwork_api_cloud_gateway::build_sdkwork_api_cloud_gateway_router_with_embedded_routers;
use sdkwork_api_cloud_gateway_config::{
    DependencyApiSurfaceConfig, DependencyRuntimeMode, GatewayRuntimeConfig,
};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::{
    client::IntoClientRequest, http::HeaderValue, Message as ClientMessage,
};

const REALTIME_WS_PATH: &str = "/app/v3/api/ai/realtime/ws";
const SUBPROTOCOL: &str = "sdkwork.realtime.v1";

fn surface(service_id: &str, prefix: &str, route_generation: &str) -> DependencyApiSurfaceConfig {
    DependencyApiSurfaceConfig {
        service_id: service_id.to_owned(),
        workspace: "sdkwork-agents".to_owned(),
        sdk_family: "sdkwork-agent-app-sdk".to_owned(),
        api_authority: "sdkwork-agent-app-api".to_owned(),
        surface: "app".to_owned(),
        api_prefix: prefix.to_owned(),
        runtime_mode: DependencyRuntimeMode::Embedded,
        same_origin_allowed: true,
        executable_export: Some("sdkwork_api_agents_assembly::web_module_with_pool".to_owned()),
        cargo_feature: Some("foundation-agents".to_owned()),
        cargo_dependency: Some("sdkwork-api-agents-assembly".to_owned()),
        coverage: "sdkwork-agent-realtime-plane-embedded-bootstrap".to_owned(),
        route_generation: route_generation.to_owned(),
    }
}

/// A fake embedded agents surface: the handshake echoes the end-to-end headers
/// the gateway forwarded and then upgrades to a plain echo socket.
async fn realtime_ws_handler(headers: HeaderMap, upgrade: WebSocketUpgrade) -> Response {
    let passthrough = headers
        .get("x-sdkwork-test-header")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("missing")
        .to_owned();
    let credential = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("missing")
        .to_owned();
    upgrade
        .protocols([SUBPROTOCOL])
        .on_upgrade(move |socket| echo_headers_then_frames(socket, passthrough, credential))
}

async fn echo_headers_then_frames(mut socket: WebSocket, passthrough: String, credential: String) {
    let greeting = format!("headers:{passthrough}|{credential}");
    if socket.send(WsMessage::Text(greeting.into())).await.is_err() {
        return;
    }
    while let Some(Ok(message)) = socket.recv().await {
        match message {
            WsMessage::Text(text) => {
                let reply = format!("echo:{}", text.as_str());
                if socket.send(WsMessage::Text(reply.into())).await.is_err() {
                    return;
                }
            }
            WsMessage::Close(_) => return,
            _ => {}
        }
    }
}

fn fake_agents_router() -> Router {
    Router::new().route(REALTIME_WS_PATH, get(realtime_ws_handler))
}

#[tokio::test]
async fn websocket_upgrade_crosses_the_gateway_with_headers_and_subprotocol() {
    let agents = fake_agents_router();
    let config = GatewayRuntimeConfig {
        dependency_surfaces: vec![
            surface(
                "sdkwork-agent-app-api",
                "/app/v3/api/ai",
                "dependency-surface-prefix-route",
            ),
            surface(
                "sdkwork-agent-realtime-plane",
                REALTIME_WS_PATH,
                "dependency-realtime-websocket-route",
            ),
        ],
        ..GatewayRuntimeConfig::default()
    };
    let gateway = build_sdkwork_api_cloud_gateway_router_with_embedded_routers(
        config,
        [
            ("sdkwork-agent-app-api".to_owned(), agents.clone()),
            ("sdkwork-agent-realtime-plane".to_owned(), agents),
        ],
    )
    .expect("gateway router builds over the fake agents surface");

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind gateway listener");
    let address = listener.local_addr().expect("gateway address");
    let server = tokio::spawn(async move {
        axum::serve(listener, gateway)
            .await
            .expect("gateway listener serves");
    });

    let mut request = format!("ws://{address}{REALTIME_WS_PATH}")
        .as_str()
        .into_client_request()
        .expect("build the WebSocket handshake request");
    request.headers_mut().insert(
        "sec-websocket-protocol",
        HeaderValue::from_static(SUBPROTOCOL),
    );
    request.headers_mut().insert(
        "x-sdkwork-test-header",
        HeaderValue::from_static("gateway-passthrough"),
    );
    request.headers_mut().insert(
        "authorization",
        HeaderValue::from_static("Bearer gateway-session"),
    );

    let (mut socket, response) = tokio_tungstenite::connect_async(request)
        .await
        .expect("the gateway completes the WebSocket handshake");
    // The pre-fix path answered 400 (stripped `Connection`/`Upgrade`) or 426
    // (no upgrade state) instead of switching protocols.
    assert_eq!(
        response.status(),
        axum::http::StatusCode::SWITCHING_PROTOCOLS,
        "the gateway must relay the dependency's 101, not reject the upgrade"
    );
    assert_eq!(
        response
            .headers()
            .get("sec-websocket-protocol")
            .and_then(|value| value.to_str().ok()),
        Some(SUBPROTOCOL),
        "the dependency's negotiated subprotocol must survive the gateway handoff"
    );

    let greeting = socket
        .next()
        .await
        .expect("the dependency sends its greeting frame")
        .expect("the greeting frame is valid");
    assert_eq!(
        greeting,
        ClientMessage::Text("headers:gateway-passthrough|Bearer gateway-session".into()),
        "end-to-end headers and the bearer credential reach the composed handler"
    );

    socket
        .send(ClientMessage::Text("frame-through-gateway".into()))
        .await
        .expect("send a frame through the gateway");
    let echo = socket
        .next()
        .await
        .expect("the dependency echoes the frame")
        .expect("the echo frame is valid");
    assert_eq!(
        echo,
        ClientMessage::Text("echo:frame-through-gateway".into())
    );

    socket.close(None).await.ok();
    server.abort();
    let _ = server.await;
}
