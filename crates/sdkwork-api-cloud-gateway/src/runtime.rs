use std::{
    collections::HashMap,
    error::Error as StdError,
    fmt,
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    body::{to_bytes, Body},
    extract::{ConnectInfo, State},
    http::{header, HeaderMap, HeaderValue, Method, Request, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
    Extension, Router,
};
use http_body_util::LengthLimitError;
#[cfg(feature = "foundation-appbase")]
use sdkwork_api_cloud_gateway_config::GatewayMode;
use sdkwork_api_cloud_gateway_config::GatewayRuntimeConfig;
use sdkwork_api_cloud_gateway_observability::{
    build_gateway_access_log_event, build_gateway_audit_log_event, describe_gateway_startup,
    GatewayAccessLogInput, GatewayAuditLogInput,
};
use sdkwork_api_cloud_gateway_registry::{
    route_protocol_for_surface, GatewayRouteRegistry, RouteDescriptor, RouteExecutionTarget,
    RouteVisibility,
};
use sdkwork_database_sqlx::DatabasePool;
use sdkwork_utils_rust::{SdkWorkProblemDetail, SdkWorkResultCode};
use sdkwork_web_bootstrap::{ApiModuleRegistry, WebModule};
use sdkwork_web_contract::HttpMethod;
use sdkwork_web_core::new_request_id;
use sdkwork_web_core::SecurityPolicy;
use serde_json::json;
use tower::ServiceExt;
use tracing::info;
use tracing::Instrument;

use crate::embedded_dependency_routes::EmbeddedDependencyRuntime;
use crate::{
    cors_dynamic, diagnostics, health,
    metrics::{escape_label_value, GatewayMetrics},
    openapi, policy, security, traffic, web_framework, GatewayRuntimeError,
};

#[derive(Clone, Copy, Debug)]
struct GatewayFailureClass(&'static str);

struct GatewayAuditLogEmitInput<'a> {
    category: &'a str,
    action: &'a str,
    reason: &'a str,
    scope: Option<&'a str>,
    status: StatusCode,
    method: &'a str,
    path: &'a str,
    headers: &'a HeaderMap,
}

#[derive(Clone)]
pub struct GatewayRuntime {
    config: GatewayRuntimeConfig,
    registry: GatewayRouteRegistry,
    embedded_routers: HashMap<String, Router>,
    composed_router: Option<Router>,
    cors: Arc<cors_dynamic::GatewayCorsPolicy>,
}

#[derive(Clone)]
pub(crate) struct GatewayState {
    pub(crate) config: GatewayRuntimeConfig,
    pub(crate) registry: GatewayRouteRegistry,
    pub(crate) embedded_routers: HashMap<String, Router>,
    pub(crate) composed_router: Option<Router>,
    pub(crate) metrics: GatewayMetrics,
    pub(crate) traffic: traffic::GatewayTrafficState,
    /// Static CORS floor plus the admin-managed overlay, shared by every
    /// request-path CORS decision.
    pub(crate) cors: Arc<cors_dynamic::GatewayCorsPolicy>,
}

/// Process-lifetime handles a gateway main drains after the HTTP listener's
/// graceful shutdown (for example the embedded IM realtime plane, per
/// `ADR-20260809-platform-gateway-realtime-hosting`).
#[derive(Default)]
pub struct GatewayShutdown {
    #[cfg(feature = "foundation-im-realtime")]
    realtime_plane: Option<session_gateway::GatewayEmbeddedRealtimePlane>,
    #[cfg(feature = "foundation-aiot-realtime")]
    aiot_runtime: Option<sdkwork_aiot_device_edge_runtime::DeviceEdgeRuntimeHandle>,
}

impl GatewayShutdown {
    #[cfg(feature = "foundation-im-realtime")]
    fn retain_realtime_plane(
        &mut self,
        plane: Option<session_gateway::GatewayEmbeddedRealtimePlane>,
    ) {
        self.realtime_plane = plane;
    }

    #[cfg(feature = "foundation-aiot-realtime")]
    fn retain_aiot_runtime(
        &mut self,
        runtime: Option<sdkwork_aiot_device_edge_runtime::DeviceEdgeRuntimeHandle>,
    ) {
        self.aiot_runtime = runtime;
    }

    /// Drains embedded realtime planes: marks the node draining, fences and
    /// releases client routes, shuts down link listeners and the cluster
    /// subscriber. The timeout comes from
    /// `SDKWORK_IM_SESSION_GATEWAY_DRAIN_TIMEOUT_SECS` (default 45s).
    pub async fn shutdown(self) {
        #[cfg(feature = "foundation-im-realtime")]
        if let Some(plane) = self.realtime_plane {
            let timeout = match session_gateway::resolve_session_gateway_drain_timeout() {
                Ok(timeout) => timeout,
                Err(error) => {
                    tracing::warn!(
                        target: "sdkwork.api.cloud_gateway",
                        %error,
                        "invalid realtime drain timeout; using default 45s"
                    );
                    Duration::from_secs(45)
                }
            };
            if let Err(error) = plane.shutdown(timeout).await {
                tracing::warn!(
                    target: "sdkwork.api.cloud_gateway",
                    %error,
                    "embedded IM realtime plane drain failed"
                );
            }
        }
        #[cfg(feature = "foundation-aiot-realtime")]
        if let Some(handle) = self.aiot_runtime {
            if let Err(error) = tokio::task::spawn_blocking(move || handle.shutdown()).await {
                tracing::warn!(
                    target: "sdkwork.api.cloud_gateway",
                    %error,
                    "embedded AIoT runtime shutdown task failed"
                );
            }
        }
    }
}

impl GatewayRuntime {
    pub fn new(config: GatewayRuntimeConfig) -> Result<Self, GatewayRuntimeError> {
        let registry = registry_for_config(&config);
        Self::with_registry_and_embedded_routers(config, registry, HashMap::new())
    }

    pub fn with_registry(
        config: GatewayRuntimeConfig,
        registry: GatewayRouteRegistry,
    ) -> Result<Self, GatewayRuntimeError> {
        Self::with_registry_and_embedded_routers(config, registry, HashMap::new())
    }

    pub fn with_registry_and_embedded_routers(
        config: GatewayRuntimeConfig,
        registry: GatewayRouteRegistry,
        embedded_routers: HashMap<String, Router>,
    ) -> Result<Self, GatewayRuntimeError> {
        validate_preflight(&config, &embedded_routers, false)?;

        let cors =
            cors_dynamic::GatewayCorsPolicy::new(web_framework::gateway_cors_policy(&config));
        Ok(Self {
            config,
            registry,
            embedded_routers,
            composed_router: None,
            cors,
        })
    }

    fn with_registry_and_composed_router(
        config: GatewayRuntimeConfig,
        registry: GatewayRouteRegistry,
        composed_router: Router,
    ) -> Result<Self, GatewayRuntimeError> {
        validate_preflight(&config, &HashMap::new(), true)?;
        let cors =
            cors_dynamic::GatewayCorsPolicy::new(web_framework::gateway_cors_policy(&config));
        let runtime = Self {
            config,
            registry,
            embedded_routers: HashMap::new(),
            composed_router: Some(composed_router),
            cors,
        };
        Ok(runtime)
    }

    /// Replaces the CORS policy snapshot (static floor + admin-managed overlay)
    /// before the router is assembled. The embedded runtime calls this so the
    /// edge layer, the response-header writer and the request-path pipeline all
    /// consult the same instance, which is also the instance the periodic scan
    /// refreshes.
    fn with_cors_policy(mut self, cors: Arc<cors_dynamic::GatewayCorsPolicy>) -> Self {
        self.cors = cors;
        self
    }

    pub fn router(self) -> Router {
        let config = self.config.clone();
        web_framework::finalize_gateway_router(&config, self.assemble_router())
    }

    fn assemble_router(self) -> Router {
        let summary = describe_gateway_startup(&self.config, &self.registry);
        info!(
            service_name = %summary.service_name,
            bind = %summary.bind,
            mode = ?summary.mode,
            route_count = summary.route_count,
            "starting sdkwork api gateway"
        );

        let uses_composed_host = self.composed_router.is_some();
        let cors =
            web_framework::gateway_cors_layer_with_policy(&self.config, Arc::clone(&self.cors));
        let metrics_enabled = self.config.observability.metrics_enabled;
        let metrics_path = metrics_route_path(self.config.observability.metrics_path.as_str());
        let diagnostics_enabled = self.config.diagnostics.enabled;
        let diagnostics_path = gateway_route_path(
            self.config.diagnostics.path.as_str(),
            "/internal/gateway/diagnostics",
        );
        let trusted_proxy_cidrs = self.config.security.trusted_proxy_cidrs.clone();
        let max_body_bytes = self.config.request.max_body_bytes;
        let traffic = traffic::GatewayTrafficState::from_config(
            &trusted_proxy_cidrs,
            self.config.traffic.redis_url.clone(),
            self.config.traffic.redis_key_prefix.clone(),
        );
        let state = Arc::new(GatewayState {
            config: self.config,
            registry: self.registry,
            embedded_routers: self.embedded_routers,
            composed_router: self.composed_router,
            metrics: GatewayMetrics::default(),
            traffic,
            cors: self.cors,
        });

        let mut router = Router::new()
            .route("/openapi/index.json", get(openapi::openapi_index))
            .fallback(gateway_fallback);
        if !uses_composed_host {
            router = router
                .route("/healthz", get(health::healthz))
                .route("/livez", get(health::livez))
                .route("/readyz", get(health::readyz))
                .route("/openapi.json", get(openapi::openapi_document));
        }
        if metrics_enabled && !uses_composed_host {
            router = router.route(metrics_path.as_str(), get(metrics_endpoint));
        }
        if diagnostics_enabled {
            router = router.route(
                diagnostics_path.as_str(),
                get(diagnostics::diagnostics_endpoint),
            );
        }

        let mut router = router
            .layer(middleware::from_fn_with_state(
                state.clone(),
                traffic_middleware,
            ))
            .layer(middleware::from_fn_with_state(
                state.clone(),
                security_middleware,
            ))
            // Streaming request body limit: rejects oversized requests from
            // Content-Length and truncates the stream without buffering the
            // whole body, so large uploads never allocate O(max_body_bytes)
            // per in-flight request.
            .layer(tower_http::limit::RequestBodyLimitLayer::new(
                max_body_bytes,
            ))
            .with_state(state);

        router = router.layer(cors);

        router
    }
}

impl fmt::Debug for GatewayRuntime {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GatewayRuntime")
            .field("service", &self.config.service.name)
            .field("mode", &self.config.mode)
            .field(
                "embedded_routers",
                &self.embedded_routers.keys().collect::<Vec<_>>(),
            )
            .field("composed_router", &self.composed_router.is_some())
            .finish()
    }
}

pub async fn build_sdkwork_api_cloud_gateway_router(
    config: GatewayRuntimeConfig,
) -> Result<Router, GatewayRuntimeError> {
    #[cfg(not(feature = "foundation-appbase"))]
    {
        let _ = config;
        return Err(GatewayRuntimeError::ApiAssemblyComposition {
            message: "foundation-appbase is required to host authenticated platform APIs"
                .to_owned(),
        });
    }

    #[cfg(feature = "foundation-appbase")]
    {
        let (router, runtime) = build_embedded_router(config).await?;
        Ok(router.layer(Extension(Arc::new(runtime))))
    }
}

/// Core embedded gateway assembly: database bootstrap, dependency
/// contributions, exact route registry, composed Web Framework host, and the
/// assembled gateway router. Returns the retained dependency runtime so the
/// caller owns mounting the `Extension` that keeps it alive.
#[cfg(feature = "foundation-appbase")]
async fn build_embedded_router(
    config: GatewayRuntimeConfig,
) -> Result<(Router, EmbeddedDependencyRuntime), GatewayRuntimeError> {
    let pool = crate::embedded_database_bootstrap::bootstrap_embedded_databases(&config)
        .await?
        .ok_or_else(|| GatewayRuntimeError::DatabasePoolBootstrap {
            message: "the embedded cloud gateway requires a process-shared PostgreSQL pool"
                .to_owned(),
        })?;
    // DATABASE_FRAMEWORK_SPEC §4.3 steps 3-6: discover every enabled
    // dependency surface's database module and run its lifecycle bootstrap
    // before the owner assemblies compose. Failures fail closed.
    crate::embedded_database_bootstrap::discover_and_bootstrap_embedded_database_modules(
        &config, &pool, false, false,
    )
    .await?;
    let audiences = gateway_iam_allowed_audiences_with_enabled_installations(&pool).await?;
    let mut dependency_bootstrap =
        crate::embedded_dependency_routes::bootstrap_embedded_dependency_contributions_with_iam_audiences(
            &config,
            &pool,
            &audiences,
        )
        .await?;
    let registry = exact_registry_for_modules(&config, &dependency_bootstrap.modules)?;
    // API_ASSEMBLY_SPEC §4.1.1: compose every embedded dependency contribution
    // through the Web Framework module registry. Duplicate module
    // registrations are ignored (first registration wins) so free composition
    // of route modules stays idempotent; cross-owner route collisions still
    // fail closed inside try_compose.
    let mut module_registry = ApiModuleRegistry::new();
    module_registry.add_modules(dependency_bootstrap.modules);
    // CORS settings management is not mounted here.
    //
    // The gateway is a host: it composes and serves APIs other applications own
    // and owns no business API authority of its own
    // (SDK_WORKSPACE_GENERATION_SPEC.md). The management API lives in
    // `sdkwork-settings` (`/backend/v3/api/settings/system/cors/settings`), which
    // also owns the stored policy; the console reaches it through that
    // application's backend SDK.
    //
    // Policy enforcement stays here: `cors_dynamic::GatewayCorsPolicy` implements
    // the framework `DynamicCorsPolicySource` SPI and applies the stored row on
    // every process, which is the host's job (CORS_SPEC.md layer 3).
    for duplicate in module_registry.ignored_duplicates() {
        tracing::warn!(
            target: "sdkwork.api.cloud_gateway",
            owner = duplicate,
            "cloud gateway ignored duplicate module registration"
        );
    }
    let mut composed = module_registry
        .try_compose("SDKWork Platform API")
        .map_err(|message| GatewayRuntimeError::ApiAssemblyComposition { message })?;
    let framework_manifest = composed.route_manifest.clone();
    let audience_refs = audiences.iter().map(String::as_str).collect::<Vec<_>>();
    let iam_resolver = sdkwork_iam_web_adapter::iam_web_request_context_resolver_from_database_pool_for_audiences_without_deploy_admission(
        pool.clone(),
        audience_refs.as_slice(),
    )
    .await
    .map_err(|message| GatewayRuntimeError::ApiAssemblyComposition { message })?;
    // API_SPEC §827: open-api API-key credentials resolve tenant/organization/
    // user from the validated key record. Cloud Router issues its vendor keys
    // into `iam_gateway_api_key` (HMAC-SHA256, peppered), which the platform
    // resolver does not know about; the wrapper adds that channel and delegates
    // every other credential channel unchanged (APPLICATION_GATEWAY_SPEC §2.3).
    #[cfg(not(feature = "foundation-deployments"))]
    if config.deploy_app.enabled {
        return Err(GatewayRuntimeError::ApiAssemblyComposition {
            message: "deployApp requires the Deploy repository surface".into(),
        });
    }
    if config.deploy_app.enabled
        && config.deploy_app.required_claims.iter().any(|c| {
            !matches!(
                c.as_str(),
                "token_type" | "token_version" | "exp" | "iss" | "aud"
            )
        })
    {
        return Err(GatewayRuntimeError::ApiAssemblyComposition {
            message:
                "deployApp.requiredClaims must be a subset of the deploy-token structural claims"
                    .into(),
        });
    }
    #[allow(unused_mut)]
    let mut admission: Option<Arc<dyn sdkwork_web_core::DeployAppPolicy>> = None;
    #[allow(unused_mut)]
    let mut admission_tasks: Option<(
        tokio::task::JoinHandle<()>,
        tokio::task::JoinHandle<()>,
    )> = None;
    #[cfg(feature = "foundation-deployments")]
    if config.deploy_app.enabled {
        config
            .deploy_app
            .validate()
            .map_err(|message| GatewayRuntimeError::ApiAssemblyComposition { message })?;
        let (policy, expire, listener) =
            deploy_app_cache(&config, &pool, &framework_manifest).await?;
        admission = Some(policy);
        admission_tasks = Some((expire, listener));
    }
    let resolver = crate::vendor_open_api_auth::wrap_gateway_api_key_resolver(
        &config,
        pool.as_postgres().cloned().map(std::sync::Arc::new),
        iam_resolver.clone(),
    );
    #[cfg_attr(not(feature = "foundation-im-realtime"), allow(unused_mut))]
    let mut public_path_prefixes = vec!["/openapi/index.json".to_owned()];
    #[cfg(feature = "foundation-im-realtime")]
    {
        // The embedded IM realtime plane serves its WebSocket upgrade outside
        // the Web Framework interceptor pipeline and authenticates in-band (the
        // first `auth.init` frame), so the upgrade request carries no platform
        // credential; the path must be public or the 101 is rejected (mirrors
        // the IM standalone gateway's im_service_public_path_prefixes). Other
        // realtime surfaces keep their declared route auth: the agents
        // `/app/v3/api/ai/realtime/ws` handshake is dual-token authenticated
        // before the upgrade, and only its device socket is declared public by
        // the owner assembly's own route manifest.
        public_path_prefixes.push("/im/v3/api/realtime/ws".to_owned());
    }
    let open_api_prefixes = config
        .dependency_surfaces
        .iter()
        .filter(|surface| normalized_surface_name(surface.surface.as_str()) == "open")
        .map(|surface| surface.api_prefix.clone())
        .collect();
    // The vendor-compatibility prefixes carry an upstream protocol's own request
    // vocabulary, so their top-level JSON keys are payload rather than SDKWork
    // context selectors. Declaring them keeps the framework's client-context guard
    // from buffering a model prompt — the guard reads the whole body, and reading
    // it is the one step in the request path that can strand a large payload
    // before the dependent service ever sees it.
    let external_protocol_prefixes = crate::vendor_open_api_auth::vendor_open_api_prefixes(&config);
    let framework =
        sdkwork_iam_web_adapter::build_web_framework_builder_with_open_api_prefixes_and_external_protocols(
            resolver,
            framework_manifest.clone(),
            public_path_prefixes,
            open_api_prefixes,
            external_protocol_prefixes,
        );
    let mut framework = if config.deploy_app.enabled {
        framework
            .credential_verifier(
                sdkwork_iam_web_adapter::IamDeployPairValidator::with_resolver(
                    config.deploy_app.trusted_issuers.clone(),
                    iam_resolver.clone(),
                ),
            )
            .deploy_credential_validator(
                sdkwork_iam_web_adapter::IamDeployPairValidator::with_resolver(
                    config.deploy_app.trusted_issuers.clone(),
                    iam_resolver.clone(),
                ),
            )
            .operation_admission(
                admission
                    .clone()
                    .ok_or_else(|| GatewayRuntimeError::ApiAssemblyComposition {
                        message: "deployApp requires the Deploy repository surface".into(),
                    })?,
                config.deploy_app.trusted_issuers.clone(),
            )
    } else {
        framework
    };
    // The platform Web Framework rate-limits every request before the route
    // runs, one bucket per `tenant|credential|anonymous` + path key, and its
    // production posture fixes 120 requests / 60 s. That stage is not visible
    // in this configuration file and cannot be tuned from it, so the gateway
    // resolves the policy itself from `[traffic]` (manifest-declared tiers keep
    // their own contract). Without this the configured token buckets are not
    // the binding limit and a list/batch client 429s on its 121st request.
    framework = framework.rate_limit_resolver(std::sync::Arc::new(
        crate::web_rate_limit::GatewayRateLimitPolicyResolver::from_config(&config.traffic),
    ));
    if is_production_like_environment(&config) {
        let postgres_pool = pool.as_postgres().cloned().ok_or_else(|| {
            GatewayRuntimeError::ApiAssemblyComposition {
                message: "production-like Web Framework requires PostgreSQL IAM audit storage"
                    .to_owned(),
            }
        })?;
        let redis_url = required_gateway_web_redis_url()?;
        let store_prefix = "sdkwork:api-cloud-gateway:web";
        framework = framework
            .rate_limit_store(
                sdkwork_web_bootstrap::shared_rate_limit_store(
                    &redis_url,
                    format!("{store_prefix}:rate-limit"),
                )
                .map_err(web_framework_dependency_error)?,
            )
            .idempotency_store(
                sdkwork_web_bootstrap::shared_idempotency_store(
                    &redis_url,
                    format!("{store_prefix}:idempotency"),
                )
                .map_err(web_framework_dependency_error)?,
            )
            .concurrent_admission_store(
                sdkwork_web_bootstrap::shared_concurrent_admission_store(
                    &redis_url,
                    format!("{store_prefix}:concurrent-admission"),
                )
                .map_err(web_framework_dependency_error)?,
            )
            .audit_emitter(std::sync::Arc::new(
                sdkwork_iam_web_adapter::IamAuditEmitter::new(
                    postgres_pool.clone(),
                    "sdkwork-api-cloud-gateway",
                    config.service.environment.as_str(),
                ),
            ))
            .security_event_emitter(std::sync::Arc::new(
                sdkwork_iam_web_adapter::IamSecurityEventEmitter::new(
                    postgres_pool,
                    config.service.environment.as_str(),
                ),
            ));
        composed.readiness_check =
            std::sync::Arc::new(sdkwork_web_bootstrap::CompositeReadinessCheck::new(vec![
                composed.readiness_check.clone(),
                std::sync::Arc::new(
                    sdkwork_web_bootstrap::RedisReadinessCheck::new(&redis_url)
                        .map_err(web_framework_dependency_error)?,
                ),
            ]));
    }
    // Admin-managed CORS overlay. One instance feeds the edge layer, the
    // response-header writer and the request-path pipeline; the periodic scan
    // swaps its snapshot in place, so an operator change is visible without a
    // restart. Non-PostgreSQL assemblies keep the static floor only.
    let cors = cors_dynamic::GatewayCorsPolicy::new(web_framework::gateway_cors_policy(&config));
    if config.cors.dynamic.enabled {
        match pool.as_postgres().cloned() {
            Some(postgres_pool) => {
                let scope = cors_dynamic::CorsPolicyScope::from_config(&config);
                // Apply a save on the next request (notification), and keep the
                // periodic scan as the convergence fallback.
                cors.spawn_change_listener(postgres_pool.clone(), scope.clone());
                cors.spawn_refresher(postgres_pool, scope);
            }
            None => {
                tracing::warn!(
                    target: "sdkwork.api.cloud_gateway",
                    "admin-managed CORS policy scan disabled: the embedded runtime has no PostgreSQL pool"
                );
            }
        }
    }
    // Embedded dependency routers were assembled with their own static
    // `SecurityPolicy`, so they would otherwise validate an `Origin` against a
    // policy that never saw the console-managed origins. Registering the live
    // source process-wide lets every mounted layer consult it
    // (`WEB_FRAMEWORK_SPEC.md` §12: one origin set for the whole assembly).
    sdkwork_web_core::set_process_cors_policy_source(cors.clone());
    let dynamic_cors_source: Arc<dyn sdkwork_web_core::DynamicCorsPolicySource> = cors.clone();
    let framework = framework.dynamic_cors_policy_source(dynamic_cors_source);
    // The IAM adapter assembles a production framework with
    // `production_defaults()`, whose 30-second request budget is the platform's
    // request/response default. This gateway also relays the OpenAI-compatible
    // `open-api` surface, where a buffered non-streaming completion routinely
    // exceeds 30 seconds; the platform default aborted it and answered
    // `408` / `40801`, which callers saw as a failed chat completion. The
    // gateway therefore declares its own budget explicitly (longer than the
    // Cloud Router relay budget, shorter than the edge read timeout).
    let framework =
        framework.request_timeout(std::time::Duration::from_secs(config.request.timeout_secs));
    #[cfg(feature = "foundation-deployments")]
    let public =
        sdkwork_api_deployments_assembly::public_domain_verification_file_router_with_pool(
            pool.clone(),
        )
        .await
        .map_err(|message| GatewayRuntimeError::EmbeddedRouterBuild {
            service_id: "sdkwork-deployments".to_owned(),
            message,
        })?;
    #[cfg(feature = "foundation-deployments")]
    let hosted = composed.with_anonymous_routes(framework, public);
    #[cfg(not(feature = "foundation-deployments"))]
    let hosted = composed.with_framework_builder(framework);

    let bridge_config = config.clone();
    let router = GatewayRuntime::with_registry_and_composed_router(config, registry, hosted.router)
        .map(|runtime| {
            runtime
                .with_cors_policy(Arc::clone(&cors))
                .assemble_router()
        })?
        .layer(axum::middleware::from_fn(
            crate::dependency_error_observer::observe_dependency_server_errors,
        ));
    // The composed dependency wire publishes `Authorization: Bearer <credential>`
    // while the framework profile it was composed into reads `X-API-Key`; the
    // bridge presents the published header canonically for those prefixes only.
    let router = crate::web_framework::attach_vendor_credential_bridge(&bridge_config, router);
    let router = router.merge(hosted.anonymous_router);
    if let Some((expire, listener)) = admission_tasks {
        dependency_bootstrap
            .runtime
            .retain_deploy_app_tasks(expire, listener);
    }
    Ok((router, dependency_bootstrap.runtime))
}

#[cfg_attr(
    not(feature = "foundation-deployments"),
    allow(dead_code, unused_variables)
)]
async fn deploy_app_cache(
    config: &GatewayRuntimeConfig,
    pool: &DatabasePool,
    current: &sdkwork_web_core::HttpRouteManifest,
) -> Result<
    (
        Arc<dyn sdkwork_web_core::DeployAppPolicy>,
        tokio::task::JoinHandle<()>,
        tokio::task::JoinHandle<()>,
    ),
    GatewayRuntimeError,
> {
    #[cfg(not(feature = "foundation-deployments"))]
    return Err(GatewayRuntimeError::ApiAssemblyComposition {
        message: "deployApp requires the Deploy repository surface".into(),
    });
    #[cfg(feature = "foundation-deployments")]
    {
        let source =
            sdkwork_api_deployments_assembly::DeploymentsAdmissionSource::from_database_pool(pool)
                .map_err(|message| GatewayRuntimeError::ApiAssemblyComposition { message })?;
        let admission_config = sdkwork_web_bootstrap::DeployAppAdmissionConfig {
            environment: config.service.environment.clone(),
            refresh_seconds: config.deploy_app.refresh_interval_seconds,
            cache_capacity: config.deploy_app.cache_capacity,
            redis_url: std::env::var("SDKWORK_API_CLOUD_GATEWAY_WEB_REDIS_URL")
                .ok()
                .filter(|url| !url.trim().is_empty()),
        };
        let admission = sdkwork_web_bootstrap::build_deploy_app_admission(
            Arc::new(source),
            current.clone(),
            admission_config,
        )
        .await
        .map_err(|message| GatewayRuntimeError::ApiAssemblyComposition { message })?;
        Ok((admission.policy, admission.expire, admission.listener))
    }
}

fn is_production_like_environment(config: &GatewayRuntimeConfig) -> bool {
    // Demo (ENVIRONMENT_SPEC §5.1) is an isolated customer-showcase tier with
    // the relaxed showcase posture, so it is deliberately NOT production-like.
    matches!(
        config
            .service
            .environment
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "staging" | "production" | "prod"
    )
}

fn gateway_iam_allowed_audiences() -> Result<Vec<String>, GatewayRuntimeError> {
    let raw = std::env::var("SDKWORK_API_CLOUD_GATEWAY_IAM_ALLOWED_AUDIENCES")
        .unwrap_or_else(|_| "sdkwork-api-cloud-gateway".to_owned());
    let mut audiences = raw
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    audiences.sort();
    audiences.dedup();
    if audiences.is_empty() {
        return Err(GatewayRuntimeError::ApiAssemblyComposition {
            message: "SDKWORK_API_CLOUD_GATEWAY_IAM_ALLOWED_AUDIENCES must contain at least one application id"
                .to_owned(),
        });
    }
    Ok(audiences)
}

/// Effective credential audience of every enabled installation.
///
/// `COALESCE` mirrors `resolve_access_token_app_id`: an installation linked to a
/// deploy application is identified by that anchor, an unlinked legacy
/// installation by its own registration id.
const ENABLED_INSTALLATION_AUDIENCE_SQL: &str =
    "SELECT COALESCE(NULLIF(BTRIM(deploy_application_id), ''), app_id) \
     FROM iam_application_installation WHERE status = 'enabled' ORDER BY 1";

/// Merges the enabled tenant installation inventory into the configured
/// audience allow-list.
///
/// `SDKWORK_API_CLOUD_GATEWAY_IAM_ALLOWED_AUDIENCES` remains the operator-owned
/// baseline (platform authorities and first-party clients), but tenant
/// applications are registered in the IAM database at runtime. Requiring every
/// registration to wait for a manual environment edit let enabled applications
/// silently fail every authenticated call with `40103` (the startup diagnostic
/// reported hundreds of drifted apps in production). The installation status is
/// already the authoritative lifecycle fence, so every enabled installation's
/// effective credential audience is admitted alongside the configured list.
fn merge_gateway_iam_allowed_audiences(
    mut audiences: Vec<String>,
    enabled_app_ids: &[String],
) -> Vec<String> {
    audiences.extend(enabled_app_ids.iter().cloned());
    audiences.sort();
    audiences.dedup();
    audiences
}

async fn gateway_iam_allowed_audiences_with_enabled_installations(
    pool: &DatabasePool,
) -> Result<Vec<String>, GatewayRuntimeError> {
    let audiences = gateway_iam_allowed_audiences()?;
    let Some(pg) = pool.as_postgres() else {
        return Ok(audiences);
    };
    match sqlx::query_scalar::<_, String>(ENABLED_INSTALLATION_AUDIENCE_SQL)
        .fetch_all(pg)
        .await
    {
        Ok(enabled_app_ids) => {
            let merged = merge_gateway_iam_allowed_audiences(audiences, &enabled_app_ids);
            tracing::info!(
                target: "sdkwork.api.cloud_gateway",
                enabled_installations = enabled_app_ids.len(),
                allowed_audiences = merged.len(),
                "included enabled IAM installation audiences in the gateway audience allow-list"
            );
            Ok(merged)
        }
        Err(error) => {
            tracing::warn!(
                target: "sdkwork.api.cloud_gateway",
                %error,
                "could not load enabled IAM installation audiences; using only SDKWORK_API_CLOUD_GATEWAY_IAM_ALLOWED_AUDIENCES"
            );
            Ok(audiences)
        }
    }
}

fn required_gateway_web_redis_url() -> Result<String, GatewayRuntimeError> {
    std::env::var("SDKWORK_API_CLOUD_GATEWAY_WEB_REDIS_URL")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| GatewayRuntimeError::ApiAssemblyComposition {
            message:
                "production-like Web Framework requires SDKWORK_API_CLOUD_GATEWAY_WEB_REDIS_URL"
                    .to_owned(),
        })
}

fn web_framework_dependency_error(error: impl std::fmt::Display) -> GatewayRuntimeError {
    GatewayRuntimeError::ApiAssemblyComposition {
        message: format!("failed to configure Web Framework dependency: {error}"),
    }
}

/// Builds the embedded gateway router together with process-lifetime shutdown
/// handles so a gateway main can drain embedded surfaces (for example the IM
/// realtime plane) after the HTTP listener's graceful shutdown. Requires both
/// `foundation-appbase` and `foundation-im-realtime`.
#[cfg(any(
    all(feature = "foundation-appbase", feature = "foundation-im-realtime"),
    feature = "foundation-aiot-realtime"
))]
pub async fn build_sdkwork_api_cloud_gateway_router_with_embedded_realtime(
    config: GatewayRuntimeConfig,
) -> Result<(Router, GatewayShutdown), GatewayRuntimeError> {
    let (router, mut runtime) = build_embedded_router(config).await?;
    let mut shutdown = GatewayShutdown::default();
    #[cfg(feature = "foundation-im-realtime")]
    shutdown.retain_realtime_plane(runtime.take_realtime_plane());
    #[cfg(feature = "foundation-aiot-realtime")]
    shutdown.retain_aiot_runtime(runtime.take_aiot_runtime());
    Ok((router.layer(Extension(Arc::new(runtime))), shutdown))
}

pub fn build_sdkwork_api_cloud_gateway_router_with_registry(
    config: GatewayRuntimeConfig,
    registry: GatewayRouteRegistry,
) -> Result<Router, GatewayRuntimeError> {
    GatewayRuntime::with_registry(config, registry).map(GatewayRuntime::router)
}

pub fn build_sdkwork_api_cloud_gateway_router_with_embedded_routers<I, K>(
    config: GatewayRuntimeConfig,
    embedded_routers: I,
) -> Result<Router, GatewayRuntimeError>
where
    I: IntoIterator<Item = (K, Router)>,
    K: Into<String>,
{
    let embedded_routers = embedded_routers
        .into_iter()
        .map(|(service_id, router)| (service_id.into(), router))
        .collect::<HashMap<_, _>>();
    let registry = registry_for_config(&config);
    GatewayRuntime::with_registry_and_embedded_routers(config, registry, embedded_routers)
        .map(GatewayRuntime::router)
}

#[cfg(feature = "foundation-appbase")]
pub async fn build_sdkwork_api_cloud_gateway_router_with_embedded_appbase(
    mut config: GatewayRuntimeConfig,
) -> Result<Router, GatewayRuntimeError> {
    config.mode = GatewayMode::Embedded;
    build_sdkwork_api_cloud_gateway_router(config).await
}

async fn metrics_endpoint(State(state): State<Arc<GatewayState>>) -> Response {
    let mut body = state.metrics.render(state.config.service.name.as_str());
    body.push_str(
        "# HELP sdkwork_api_cloud_gateway_rate_limit_redis_fallbacks_total Rate-limit decisions that fell back to in-process buckets because the Redis backend was unreachable.\n",
    );
    body.push_str("# TYPE sdkwork_api_cloud_gateway_rate_limit_redis_fallbacks_total counter\n");
    body.push_str(&format!(
        "sdkwork_api_cloud_gateway_rate_limit_redis_fallbacks_total{{service=\"{}\"}} {}\n",
        escape_label_value(state.config.service.name.as_str()),
        state.traffic.redis_fallback_count()
    ));
    let cors = state.cors.metrics();
    body.push_str(&format!(
        "# HELP sdkwork_api_cloud_gateway_cors_policy_refresh_total Admin-managed CORS policy scan attempts.\n# TYPE sdkwork_api_cloud_gateway_cors_policy_refresh_total counter\nsdkwork_api_cloud_gateway_cors_policy_refresh_total{{service=\"{service}\"}} {attempts}\n",
        service = escape_label_value(state.config.service.name.as_str()),
        attempts = cors.attempts
    ));
    body.push_str(&format!(
        "# HELP sdkwork_api_cloud_gateway_cors_policy_refresh_failures_total Admin-managed CORS policy scan failures.\n# TYPE sdkwork_api_cloud_gateway_cors_policy_refresh_failures_total counter\nsdkwork_api_cloud_gateway_cors_policy_refresh_failures_total{{service=\"{service}\"}} {failures}\n",
        service = escape_label_value(state.config.service.name.as_str()),
        failures = cors.failures
    ));
    body.push_str(&format!(
        "# HELP sdkwork_api_cloud_gateway_cors_policy_version Currently applied admin-managed CORS policy version.\n# TYPE sdkwork_api_cloud_gateway_cors_policy_version gauge\nsdkwork_api_cloud_gateway_cors_policy_version{{service=\"{service}\"}} {version}\n",
        service = escape_label_value(state.config.service.name.as_str()),
        version = cors.applied_version
    ));
    body.push_str(&format!(
        "# HELP sdkwork_api_cloud_gateway_cors_policy_dynamic_origins Admin-managed CORS origins in the current snapshot.\n# TYPE sdkwork_api_cloud_gateway_cors_policy_dynamic_origins gauge\nsdkwork_api_cloud_gateway_cors_policy_dynamic_origins{{service=\"{service}\"}} {origins}\n",
        service = escape_label_value(state.config.service.name.as_str()),
        origins = cors.dynamic_origins
    ));
    Response::builder()
        .status(StatusCode::OK)
        .header(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )
        .body(Body::from(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn apply_configured_secure_response_headers(state: &GatewayState, response: Response) -> Response {
    security::apply_secure_response_headers(&state.config.security, false, response)
}

fn apply_gateway_cors_headers(
    state: &GatewayState,
    request_headers: &HeaderMap,
    response: &mut Response,
) {
    let origin = request_headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok());
    // Borrow the live snapshot instead of cloning the policy: the snapshot
    // already carries the static floor, the registered console and sub-domain
    // rules and the admin-managed origins, so the writer emits exactly what the
    // current scan published.
    let snapshot = state.cors.snapshot();
    SecurityPolicy::apply_cors_policy_headers_from_origin(snapshot.policy(), origin, response);
}

async fn security_middleware(
    State(state): State<Arc<GatewayState>>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_string();
    let instance = format!("{} {}", method.as_str(), path.as_str());
    let headers = request.headers().clone();
    let inspection = match security::validate_request(&state.config.security, &request) {
        Ok(inspection) => inspection,
        Err(rejection) => {
            for event in rejection.events() {
                state.metrics.record_security_event(
                    state.config.service.name.as_str(),
                    event.kind,
                    event.action,
                    event.rule,
                );
            }
            if rejection.events().is_empty() {
                emit_audit_log(
                    state.as_ref(),
                    GatewayAuditLogEmitInput {
                        category: "security",
                        action: "reject",
                        reason: rejection.title,
                        scope: None,
                        status: rejection.status,
                        method: method.as_str(),
                        path: path.as_str(),
                        headers: &headers,
                    },
                );
            } else {
                for event in rejection.events() {
                    emit_audit_log(
                        state.as_ref(),
                        GatewayAuditLogEmitInput {
                            category: "security",
                            action: event.action,
                            reason: security_audit_reason(event),
                            scope: Some(event.rule),
                            status: rejection.status,
                            method: method.as_str(),
                            path: path.as_str(),
                            headers: &headers,
                        },
                    );
                }
            }
            let mut response = problem_response_with_request_headers(
                rejection.status,
                rejection.title,
                rejection.detail.as_str(),
                request.headers(),
                instance.as_str(),
            );
            rejection.apply_headers(response.headers_mut());
            apply_gateway_cors_headers(state.as_ref(), &headers, &mut response);
            return apply_configured_secure_response_headers(state.as_ref(), response);
        }
    };

    for event in inspection.events() {
        state.metrics.record_security_event(
            state.config.service.name.as_str(),
            event.kind,
            event.action,
            event.rule,
        );
    }

    let (request, waf_body_events) = match security::inspect_json_body(
        &state.config.security,
        request,
        state.config.request.max_body_bytes,
    )
    .await
    {
        Ok((request, events)) => (request, events),
        Err(rejection) => {
            for event in rejection.events() {
                state.metrics.record_security_event(
                    state.config.service.name.as_str(),
                    event.kind,
                    event.action,
                    event.rule,
                );
                emit_audit_log(
                    state.as_ref(),
                    GatewayAuditLogEmitInput {
                        category: "security",
                        action: event.action,
                        reason: security_audit_reason(event),
                        scope: Some(event.rule),
                        status: rejection.status,
                        method: method.as_str(),
                        path: path.as_str(),
                        headers: &headers,
                    },
                );
            }
            let mut response = problem_response_with_request_headers(
                rejection.status,
                rejection.title,
                rejection.detail.as_str(),
                &headers,
                instance.as_str(),
            );
            rejection.apply_headers(response.headers_mut());
            apply_gateway_cors_headers(state.as_ref(), &headers, &mut response);
            return apply_configured_secure_response_headers(state.as_ref(), response);
        }
    };
    for event in &waf_body_events {
        state.metrics.record_security_event(
            state.config.service.name.as_str(),
            event.kind,
            event.action,
            event.rule,
        );
    }

    let mut response = next.run(request).await;
    inspection.apply_headers(response.headers_mut());
    for event in inspection.events().iter().chain(waf_body_events.iter()) {
        emit_audit_log(
            state.as_ref(),
            GatewayAuditLogEmitInput {
                category: "security",
                action: event.action,
                reason: security_audit_reason(event),
                scope: Some(event.rule),
                status: response.status(),
                method: method.as_str(),
                path: path.as_str(),
                headers: &headers,
            },
        );
    }
    apply_configured_secure_response_headers(state.as_ref(), response)
}

async fn traffic_middleware(
    State(state): State<Arc<GatewayState>>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_string();
    let instance = format!("{} {}", method.as_str(), path.as_str());
    let span = request_span(&state.config, &request);
    let _span_guard = span.enter();
    let service_id = state
        .registry
        .resolve(method.as_str(), path.as_str())
        .map(|route| route.service_id.clone());
    // The socket peer is the only unspoofable client identity: rate-limit rules
    // keyed by `client-ip` use it, and only honour `X-Forwarded-For` when this
    // peer is a configured trusted proxy.
    let peer_ip = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|connect_info| connect_info.0.ip());
    let permit = match state
        .traffic
        .acquire(
            &state.config.traffic,
            path.as_str(),
            service_id.as_deref(),
            request.headers(),
            peer_ip,
        )
        .await
    {
        Ok(permit) => permit,
        Err(rejection) => {
            state.metrics.record_traffic_rejection(
                state.config.service.name.as_str(),
                rejection.kind,
                rejection.scope.as_str(),
                rejection.status,
            );
            emit_audit_log(
                state.as_ref(),
                GatewayAuditLogEmitInput {
                    category: "traffic",
                    action: "reject",
                    reason: rejection.kind,
                    scope: Some(rejection.scope.as_str()),
                    status: rejection.status,
                    method: method.as_str(),
                    path: path.as_str(),
                    headers: request.headers(),
                },
            );
            let mut response = problem_response_with_request_headers(
                rejection.status,
                rejection.title,
                rejection.detail.as_str(),
                request.headers(),
                instance.as_str(),
            );
            rejection.apply_headers(response.headers_mut());
            apply_gateway_cors_headers(state.as_ref(), request.headers(), &mut response);
            return apply_configured_secure_response_headers(state.as_ref(), response);
        }
    };

    let mut response = next.run(request).instrument(span.clone()).await;
    permit.apply_headers(response.headers_mut());
    response
}

/// Structured request span when `observability.tracingEnabled` is on. The
/// span carries method, path, request id, and the W3C trace id so access and
/// audit events stay correlated across the request lifecycle.
fn request_span(config: &GatewayRuntimeConfig, request: &Request<Body>) -> tracing::Span {
    if !config.observability.tracing_enabled {
        return tracing::Span::none();
    }
    let request_id = request_id_for_headers(request.headers());
    let trace_id = trace_id_for_headers(request.headers());
    let span = tracing::info_span!(
        "sdkwork_gateway_request",
        method = %request.method(),
        path = %request.uri().path(),
        request_id = %request_id,
        trace_id = ?trace_id,
    );
    span
}

async fn gateway_fallback(
    State(state): State<Arc<GatewayState>>,
    request: Request<Body>,
) -> Response {
    let method = request.method().clone();
    let uri = request.uri().clone();
    let headers = request.headers().clone();
    let path = uri.path().to_string();
    let instance = format!("{} {}", method.as_str(), path.as_str());
    if crate::comments_proxy::is_comments_path(path.as_str()) {
        let response = crate::comments_proxy::proxy_comments_request(request).await;
        record_unmatched_metrics(state.as_ref(), method.as_str(), &response);
        emit_access_log(
            state.as_ref(),
            None,
            method.as_str(),
            path.as_str(),
            &response,
            &headers,
        );
        return response;
    }
    let descriptor = state
        .registry
        .resolve(method.as_str(), path.as_str())
        .cloned();
    let started_at = Instant::now();

    match descriptor {
        Some(route) if route.execution_target == RouteExecutionTarget::Dependency => {
            let policy_decision = match policy::evaluate_request(
                &state.config.policy,
                &route,
                method.as_str(),
                path.as_str(),
                &headers,
            ) {
                Ok(decision) => decision,
                Err(rejection) => {
                    let response = policy_rejection_response(
                        state.as_ref(),
                        rejection,
                        method.as_str(),
                        path.as_str(),
                        &headers,
                    );
                    record_gateway_request(
                        state.as_ref(),
                        &route,
                        method.as_str(),
                        response.status(),
                    );
                    record_gateway_request_duration(
                        state.as_ref(),
                        &route,
                        method.as_str(),
                        response.status(),
                        started_at.elapsed(),
                    );
                    emit_access_log(
                        state.as_ref(),
                        Some(&route),
                        method.as_str(),
                        path.as_str(),
                        &response,
                        &headers,
                    );
                    return response;
                }
            };

            let mut response = route_dependency_request(
                state.clone(),
                route.clone(),
                request,
                policy_decision.clone(),
            )
            .await;
            apply_policy_dry_run_events(
                state.as_ref(),
                &policy_decision,
                method.as_str(),
                path.as_str(),
                &headers,
                &mut response,
            );
            record_gateway_request(state.as_ref(), &route, method.as_str(), response.status());
            record_gateway_request_duration(
                state.as_ref(),
                &route,
                method.as_str(),
                response.status(),
                started_at.elapsed(),
            );
            emit_access_log(
                state.as_ref(),
                Some(&route),
                method.as_str(),
                path.as_str(),
                &response,
                &headers,
            );
            response
        }
        Some(route) => {
            let response = mark_failure_class(
                problem_response_with_request_headers(
                    StatusCode::NOT_IMPLEMENTED,
                    "gateway_route_not_implemented",
                    "the matched route is owned by the gateway but no handler is registered",
                    &headers,
                    instance.as_str(),
                ),
                "gateway_route_not_implemented",
            );
            record_gateway_request(state.as_ref(), &route, method.as_str(), response.status());
            record_gateway_request_duration(
                state.as_ref(),
                &route,
                method.as_str(),
                response.status(),
                started_at.elapsed(),
            );
            emit_access_log(
                state.as_ref(),
                Some(&route),
                method.as_str(),
                path.as_str(),
                &response,
                &headers,
            );
            response
        }
        None => {
            if let Some(router) = state.composed_router.clone() {
                return match router.oneshot(request).await {
                    Ok(response) => response,
                    Err(error) => {
                        tracing::error!(
                            error = %error,
                            path = path.as_str(),
                            "composed API host failed"
                        );
                        problem_response_with_instance(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "composed_api_host_error",
                            "An internal error occurred",
                            instance.as_str(),
                        )
                    }
                };
            }
            if let Some(surface) = declared_surface_for_path(&state.config, path.as_str()) {
                let response = mark_failure_class(
                    problem_response_with_request_headers(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "dependency_not_available",
                        format!(
                            "dependency surface `{}` is declared but not embedded in this gateway build",
                            surface.service_id
                        ),
                        &headers,
                        instance.as_str(),
                    ),
                    "dependency_not_available",
                );
                record_unmatched_metrics(state.as_ref(), method.as_str(), &response);
                emit_access_log(
                    state.as_ref(),
                    None,
                    method.as_str(),
                    path.as_str(),
                    &response,
                    &headers,
                );
                return response;
            }
            let allowed_methods = state.registry.allowed_methods_for_path(path.as_str());
            if !allowed_methods.is_empty() {
                let mut response = mark_failure_class(
                    problem_response_with_request_headers(
                        StatusCode::METHOD_NOT_ALLOWED,
                        "method_not_allowed",
                        "the request method is not allowed for this route",
                        &headers,
                        instance.as_str(),
                    ),
                    "method_not_allowed",
                );
                if let Ok(allow) = HeaderValue::from_str(&allowed_methods.join(", ")) {
                    response.headers_mut().insert(header::ALLOW, allow);
                }
                record_unmatched_metrics(state.as_ref(), method.as_str(), &response);
                emit_access_log(
                    state.as_ref(),
                    None,
                    method.as_str(),
                    path.as_str(),
                    &response,
                    &headers,
                );
                return response;
            }
            let response = mark_failure_class(
                problem_response_with_request_headers(
                    StatusCode::NOT_FOUND,
                    "gateway_route_not_found",
                    "no SDKWork gateway route matched the request",
                    &headers,
                    instance.as_str(),
                ),
                "gateway_route_not_found",
            );
            emit_access_log(
                state.as_ref(),
                None,
                method.as_str(),
                path.as_str(),
                &response,
                &headers,
            );
            response
        }
    }
}

/// Find the declared dependency surface whose API prefix matches the request
/// path, so requests to declared-but-not-embedded surfaces fail with an honest
/// 503 instead of a generic 404.
fn declared_surface_for_path<'a>(
    config: &'a GatewayRuntimeConfig,
    path: &str,
) -> Option<&'a sdkwork_api_cloud_gateway_config::DependencyApiSurfaceConfig> {
    config
        .dependency_surfaces
        .iter()
        .filter(|surface| {
            let prefix = surface.api_prefix.trim_end_matches('/');
            path == prefix || path.starts_with(format!("{prefix}/").as_str())
        })
        .max_by_key(|surface| surface.api_prefix.len())
}

fn record_unmatched_metrics(state: &GatewayState, method: &str, response: &Response) {
    state.metrics.record_http_request(
        state.config.service.name.as_str(),
        method,
        "unmatched",
        "none",
        response.status(),
    );
}

fn policy_rejection_response(
    state: &GatewayState,
    rejection: policy::PolicyRejection,
    method: &str,
    path: &str,
    headers: &HeaderMap,
) -> Response {
    let instance = format!("{} {}", method, path);
    state.metrics.record_policy_rejection(
        state.config.service.name.as_str(),
        rejection.kind,
        rejection.scope.as_str(),
        rejection.status,
    );
    emit_audit_log(
        state,
        GatewayAuditLogEmitInput {
            category: "policy",
            action: "reject",
            reason: rejection.kind,
            scope: Some(rejection.scope.as_str()),
            status: rejection.status,
            method,
            path,
            headers,
        },
    );

    let mut response = problem_response_with_request_headers(
        rejection.status,
        rejection.title,
        rejection.detail.as_str(),
        headers,
        instance.as_str(),
    );
    rejection.apply_headers(response.headers_mut());
    mark_failure_class(response, rejection.title)
}

fn apply_policy_dry_run_events(
    state: &GatewayState,
    decision: &policy::PolicyDecision,
    method: &str,
    path: &str,
    headers: &HeaderMap,
    response: &mut Response,
) {
    let dry_run_events = decision.dry_run_events();
    if dry_run_events.is_empty() {
        return;
    }

    let status = response.status();
    for event in dry_run_events {
        state.metrics.record_policy_dry_run(
            state.config.service.name.as_str(),
            event.kind,
            event.scope.as_str(),
            status,
        );
        emit_audit_log(
            state,
            GatewayAuditLogEmitInput {
                category: "policy",
                action: "dry-run",
                reason: event.kind,
                scope: Some(event.scope.as_str()),
                status,
                method,
                path,
                headers,
            },
        );
    }

    let first = &dry_run_events[0];
    response.headers_mut().insert(
        "x-sdkwork-policy-action",
        HeaderValue::from_static("dry-run"),
    );
    response.headers_mut().insert(
        "x-sdkwork-policy-kind",
        HeaderValue::from_static(first.kind),
    );
    if let Ok(scope) = HeaderValue::from_str(first.scope.as_str()) {
        response
            .headers_mut()
            .insert("x-sdkwork-policy-rule", scope);
    }
}

async fn route_dependency_request(
    state: Arc<GatewayState>,
    route: RouteDescriptor,
    request: Request<Body>,
    policy_decision: policy::PolicyDecision,
) -> Response {
    let request_method = request.method().as_str().to_string();
    let request_path = request.uri().path().to_string();
    let request_headers = request.headers().clone();
    // A WebSocket handshake is connection-level, not message-level: the
    // composed dependency answers it through `axum::extract::ws::WebSocketUpgrade`,
    // which reads `Connection`, `Upgrade`, and the `Sec-WebSocket-*` headers and
    // then takes over the upgraded stream. Buffering the (empty) handshake body
    // would drop `Connection`/`Upgrade` as hop-by-hop (RFC 9110 §7.6.1) and
    // rewrite its framing, so the gateway cannot perform its usual body-limit
    // handoff for an upgrade. Dispatch it untouched; the configured body limit
    // describes HTTP payloads, and the upgraded stream is not one.
    let request = if is_websocket_upgrade(&request) {
        request
    } else {
        match enforce_request_body_limit(
            request,
            policy_decision.max_body_bytes(state.config.request.max_body_bytes),
        )
        .await
        {
            Ok(request) => request,
            Err(rejection) => {
                if let Some(scope) = policy_decision.max_body_bytes_scope() {
                    state.metrics.record_policy_rejection(
                        state.config.service.name.as_str(),
                        rejection.title,
                        scope,
                        rejection.status,
                    );
                    emit_audit_log(
                        state.as_ref(),
                        GatewayAuditLogEmitInput {
                            category: "policy",
                            action: "reject",
                            reason: rejection.title,
                            scope: Some(scope),
                            status: rejection.status,
                            method: request_method.as_str(),
                            path: request_path.as_str(),
                            headers: &request_headers,
                        },
                    );
                }
                let title = rejection.title;
                return mark_failure_class(rejection.into_response(), title);
            }
        }
    };

    if let Some(router) = state.composed_router.clone() {
        return match router.oneshot(request).await {
            Ok(response) => response,
            Err(error) => {
                tracing::error!(
                    error = %error,
                    method = request_method.as_str(),
                    path = request_path.as_str(),
                    "composed dependency host failed"
                );
                problem_response_with_instance(
                    StatusCode::BAD_GATEWAY,
                    "composed_dependency_error",
                    "The upstream dependency returned an invalid response",
                    format!("{} {}", request_method, request_path).as_str(),
                )
            }
        };
    }

    if let Some(router) = state
        .embedded_routers
        .get(route.service_id.as_str())
        .cloned()
    {
        return match router.oneshot(request).await {
            Ok(response) => response,
            Err(error) => {
                tracing::error!(
                    error = %error,
                    service_id = route.service_id.as_str(),
                    method = request_method.as_str(),
                    path = request_path.as_str(),
                    "embedded dependency host failed"
                );
                problem_response_with_instance(
                    StatusCode::BAD_GATEWAY,
                    "embedded_dependency_error",
                    "The upstream dependency returned an invalid response",
                    format!("{} {}", request_method, request_path).as_str(),
                )
            }
        };
    }

    tracing::error!(
        service_id = route.service_id.as_str(),
        method = request_method.as_str(),
        path = request_path.as_str(),
        "embedded dependency router is not registered"
    );
    problem_response_with_instance(
        StatusCode::SERVICE_UNAVAILABLE,
        "embedded_dependency_unavailable",
        "A required dependency is temporarily unavailable",
        format!("{} {}", request_method, request_path).as_str(),
    )
}

fn mark_failure_class(mut response: Response, failure_class: &'static str) -> Response {
    response
        .extensions_mut()
        .insert(GatewayFailureClass(failure_class));
    response
}

fn failure_class_for_response(response: &Response) -> Option<&'static str> {
    response
        .extensions()
        .get::<GatewayFailureClass>()
        .map(|failure_class| failure_class.0)
}

/// One rejected request body: the status and problem title the caller sees, plus
/// the correlation ids the rejection has to carry.
#[derive(Debug)]
struct RequestBodyRejection {
    status: StatusCode,
    title: &'static str,
    detail: String,
    request_id: String,
    instance: String,
}

impl RequestBodyRejection {
    fn into_response(self) -> Response {
        problem_response_with_request_id(
            self.status,
            self.title,
            self.detail,
            Some(self.request_id.as_str()),
            self.instance.as_str(),
        )
    }
}

/// Request headers that describe the inbound connection rather than the message
/// it carries.
///
/// RFC 9110 §7.6.1 makes these hop-by-hop: a proxy consumes them and never
/// forwards them. The composed dependency this gateway hands the request to runs
/// in-process, so forwarding them would hand it connection semantics that no
/// longer exist — `Connection: upgrade` in particular announces a protocol
/// upgrade the composed router never performs, and `transfer-encoding` describes
/// framing the buffered body no longer has.
const HOP_BY_HOP_REQUEST_HEADERS: [&str; 9] = [
    "connection",
    "keep-alive",
    "proxy-connection",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// True when the request is a WebSocket protocol upgrade (RFC 6455 §4.1).
///
/// Both header values are case-insensitive token lists, not opaque strings:
/// `Connection: keep-alive, Upgrade` and `Upgrade: WebSocket` are both valid
/// handshakes, and a proxy may fold repeated header lines into one list. An
/// upgrade is dispatched with its connection vocabulary intact because the
/// composed dependency, not the gateway, terminates the WebSocket.
fn is_websocket_upgrade(request: &Request<Body>) -> bool {
    request.method() == Method::GET
        && header_has_token(request.headers(), header::CONNECTION, "upgrade")
        && header_has_token(request.headers(), header::UPGRADE, "websocket")
}

fn header_has_token(headers: &HeaderMap, name: header::HeaderName, token: &str) -> bool {
    headers
        .get_all(name)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|candidate| {
            let candidate = candidate.trim();
            // `Upgrade` allows an optional `/version` suffix; `Connection`
            // never has one, but accepting it costs nothing and keeps the
            // tokenizer shared.
            candidate
                .split('/')
                .next()
                .is_some_and(|protocol| protocol.trim().eq_ignore_ascii_case(token))
        })
}

async fn enforce_request_body_limit(
    request: Request<Body>,
    max_body_bytes: usize,
) -> Result<Request<Body>, RequestBodyRejection> {
    let (mut parts, body) = request.into_parts();
    let request_id = request_id_for_headers(&parts.headers);
    let instance = format!("{} {}", parts.method.as_str(), parts.uri.path());
    let body_bytes = match to_bytes(body, max_body_bytes).await {
        Ok(bytes) => bytes,
        Err(error) => {
            let (status, title, detail) = if is_length_limit_error(&error) {
                (
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "request_body_too_large",
                    "request body exceeded configured gateway limit".to_string(),
                )
            } else {
                (
                    StatusCode::BAD_REQUEST,
                    "invalid_body",
                    format!("request body could not be read: {error}"),
                )
            };

            return Err(RequestBodyRejection {
                status,
                title,
                detail,
                request_id,
                instance,
            });
        }
    };

    // The buffered bytes are now the whole message. Drop the inbound connection's
    // hop-by-hop vocabulary and state the buffered length, so every later stage —
    // the Web Framework context guard, the invocation body limit, and the
    // provider rewrite — measures exactly the bytes the handler receives instead
    // of trusting framing from a connection that has already ended.
    for name in HOP_BY_HOP_REQUEST_HEADERS {
        parts.headers.remove(name);
    }
    match HeaderValue::from_str(body_bytes.len().to_string().as_str()) {
        Ok(length) => {
            parts.headers.insert(header::CONTENT_LENGTH, length);
        }
        // Unreachable: a length string is always a valid header value.
        Err(_) => {
            parts.headers.remove(header::CONTENT_LENGTH);
        }
    }

    Ok(Request::from_parts(parts, Body::from(body_bytes)))
}

fn request_id_for_headers(headers: &HeaderMap) -> String {
    headers
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.trim().is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(new_request_id)
}

fn is_length_limit_error(error: &axum::Error) -> bool {
    let mut source = error.source();
    while let Some(error) = source {
        if error.is::<LengthLimitError>() {
            return true;
        }
        source = error.source();
    }
    false
}

fn validate_preflight(
    config: &GatewayRuntimeConfig,
    embedded_routers: &HashMap<String, Router>,
    has_composed_router: bool,
) -> Result<(), GatewayRuntimeError> {
    for surface in config.required_dependency_surfaces() {
        if !has_composed_router && !embedded_routers.contains_key(surface.service_id.as_str()) {
            return Err(GatewayRuntimeError::MissingEmbeddedRouter {
                service_id: surface.service_id.clone(),
            });
        }
    }

    Ok(())
}

fn registry_for_config(config: &GatewayRuntimeConfig) -> GatewayRouteRegistry {
    GatewayRouteRegistry::from_dependency_surfaces(config.dependency_surfaces.as_slice())
}

/// Builds the exact gateway route registry from the installed dependency
/// modules. Each module contributes every route of its owner, so a route is
/// registered only when the declared dependency surface actually serves it.
///
/// Every undeclared route is collected before failing. Reporting only the first
/// one turns a missing surface declaration into a serial repair loop — each fix
/// costs a full release link, image build, bundle gzip and upload before the
/// next offender is even named. The whole list is cheap to produce and lets one
/// edit close the gap.
fn exact_registry_for_modules(
    config: &GatewayRuntimeConfig,
    modules: &[WebModule],
) -> Result<GatewayRouteRegistry, GatewayRuntimeError> {
    let mut descriptors = Vec::new();
    let mut undeclared: Vec<String> = Vec::new();
    for module in modules {
        for contribution in module.contributions() {
            for route in contribution.route_manifest.routes() {
                let surface = match config
                    .dependency_surfaces
                    .iter()
                    .filter(|surface| surface.workspace == contribution.owner)
                    .filter(|surface| route_path_belongs_to_prefix(route.path, &surface.api_prefix))
                    .max_by_key(|surface| surface.api_prefix.len())
                {
                    Some(surface) => surface,
                    None => {
                        let declared = config
                            .dependency_surfaces
                            .iter()
                            .filter(|surface| surface.workspace == contribution.owner)
                            .map(|surface| surface.api_prefix.as_str())
                            .collect::<Vec<_>>();
                        let declared = if declared.is_empty() {
                            "no surface declared for this workspace".to_owned()
                        } else {
                            declared.join(", ")
                        };
                        undeclared.push(format!(
                            "{} route {} (declared prefixes for {}: {})",
                            contribution.owner, route.path, contribution.owner, declared
                        ));
                        continue;
                    }
                };
                let surface_name = normalized_surface_name(surface.surface.as_str());
                descriptors.push(RouteDescriptor {
                    service_id: surface.service_id.clone(),
                    path_pattern: route.path.to_owned(),
                    api_prefix: surface.api_prefix.clone(),
                    surface: surface.surface.clone(),
                    methods: vec![http_method_name(route.method).to_owned()],
                    protocol: route_protocol_for_surface(surface),
                    visibility: route_visibility(surface_name),
                    execution_target: RouteExecutionTarget::Dependency,
                    sdk_target: Some(surface.sdk_family.clone()),
                    requires_executable_dependency: true,
                });
            }
        }
    }

    if !undeclared.is_empty() {
        undeclared.sort();
        undeclared.dedup();
        return Err(GatewayRuntimeError::ApiAssemblyComposition {
            message: format!(
                "{} route(s) are not declared by a matching dependency API surface \
                 (add the prefix to specs/component.spec.json apiSurfaces, or move the \
                 route under the module's own prefix):\n  {}",
                undeclared.len(),
                undeclared.join("\n  ")
            ),
        });
    }

    let wired_workspaces = modules
        .iter()
        .map(|module| module.owner())
        .collect::<std::collections::HashSet<_>>();
    for surface in config.required_dependency_surfaces() {
        // Surfaces of workspaces that are not wired into this build remain
        // declared-but-unavailable (503 at request time); only wired
        // workspaces must prove executable route coverage here.
        if !wired_workspaces.contains(surface.workspace.as_str()) {
            continue;
        }
        // Embedded realtime planes (IM WebSocket upgrade, AIoT device edge)
        // bootstrap their own listener outside the HTTP module pipeline, so they
        // contribute no route descriptor to this registry. While a plane is
        // disabled it stays declared-but-unavailable and answers 503 at request
        // time instead of blocking startup.
        if surface.coverage.ends_with("-embedded-bootstrap") {
            continue;
        }
        if !descriptors
            .iter()
            .any(|route| route.service_id == surface.service_id)
        {
            return Err(GatewayRuntimeError::MissingEmbeddedRouter {
                service_id: surface.service_id.clone(),
            });
        }
    }

    GatewayRouteRegistry::try_from_exact_routes(descriptors).map_err(|error| {
        GatewayRuntimeError::RouteRegistry {
            message: error.to_string(),
        }
    })
}

fn normalized_surface_name(surface: &str) -> &str {
    surface
        .trim()
        .strip_suffix("-api")
        .unwrap_or(surface.trim())
}

fn route_path_belongs_to_prefix(path: &str, prefix: &str) -> bool {
    let prefix = prefix.trim_end_matches('/');
    path == prefix || path.starts_with(format!("{prefix}/").as_str())
}

fn http_method_name(method: HttpMethod) -> &'static str {
    match method {
        HttpMethod::Delete => "DELETE",
        HttpMethod::Get => "GET",
        HttpMethod::Patch => "PATCH",
        HttpMethod::Post => "POST",
        HttpMethod::Put => "PUT",
    }
}

fn route_visibility(surface: &str) -> RouteVisibility {
    match surface {
        "app" => RouteVisibility::App,
        "backend" => RouteVisibility::Backend,
        "open" => RouteVisibility::Open,
        _ => RouteVisibility::Internal,
    }
}

fn metrics_route_path(path: &str) -> String {
    gateway_route_path(path, "/metrics")
}

fn gateway_route_path(path: &str, fallback: &str) -> String {
    sdkwork_api_cloud_gateway_config::normalize_gateway_route_path(path, fallback)
}

fn record_gateway_request(
    state: &GatewayState,
    route: &RouteDescriptor,
    method: &str,
    status: StatusCode,
) {
    state.metrics.record_http_request(
        state.config.service.name.as_str(),
        method,
        route_target_label(route.execution_target),
        route.service_id.as_str(),
        status,
    );
}

fn record_gateway_request_duration(
    state: &GatewayState,
    route: &RouteDescriptor,
    method: &str,
    status: StatusCode,
    duration: Duration,
) {
    state.metrics.record_http_request_duration(
        state.config.service.name.as_str(),
        method,
        route_target_label(route.execution_target),
        route.service_id.as_str(),
        status,
        duration,
    );
}

fn route_target_label(target: RouteExecutionTarget) -> &'static str {
    match target {
        RouteExecutionTarget::Gateway => "gateway",
        RouteExecutionTarget::Dependency => "dependency",
    }
}

fn security_audit_reason(event: &security::SecurityEvent) -> &'static str {
    match (event.kind, event.rule) {
        ("waf", "baseline-signature") => "waf_baseline_signature",
        _ => event.kind,
    }
}

/// Infrastructure probe and scrape paths that must never appear in the
/// gateway request (access) log.
///
/// Kubernetes/orchestrator probes hit `/healthz`, `/readyz` and `/livez` on
/// every pod on a short interval, and a Prometheus scrape hits `/metrics` on
/// every scrape interval. Logging them floods the request log with events that
/// carry no diagnostic value and drown real traffic; the traffic and decision
/// data they carry is already available from the metrics endpoint. The set
/// mirrors the platform Web Framework infrastructure exemption
/// (`sdkwork_web_bootstrap::infra_public_path_prefixes`), so the gateway, the
/// framework request metrics, and the rate-limit exemptions agree.
pub(crate) const PROBE_LOG_SUPPRESSED_PATHS: &[&str] =
    &["/health", "/healthz", "/readyz", "/livez", "/metrics"];

/// Whether `path` is an infrastructure probe/scrape path whose request-log
/// event must be suppressed.
///
/// Matching is exact after trailing slashes are trimmed, so a probe path never
/// shadows a real route such as `/healthz/details` or `/metrics/v2`.
pub(crate) fn is_probe_route_path(_method: &str, path: &str) -> bool {
    let normalized = path.trim();
    if normalized.is_empty() {
        return false;
    }
    let normalized = normalized.trim_end_matches('/');
    let normalized = if normalized.is_empty() {
        "/"
    } else {
        normalized
    };
    PROBE_LOG_SUPPRESSED_PATHS.contains(&normalized)
}

fn should_sample_log(sample_rate_basis_points: u32, seed_parts: &[&str]) -> bool {
    if sample_rate_basis_points == 0 {
        return false;
    }
    if sample_rate_basis_points >= 10_000 {
        return true;
    }

    stable_log_sample_hash(seed_parts) % 10_000 < u64::from(sample_rate_basis_points)
}

fn stable_log_sample_hash(seed_parts: &[&str]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for part in seed_parts {
        for byte in part.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn emit_audit_log(state: &GatewayState, input: GatewayAuditLogEmitInput<'_>) {
    if !state.config.observability.audit_log_enabled {
        return;
    }

    let request_id = input
        .headers
        .get("x-request-id")
        .and_then(|value| value.to_str().ok());
    let traceparent = input
        .headers
        .get("traceparent")
        .and_then(|value| value.to_str().ok());
    if !should_sample_log(
        state
            .config
            .observability
            .audit_log_sample_rate_basis_points,
        &[
            input.category,
            input.action,
            input.reason,
            input.scope.unwrap_or(""),
            request_id.unwrap_or(""),
            traceparent.unwrap_or(""),
            input.method,
            input.path,
        ],
    ) {
        return;
    }

    let (route_target, service_id) = audit_route_context(state, input.method, input.path);
    let event = build_gateway_audit_log_event(
        &state.config,
        GatewayAuditLogInput {
            category: input.category,
            action: input.action,
            reason: input.reason,
            scope: input.scope,
            status: input.status.as_u16(),
            method: input.method,
            route_target,
            service_id,
            request_id,
            traceparent,
        },
    );

    info!(
        target: "sdkwork_api_cloud_gateway::audit",
        ?event,
        "gateway audit"
    );
}

fn audit_route_context<'a>(
    state: &'a GatewayState,
    method: &str,
    path: &str,
) -> (&'static str, Option<&'a str>) {
    state
        .registry
        .resolve(method, path)
        .map(|route| {
            (
                route_target_label(route.execution_target),
                Some(route.service_id.as_str()),
            )
        })
        .unwrap_or(("unmatched", None))
}

fn emit_access_log(
    state: &GatewayState,
    route: Option<&RouteDescriptor>,
    method: &str,
    path: &str,
    response: &Response,
    headers: &HeaderMap,
) {
    if !state.config.observability.access_log_enabled {
        return;
    }
    if is_probe_route_path(method, path) {
        return;
    }

    let request_id = headers
        .get("x-request-id")
        .and_then(|value| value.to_str().ok());
    let traceparent = headers
        .get("traceparent")
        .and_then(|value| value.to_str().ok());
    if !should_sample_log(
        state
            .config
            .observability
            .access_log_sample_rate_basis_points,
        &[
            request_id.unwrap_or(""),
            traceparent.unwrap_or(""),
            method,
            path,
        ],
    ) {
        return;
    }

    let header_pairs = headers
        .iter()
        .filter_map(|(name, value)| value.to_str().ok().map(|value| (name.as_str(), value)))
        .collect::<Vec<_>>();
    let event = build_gateway_access_log_event(
        &state.config,
        GatewayAccessLogInput {
            method,
            path,
            status: response.status().as_u16(),
            route_target: route
                .map(|route| route_target_label(route.execution_target))
                .unwrap_or("unmatched"),
            service_id: route.map(|route| route.service_id.as_str()),
            failure_class: failure_class_for_response(response),
            request_id,
            traceparent,
            headers: header_pairs,
        },
    );

    info!(
        target: "sdkwork_api_cloud_gateway::access",
        ?event,
        "gateway access"
    );
}

fn problem_response_with_instance(
    status: StatusCode,
    title: impl Into<String>,
    detail: impl Into<String>,
    instance: &str,
) -> Response {
    let trace_id = new_request_id();
    problem_response_with_context(status, title, detail, None, &trace_id, instance)
}

pub(crate) fn problem_response_with_request_headers(
    status: StatusCode,
    title: impl Into<String>,
    detail: impl Into<String>,
    headers: &HeaderMap,
    instance: &str,
) -> Response {
    let request_id = request_id_for_headers(headers);
    let trace_id = trace_id_for_headers(headers);
    problem_response_with_context(
        status,
        title,
        detail,
        Some(request_id.as_str()),
        &trace_id,
        instance,
    )
}

fn problem_response_with_request_id(
    status: StatusCode,
    title: impl Into<String>,
    detail: impl Into<String>,
    request_id: Option<&str>,
    instance: &str,
) -> Response {
    let trace_id = new_request_id();
    problem_response_with_context(status, title, detail, request_id, &trace_id, instance)
}

fn result_code_for_status(status: StatusCode) -> SdkWorkResultCode {
    match status.as_u16() {
        400 => SdkWorkResultCode::ValidationError,
        422 => SdkWorkResultCode::UnprocessableEntity,
        401 => SdkWorkResultCode::AuthenticationRequired,
        402 => SdkWorkResultCode::InsufficientBalance,
        403 => SdkWorkResultCode::PermissionRequired,
        404 => SdkWorkResultCode::NotFound,
        405 => SdkWorkResultCode::MethodNotAllowed,
        408 => SdkWorkResultCode::RequestTimeout,
        409 => SdkWorkResultCode::Conflict,
        410 => SdkWorkResultCode::Gone,
        412 => SdkWorkResultCode::PreconditionFailed,
        413 => SdkWorkResultCode::PayloadTooLarge,
        415 => SdkWorkResultCode::UnsupportedMediaType,
        423 => SdkWorkResultCode::Locked,
        428 => SdkWorkResultCode::PreconditionRequired,
        429 => SdkWorkResultCode::RateLimitExceeded,
        500 | 501 => SdkWorkResultCode::InternalError,
        502 => SdkWorkResultCode::BadGateway,
        503 => SdkWorkResultCode::ServiceUnavailable,
        504 => SdkWorkResultCode::GatewayTimeout,
        status if (400..500).contains(&status) => SdkWorkResultCode::ValidationError,
        _ => SdkWorkResultCode::InternalError,
    }
}

fn problem_response_with_context(
    status: StatusCode,
    title: impl Into<String>,
    detail: impl Into<String>,
    request_id: Option<&str>,
    trace_id: &str,
    instance: &str,
) -> Response {
    let result_code = result_code_for_status(status);
    // `title` is the gateway's stable machine reason slug (for example
    // `host_not_allowed`, `request_body_too_large`, `embedded_dependency_error`).
    // The RFC 9457 title stays the platform catalog title; the slug travels in
    // the standard `reason` diagnostic field. `platform` also applies
    // `client_safe_detail` so an internal failure never leaks driver/host text.
    let reason = title.into();
    let mut problem = SdkWorkProblemDetail::platform(result_code, detail, trace_id);
    problem.status = status.as_u16();
    problem.instance = Some(redacted_problem_instance(instance));
    let mut body = serde_json::to_value(problem).unwrap_or_else(|_| {
        json!({
            "type": format!("https://docs.sdkwork.com/problems/{}", result_code.as_i32()),
            "title": result_code.title(),
            "status": status.as_u16(),
            "detail": result_code.title(),
            "code": result_code.as_i32(),
            "traceId": trace_id,
            "instance": instance,
        })
    });
    if let Some(object) = body.as_object_mut() {
        if !reason.trim().is_empty() {
            object.insert("reason".to_owned(), json!(reason));
        }
    }
    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/problem+json")
        .header("x-sdkwork-trace-id", trace_id);
    if let Some(request_id) = request_id {
        builder = builder.header("x-request-id", request_id);
    }
    builder
        .body(Body::from(body.to_string()))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn redacted_problem_instance(instance: &str) -> String {
    match instance.split_once(' ') {
        Some((method, path)) => format!(
            "{} {}",
            method,
            sdkwork_utils_rust::redact_http_path_segments(path)
        ),
        None => sdkwork_utils_rust::redact_http_path_segments(instance),
    }
}

fn trace_id_for_headers(headers: &HeaderMap) -> String {
    let traceparent = match headers.get("traceparent") {
        Some(value) => match value.to_str() {
            Ok(value) => value,
            Err(_) => return new_request_id(),
        },
        None => return new_request_id(),
    };

    let mut parts = traceparent.split('-');
    let _version = match parts.next() {
        Some(value) => value,
        None => return new_request_id(),
    };
    let trace_id = match parts.next() {
        Some(value) => value,
        None => return new_request_id(),
    };
    if trace_id.len() != 32
        || trace_id
            .chars()
            .any(|character| !character.is_ascii_hexdigit())
        || trace_id.chars().all(|character| character == '0')
    {
        return new_request_id();
    }

    // trace-id is 32 lowercase hex digits (OpenTelemetry / W3C). Convert to
    // UUID wire shape: 8-4-4-4-12.
    let trace_id = trace_id.to_ascii_lowercase();
    let uuid = format!(
        "{}-{}-{}-{}-{}",
        &trace_id[0..8],
        &trace_id[8..12],
        &trace_id[12..16],
        &trace_id[16..20],
        &trace_id[20..32]
    );
    uuid
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;
    use serde_json::Value;

    #[tokio::test]
    async fn body_limit_buffering_strips_hop_by_hop_headers_and_states_the_buffered_length() {
        let request = Request::builder()
            .method("POST")
            .uri("/v1/chat/completions")
            .header(header::CONTENT_TYPE, "application/json")
            // Deliberately wrong: the buffered body decides the real length.
            .header(header::CONTENT_LENGTH, "17")
            .header("connection", "upgrade")
            .header("upgrade", "h2c")
            .header("keep-alive", "timeout=5")
            .header("te", "trailers")
            .header("transfer-encoding", "chunked")
            .header("x-request-id", "req-body-limit")
            .body(Body::from(r#"{"model":"m","x":1}"#))
            .expect("request");

        let request = enforce_request_body_limit(request, 1024)
            .await
            .expect("a body inside the cap is forwarded");

        for hop_by_hop in [
            "connection",
            "upgrade",
            "keep-alive",
            "te",
            "transfer-encoding",
        ] {
            assert!(
                request.headers().get(hop_by_hop).is_none(),
                "`{hop_by_hop}` must not survive the in-process handoff"
            );
        }
        assert_eq!(
            request
                .headers()
                .get(header::CONTENT_LENGTH)
                .expect("length"),
            "19",
            "the buffered body states its own length"
        );
        assert_eq!(
            request
                .headers()
                .get("x-request-id")
                .expect("end-to-end header"),
            "req-body-limit",
            "end-to-end headers are preserved"
        );
        let body = to_bytes(request.into_body(), 1024).await.expect("body");
        assert_eq!(body.as_ref(), br#"{"model":"m","x":1}"#);
    }

    #[tokio::test]
    async fn body_limit_buffering_rejects_a_body_beyond_the_cap() {
        let request = Request::builder()
            .method("POST")
            .uri("/v1/chat/completions")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CONTENT_LENGTH, "32")
            .body(Body::from(vec![b'x'; 32]))
            .expect("request");

        let rejection = enforce_request_body_limit(request, 16)
            .await
            .expect_err("a body beyond the cap is rejected");

        assert_eq!(rejection.status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(rejection.title, "request_body_too_large");
    }

    fn upgrade_request(
        method: &str,
        path: &str,
        connection: Option<&str>,
        upgrade: Option<&str>,
    ) -> Request<Body> {
        let mut builder = Request::builder().method(method).uri(path);
        if let Some(connection) = connection {
            builder = builder.header("connection", connection);
        }
        if let Some(upgrade) = upgrade {
            builder = builder.header("upgrade", upgrade);
        }
        builder.body(Body::empty()).expect("upgrade request")
    }

    #[test]
    fn websocket_upgrade_detection_accepts_case_insensitive_token_lists() {
        for connection in ["upgrade", "keep-alive, Upgrade", "Upgrade, keep-alive"] {
            for upgrade in ["websocket", "WebSocket", "websocket/13"] {
                let request = upgrade_request(
                    "GET",
                    "/app/v3/api/ai/realtime/ws",
                    Some(connection),
                    Some(upgrade),
                );
                assert!(
                    is_websocket_upgrade(&request),
                    "`Connection: {connection}` / `Upgrade: {upgrade}` must be recognized"
                );
            }
        }
    }

    #[test]
    fn websocket_upgrade_detection_leaves_ordinary_http_alone() {
        for request in [
            // The upgrade vocabulary belongs to a GET handshake.
            upgrade_request(
                "POST",
                "/app/v3/api/ai/realtime/ws",
                Some("upgrade"),
                Some("websocket"),
            ),
            // `Connection: upgrade` without the protocol is not a WebSocket.
            upgrade_request("GET", "/app/v3/api/ai/realtime/ws", Some("upgrade"), None),
            // An h2c upgrade is a different protocol.
            upgrade_request(
                "GET",
                "/app/v3/api/ai/realtime/ws",
                Some("upgrade"),
                Some("h2c"),
            ),
            // Ordinary API traffic keeps its own connection semantics.
            upgrade_request("GET", "/app/v3/api/ai/agents", Some("keep-alive"), None),
        ] {
            assert!(!is_websocket_upgrade(&request));
        }
    }

    #[test]
    fn probe_and_scrape_paths_are_excluded_from_the_request_log() {
        for path in ["/health", "/healthz", "/readyz", "/livez", "/metrics"] {
            assert!(
                is_probe_route_path("GET", path),
                "{path} must not reach the request log"
            );
            assert!(
                is_probe_route_path("GET", &format!("{path}/")),
                "trailing slash {path}/ must not reach the request log"
            );
        }
        assert!(is_probe_route_path("HEAD", "/readyz"));
    }

    #[test]
    fn probe_log_exclusion_does_not_shadow_real_routes() {
        for path in [
            "/app/v3/api/ping",
            "/healthz/details",
            "/metrics/v2",
            "/healthcheck",
            "/",
            "",
        ] {
            assert!(
                !is_probe_route_path("GET", path),
                "{path:?} must still reach the request log"
            );
        }
    }

    #[test]
    fn log_sampling_honors_disabled_and_full_rate() {
        assert!(!should_sample_log(0, &["request-1", "GET", "/healthz"]));
        assert!(should_sample_log(10_000, &["request-1", "GET", "/healthz"]));
        assert!(should_sample_log(20_000, &["request-1", "GET", "/healthz"]));
    }

    #[test]
    fn log_sampling_is_deterministic_for_partial_rate() {
        let first = should_sample_log(2_500, &["request-1", "POST", "/app/v3/api/auth"]);
        let second = should_sample_log(2_500, &["request-1", "POST", "/app/v3/api/auth"]);

        assert_eq!(first, second);
    }

    #[test]
    fn trace_id_for_headers_formats_w3c_traceparent_as_uuid() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "traceparent",
            HeaderValue::from_static("00-0123456789abcdef0123456789abcdef-0123456789abcdef-01"),
        );

        let trace_id = trace_id_for_headers(&headers);

        assert_eq!(trace_id, "01234567-89ab-cdef-0123-456789abcdef");
    }

    #[tokio::test]
    async fn problem_response_includes_sdkwork_problem_detail_fields() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "traceparent",
            HeaderValue::from_static("00-0123456789abcdef0123456789abcdef-0123456789abcdef-01"),
        );

        let response = problem_response_with_request_headers(
            StatusCode::BAD_REQUEST,
            "credential_headers_not_allowed_on_anonymous_route",
            "anonymous auth route must not carry credential header `access-token`",
            &headers,
            "POST /app/v3/api/auth/sessions",
        );

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/problem+json"
        );
        assert_eq!(
            response.headers().get("x-sdkwork-trace-id").unwrap(),
            "01234567-89ab-cdef-0123-456789abcdef"
        );

        let bytes = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("problem body bytes");
        let json: Value = serde_json::from_slice(&bytes).expect("problem body json");

        assert_eq!(json["type"], "https://docs.sdkwork.com/problems/40001");
        assert_eq!(json["title"], "Validation failed");
        assert_eq!(json["status"], 400);
        assert_eq!(json["code"], 40001);
        assert_eq!(json["i18nKey"], "errors.result.40001");
        assert_eq!(
            json["reason"],
            "credential_headers_not_allowed_on_anonymous_route"
        );
        assert_eq!(
            json["detail"],
            "anonymous auth route must not carry credential header `access-token`"
        );
        assert_eq!(json["instance"], "POST /app/v3/api/auth/sessions");
        assert_eq!(json["traceId"], "01234567-89ab-cdef-0123-456789abcdef");
    }

    #[tokio::test]
    async fn problem_response_uses_platform_code_and_sanitizes_internal_detail() {
        let response = problem_response_with_instance(
            StatusCode::INTERNAL_SERVER_ERROR,
            "embedded_dependency_error",
            "driver error: relation secret_table does not exist",
            "GET /backend/v3/api/system/dashboard/admin/overview",
        );
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);

        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("problem body bytes");
        let json: Value = serde_json::from_slice(&body).expect("problem body json");
        assert_eq!(json["type"], "https://docs.sdkwork.com/problems/50001");
        assert_eq!(json["title"], "Internal server error");
        assert_eq!(json["status"], 500);
        assert_eq!(json["code"], 50001);
        assert_eq!(json["i18nKey"], "errors.result.50001");
        assert_eq!(json["detail"], "An internal error occurred");
        assert_eq!(json["reason"], "embedded_dependency_error");
        assert!(
            !body
                .windows("secret_table".len())
                .any(|window| window == b"secret_table"),
            "internal error detail must not reach the caller"
        );
    }

    #[tokio::test]
    async fn problem_response_redacts_identifier_segments_in_instance() {
        let response = problem_response_with_instance(
            StatusCode::NOT_FOUND,
            "gateway_route_not_found",
            "no SDKWork gateway route matched the request",
            "GET /app/v3/api/users/123456789/orders",
        );
        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("problem body bytes");
        let json: Value = serde_json::from_slice(&body).expect("problem body json");
        assert_eq!(json["instance"], "GET /app/v3/api/users/{id}/orders");
    }

    #[tokio::test]
    async fn misdirected_host_problem_keeps_421_and_standard_contract() {
        let response = problem_response_with_request_headers(
            StatusCode::MISDIRECTED_REQUEST,
            "host_not_allowed",
            "request host is not allowed by gateway host allowlist",
            &HeaderMap::new(),
            "GET /",
        );
        assert_eq!(response.status(), StatusCode::MISDIRECTED_REQUEST);

        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("problem body bytes");
        let json: Value = serde_json::from_slice(&body).expect("problem body json");
        assert_eq!(json["type"], "https://docs.sdkwork.com/problems/40001");
        assert_eq!(json["title"], "Validation failed");
        assert_eq!(json["status"], 421);
        assert_eq!(json["code"], 40001);
        assert_eq!(json["i18nKey"], "errors.result.40001");
        assert_eq!(json["reason"], "host_not_allowed");
    }

    #[test]
    fn enabled_installation_audiences_extend_the_configured_allow_list() {
        let configured = vec![
            "sdkwork-api-cloud-gateway".to_owned(),
            "sdkwork-cloudrouter".to_owned(),
        ];
        let enabled = vec!["app_b".to_owned(), "app_a".to_owned(), "app_b".to_owned()];

        let merged = merge_gateway_iam_allowed_audiences(configured, &enabled);

        assert_eq!(
            merged,
            vec![
                "app_a".to_owned(),
                "app_b".to_owned(),
                "sdkwork-api-cloud-gateway".to_owned(),
                "sdkwork-cloudrouter".to_owned(),
            ]
        );
    }

    // Regression: the new BirdCoder2 app system was served by its own assembly
    // but never composed by this gateway, so `GET /app/v3/api/installation`
    // (the About surface) answered 404 at the edge. This pins the composition
    // step that turns the assembly's route manifest into gateway descriptors.
    #[cfg(feature = "foundation-birdcoder2")]
    #[tokio::test]
    async fn birdcoder2_app_system_routes_are_declared_by_the_component_contract() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut config = GatewayRuntimeConfig::from_application_root(root)
            .expect("gateway component contract parses");
        config
            .dependency_surfaces
            .retain(|surface| surface.workspace == "sdkwork-birdcoder2");
        let module = sdkwork_api_birdcoder2_assembly::web_module()
            .await
            .expect("BirdCoder2 assembly composes");

        let registry = exact_registry_for_modules(&config, &[module])
            .expect("every BirdCoder2 route must match a declared API surface");
        let installation = registry
            .resolve("GET", "/app/v3/api/installation")
            .expect("the About installation read resolves at the edge");
        assert_eq!(installation.surface, "app");
        assert_eq!(installation.service_id, "sdkwork-birdcoder2-app-api");

        let internal = registry
            .resolve("POST", "/internal/v3/api/birdcoder/host_runtimes/hello")
            .expect("the host-runtime Internal API resolves at the edge");
        assert_eq!(internal.surface, "internal");
    }
}
