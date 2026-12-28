//! Host-neutral owner API modules for the platform cloud gateway.
//!
//! Every embedded dependency is installed through its own `WebModule`
//! (API_ASSEMBLY_SPEC §4.1.1): the dependency owns its complete route,
//! manifest, and OpenAPI definition end to end, and the gateway only composes
//! the resulting modules through `ApiModuleRegistry`. No dependency is reached
//! over HTTP, so the composition never loops back to this gateway's listener.

#[cfg(feature = "foundation-settings")]
use std::sync::Arc;

use sdkwork_api_cloud_gateway_config::GatewayRuntimeConfig;
use sdkwork_database_sqlx::DatabasePool;
use sdkwork_web_bootstrap::WebModule;
// The embedded agent surfaces (cloud router turn transport and the generations
// MCP tool transport) are the only tracing users here; each is compiled behind
// its own embedded-surface feature.
#[cfg(any(
    feature = "foundation-agents-cloudrouter-embedded",
    feature = "foundation-agents-generations-embedded",
    feature = "foundation-agents-knowledgebase-embedded"
))]
use tracing::{info, warn};

use crate::GatewayRuntimeError;

pub struct EmbeddedDependencyBootstrap {
    /// Dependency-owned Web Modules (API_ASSEMBLY_SPEC §4.1.1). The platform
    /// gateway installs these through `ApiModuleRegistry::add_modules`;
    /// duplicate registrations are ignored so route composition stays free.
    pub modules: Vec<WebModule>,
    pub runtime: EmbeddedDependencyRuntime,
}

#[derive(Default)]
pub struct EmbeddedDependencyRuntime {
    background_tasks: Vec<tokio::task::JoinHandle<()>>,
    #[cfg(feature = "foundation-im")]
    im_runtime: Option<sdkwork_api_im_assembly::ApiAssemblyRuntime>,
    #[cfg(feature = "foundation-im-realtime")]
    realtime_plane: Option<session_gateway::GatewayEmbeddedRealtimePlane>,
    #[cfg(feature = "foundation-aiot-realtime")]
    aiot_runtime: Option<sdkwork_aiot_device_edge_runtime::DeviceEdgeRuntimeHandle>,
}

impl EmbeddedDependencyRuntime {
    pub(crate) fn retain_deploy_app_tasks(
        &mut self,
        expire: tokio::task::JoinHandle<()>,
        listener: tokio::task::JoinHandle<()>,
    ) {
        self.background_tasks.push(expire);
        self.background_tasks.push(listener);
    }
    #[cfg(feature = "foundation-image")]
    fn retain_background_task(&mut self, task: Option<tokio::task::JoinHandle<()>>) {
        if let Some(task) = task {
            self.background_tasks.push(task);
        }
    }

    #[cfg(feature = "foundation-im")]
    fn retain_im_runtime(&mut self, runtime: sdkwork_api_im_assembly::ApiAssemblyRuntime) {
        self.im_runtime = Some(runtime);
    }

    #[cfg(feature = "foundation-im-realtime")]
    fn retain_realtime_plane(&mut self, plane: session_gateway::GatewayEmbeddedRealtimePlane) {
        self.realtime_plane = Some(plane);
    }

    #[cfg(feature = "foundation-aiot-realtime")]
    fn retain_aiot_runtime(
        &mut self,
        runtime: sdkwork_aiot_device_edge_runtime::DeviceEdgeRuntimeHandle,
    ) {
        self.aiot_runtime = Some(runtime);
    }

    /// Extracts the embedded realtime plane so a gateway main can drain it
    /// after the HTTP listener's graceful shutdown instead of aborting tasks.
    #[cfg(feature = "foundation-im-realtime")]
    pub fn take_realtime_plane(&mut self) -> Option<session_gateway::GatewayEmbeddedRealtimePlane> {
        self.realtime_plane.take()
    }

    /// Extracts the embedded AIoT protocol runtime so the gateway main can stop
    /// its listeners after the HTTP listener shuts down.
    #[cfg(feature = "foundation-aiot-realtime")]
    pub fn take_aiot_runtime(
        &mut self,
    ) -> Option<sdkwork_aiot_device_edge_runtime::DeviceEdgeRuntimeHandle> {
        self.aiot_runtime.take()
    }
}

impl Drop for EmbeddedDependencyRuntime {
    fn drop(&mut self) {
        for task in &self.background_tasks {
            task.abort();
        }
        #[cfg(feature = "foundation-im-realtime")]
        if let Some(plane) = &self.realtime_plane {
            for handle in &plane.link_transport_handles {
                handle.abort();
            }
            if let Some(handle) = &plane.maintenance_handle {
                handle.abort();
            }
        }
        #[cfg(feature = "foundation-aiot-realtime")]
        if let Some(handle) = self.aiot_runtime.take() {
            handle.shutdown();
        }
    }
}

pub async fn bootstrap_embedded_dependency_contributions(
    config: &GatewayRuntimeConfig,
    pool: &DatabasePool,
) -> Result<EmbeddedDependencyBootstrap, GatewayRuntimeError> {
    let audiences = default_gateway_iam_allowed_audiences_from_env();
    bootstrap_embedded_dependency_contributions_with_iam_audiences(config, pool, &audiences).await
}

fn default_gateway_iam_allowed_audiences_from_env() -> Vec<String> {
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
    audiences
}

pub async fn bootstrap_embedded_dependency_contributions_with_iam_audiences(
    config: &GatewayRuntimeConfig,
    pool: &DatabasePool,
    iam_allowed_audiences: &[String],
) -> Result<EmbeddedDependencyBootstrap, GatewayRuntimeError> {
    let _ = iam_allowed_audiences;
    #[allow(unused_mut)]
    #[cfg(not(feature = "foundation-aiot-realtime"))]
    if config.aiot_realtime.enabled {
        return Err(workspace_build_error(
            config,
            "sdkwork-aiot",
            "aiotRealtime.enabled requires the foundation-aiot-realtime Cargo feature".to_string(),
        ));
    }
    #[cfg(feature = "foundation-aiot-realtime")]
    if config.aiot_realtime.enabled && !workspace_surface_enabled(config, "sdkwork-aiot") {
        return Err(workspace_build_error(
            config,
            "sdkwork-aiot",
            "aiotRealtime.enabled requires sdkwork-aiot in the dependency surfaces".to_string(),
        ));
    }

    let mut modules: Vec<WebModule> = Vec::new();
    #[allow(unused_mut)]
    let mut runtime = EmbeddedDependencyRuntime::default();

    #[cfg(feature = "foundation-appbase")]
    if workspace_surface_enabled(config, "sdkwork-iam") {
        let module = sdkwork_api_iam_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-iam", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-order")]
    if workspace_surface_enabled(config, "sdkwork-order") {
        let module = sdkwork_api_order_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-order", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-membership")]
    if workspace_surface_enabled(config, "sdkwork-membership") {
        let module = sdkwork_api_membership_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-membership", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-skills")]
    if workspace_surface_enabled(config, "sdkwork-skills") {
        let module = sdkwork_api_skills_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-skills", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-prompts")]
    if workspace_surface_enabled(config, "sdkwork-prompts") {
        let module = sdkwork_api_prompts_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-prompts", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-documents")]
    if workspace_surface_enabled(config, "sdkwork-documents") {
        let module = sdkwork_api_documents_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-documents", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-course")]
    if workspace_surface_enabled(config, "sdkwork-course") {
        let module = sdkwork_api_course_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-course", message))?;
        modules.push(module);
    }

    // CloudRouter's contribution router (its surface dispatcher), captured once
    // and handed to every in-process consumer in this process — image generation
    // and the agents turn path alike. Capturing it unconditionally (rather than
    // only when `foundation-image` is compiled) keeps "which other surface
    // happens to be enabled" from deciding whether an in-process consumer can
    // reach CloudRouter at all.
    #[cfg(feature = "foundation-cloudrouter")]
    #[allow(unused_mut, unused_variables)]
    let mut cloudrouter_open_surface: Option<axum::Router> = None;

    #[cfg(feature = "foundation-cloudrouter")]
    if workspace_surface_enabled(config, "sdkwork-cloudrouter") {
        // The module owns its OpenAPI enrichment now
        // (API_ASSEMBLY_SPEC §4.1.1): the gateway installs the dependency's
        // complete definition instead of restamping it per host.
        let module = sdkwork_api_cloudrouter_assembly::web_module_with_context_and_iam_audiences(
            sdkwork_api_cloudrouter_assembly::ApiAssemblyContext::cloud_gateway(),
            Some(iam_allowed_audiences),
        )
        .await
        .map_err(|message| workspace_build_error(config, "sdkwork-cloudrouter", message))?;
        // APPLICATION_GATEWAY_SPEC §2.3: a module composed into this process must
        // reach CloudRouter through an in-process dispatch adapter instead of an
        // HTTP base URL that would loop back into a listener. The contribution
        // router is CloudRouter's surface dispatcher: a dispatched open-api
        // request runs the full edge-runtime gateway pipeline (API-key
        // authentication and billing) exactly as an external HTTP request would.
        cloudrouter_open_surface = module
            .contributions()
            .first()
            .map(|contribution| contribution.router.clone());
        modules.push(module);
    }

    #[cfg(feature = "foundation-image")]
    if workspace_surface_enabled(config, "sdkwork-image") {
        // APPLICATION_GATEWAY_SPEC §2.3: when CloudRouter is composed
        // in-process, inject the embedded dispatch adapter so generation never
        // issues an HTTP request back into a listener. Without the embedded
        // CloudRouter surface (standalone CloudRouter deployments) the factory
        // falls back to the env-driven HTTP provider.
        #[cfg(not(all(feature = "foundation-image", feature = "foundation-cloudrouter")))]
        let embedded_provider: Option<
            std::sync::Arc<dyn sdkwork_image_generation_provider_spi::ImageGenerationProvider>,
        > = None;
        #[cfg(all(feature = "foundation-image", feature = "foundation-cloudrouter"))]
        let embedded_provider: Option<
            std::sync::Arc<dyn sdkwork_image_generation_provider_spi::ImageGenerationProvider>,
        > = cloudrouter_open_surface
            // Cloned, not moved: the same captured router is also installed for
            // the agents turn path further below (`axum::Router` clone is cheap).
            .clone()
            .filter(|_| workspace_surface_enabled(config, "sdkwork-cloudrouter"))
            .map(|router| {
                std::sync::Arc::new(
                    sdkwork_image_generation_provider_adapter::CloudRouterEmbeddedImageGenerationAdapter::from_env(
                        router,
                    ),
                ) as std::sync::Arc<dyn sdkwork_image_generation_provider_spi::ImageGenerationProvider>
            });
        let (module, background_processor) =
            sdkwork_api_image_assembly::web_module_with_pool_retaining_background_with_provider(
                pool.clone(),
                embedded_provider,
            )
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-image", message))?;
        modules.push(module);
        runtime.retain_background_task(background_processor);
    }

    #[cfg(feature = "foundation-community")]
    if workspace_surface_enabled(config, "sdkwork-community") {
        let module = sdkwork_api_community_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-community", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-dezhou")]
    if workspace_surface_enabled(config, "sdkwork-dezhou") {
        let module = sdkwork_api_dezhou_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-dezhou", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-doudizhu")]
    if workspace_surface_enabled(config, "sdkwork-doudizhu") {
        let module = sdkwork_api_doudizhu_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-doudizhu", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-mahjong")]
    if workspace_surface_enabled(config, "sdkwork-mahjong") {
        let module = sdkwork_api_mahjong_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-mahjong", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-xiangqi")]
    if workspace_surface_enabled(config, "sdkwork-xiangqi") {
        let module = sdkwork_api_xiangqi_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-xiangqi", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-notary")]
    if workspace_surface_enabled(config, "sdkwork-notary") {
        let module = sdkwork_api_notary_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-notary", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-news")]
    if workspace_surface_enabled(config, "sdkwork-news") {
        let module = sdkwork_api_news_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-news", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-assets")]
    if workspace_surface_enabled(config, "sdkwork-assets") {
        let module = sdkwork_api_assets_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-assets", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-drive")]
    if workspace_surface_enabled(config, "sdkwork-drive") {
        let postgres_pool = pool
            .as_postgres()
            .ok_or_else(|| {
                workspace_build_error(
                    config,
                    "sdkwork-drive",
                    "drive authoritative server requires a PostgreSQL pool".to_owned(),
                )
            })?
            .clone();
        let module = sdkwork_api_drive_assembly::web_module_with_postgres_pool(postgres_pool)
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-drive", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-sandbox")]
    if workspace_surface_enabled(config, "sdkwork-sandbox") {
        // The sandbox instance registry is PostgreSQL-authoritative; the
        // assembly owns its schema lifecycle, repositories, readiness and both
        // served faces (app-api + internal-api) behind one module, so the
        // gateway only supplies the process-shared pool.
        if pool.as_postgres().is_none() {
            return Err(workspace_build_error(
                config,
                "sdkwork-sandbox",
                "sandbox authoritative server requires a PostgreSQL pool".to_owned(),
            ));
        }
        let module = sdkwork_api_sandbox_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|error| workspace_build_error(config, "sdkwork-sandbox", error.to_string()))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-payment")]
    if workspace_surface_enabled(config, "sdkwork-payment") {
        let module = sdkwork_api_payment_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-payment", message))?;
        modules.push(module);
    }

    #[cfg(all(feature = "foundation-im", not(feature = "foundation-im-realtime")))]
    if workspace_surface_enabled(config, "sdkwork-im") {
        // IM owns process-wide shared database pools (sqlx host + r2d2) installed
        // exactly once per process; the assembly reuses that singleton.
        let (module, im_runtime) =
            sdkwork_api_im_assembly::web_module_with_realtime_bootstrap(None)
                .await
                .map_err(|message| workspace_build_error(config, "sdkwork-im", message))?;
        modules.push(module);
        runtime.retain_im_runtime(im_runtime);
    }

    #[cfg(all(feature = "foundation-im", feature = "foundation-im-realtime"))]
    if workspace_surface_enabled(config, "sdkwork-im") {
        // IM owns process-wide shared database pools (sqlx host + r2d2) installed
        // exactly once per process; the assembly reuses that singleton. When
        // realtime hosting is enabled (ADR-20260809-platform-gateway-realtime-hosting),
        // the session-gateway plane is embedded first so the assembly wires the
        // real plane (WebSocket upgrade + declared TCP/UDP/QUIC link binds)
        // instead of the in-memory default plane.
        let (module, im_runtime) = if config.realtime.enabled {
            let (module, im_runtime, plane) = bootstrap_im_realtime_contribution(config).await?;
            runtime.retain_realtime_plane(plane);
            (module, im_runtime)
        } else {
            sdkwork_api_im_assembly::web_module_with_realtime_bootstrap(None)
                .await
                .map_err(|message| workspace_build_error(config, "sdkwork-im", message))?
        };
        modules.push(module);
        runtime.retain_im_runtime(im_runtime);
    }

    #[cfg(feature = "foundation-deployments")]
    if workspace_surface_enabled(config, "sdkwork-deployments") {
        let module = sdkwork_api_deployments_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-deployments", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-inventory")]
    if workspace_surface_enabled(config, "sdkwork-inventory") {
        let module = sdkwork_api_inventory_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-inventory", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-invoice")]
    if workspace_surface_enabled(config, "sdkwork-invoice") {
        let module = sdkwork_api_invoice_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-invoice", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-portal")]
    if workspace_surface_enabled(config, "sdkwork-portal") {
        let module = sdkwork_api_portal_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-portal", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-shop")]
    if workspace_surface_enabled(config, "sdkwork-shop") {
        let module = sdkwork_api_shop_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-shop", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-voice")]
    if workspace_surface_enabled(config, "sdkwork-voice") {
        let module = sdkwork_api_voice_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-voice", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-appstore")]
    if workspace_surface_enabled(config, "sdkwork-appstore") {
        let module = sdkwork_api_appstore_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-appstore", message))?;
        modules.push(module);
    }

    // Container runtime never boots sdkwork-webserver: reverse proxy is host
    // nginx (`deployments/webserver/` / `docker/nginx/`), and the Web Server
    // product runs as its own containers when needed.
    #[cfg(feature = "foundation-webserver")]
    if workspace_surface_enabled(config, "sdkwork-webserver")
        && !container_runtime_skips_webserver()
    {
        let module = sdkwork_api_webserver_assembly::web_module_with_context(
            sdkwork_api_webserver_assembly::ApiAssemblyContext::cloud_gateway(),
        )
        .await
        .map_err(|message| workspace_build_error(config, "sdkwork-webserver", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-rtc")]
    if workspace_surface_enabled(config, "sdkwork-rtc") {
        let module = sdkwork_api_rtc_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-rtc", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-mail")]
    if workspace_surface_enabled(config, "sdkwork-mail") {
        let module = sdkwork_api_mail_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-mail", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-mcp")]
    if workspace_surface_enabled(config, "sdkwork-mcp") {
        let module = sdkwork_api_mcp_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-mcp", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-browser")]
    if workspace_surface_enabled(config, "sdkwork-browser") {
        let module = sdkwork_api_browser_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-browser", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-llm")]
    if workspace_surface_enabled(config, "sdkwork-llm") {
        let module = sdkwork_api_llm_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-llm", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-agents")]
    if workspace_surface_enabled(config, "sdkwork-agents") {
        let module = sdkwork_api_agents_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-agents", message))?;
        modules.push(module);
    }

    // APPLICATION_GATEWAY_SPEC §2.3 / APP_SDK_INTEGRATION_SPEC §5.2: the agents
    // turn path reaches CloudRouter for every chat completion. When this process
    // composes the CloudRouter assembly, the turn must dispatch into that surface
    // in-process instead of dialling this process' own listener — the self-loop
    // that produced the production `Bad gateway` incident, and whose correct
    // resolution (`no HTTP base URL`) surfaced as an unserviceable `50301` on
    // every turn. Installing the dispatcher here is the composition root's
    // obligation; without it the transport fails closed rather than falling back
    // to a loopback.
    //
    // The current CloudRouter all-in-one runtime installs both the CloudRouter
    // and Generations surfaces while it builds its served routers. Reusing
    // that installation is required: installing a second dispatcher trips the
    // process-global one-surface guard and logs an ERROR even though the first
    // (complete) router remains authoritative. Keep this fallback for older
    // CloudRouter assembly paths that return a contribution without installing
    // the agent runtime surfaces themselves.
    #[cfg(any(
        feature = "foundation-agents-cloudrouter-embedded",
        feature = "foundation-agents-generations-embedded"
    ))]
    let cloudrouter_surface_preinstalled =
        sdkwork_agents_tool_cloudrouter::embedded_cloudrouter_surface().is_some();

    #[cfg(feature = "foundation-agents-cloudrouter-embedded")]
    if workspace_surface_enabled(config, "sdkwork-agents") {
        if cloudrouter_surface_preinstalled {
            info!(
                workspace = "sdkwork-agents",
                "reusing the embedded cloud router turn surface installed by the CloudRouter \
                 runtime (no loopback HTTP base URL is used)"
            );
        } else {
            match cloudrouter_open_surface.clone() {
                Some(router) => {
                    let dispatcher: sdkwork_agents_tool_cloudrouter::EmbeddedSurfaceDispatcher =
                        std::sync::Arc::new(move |request: axum::extract::Request| {
                            let router = router.clone();
                            Box::pin(
                                async move { tower::ServiceExt::oneshot(router, request).await },
                            )
                        });
                    let installed =
                        sdkwork_agents_tool_cloudrouter::install_embedded_cloudrouter_surface(
                            dispatcher,
                        );
                    // `false` means an earlier installation was kept, so turns keep
                    // using the first surface. The transport layer already logged an
                    // error for it; do not claim this installation took effect.
                    if installed {
                        info!(
                            workspace = "sdkwork-agents",
                            "embedded cloud router turn surface installed for in-process dispatch \
                         (no loopback HTTP base URL is used)"
                        );
                    } else {
                        warn!(
                            workspace = "sdkwork-agents",
                            "an embedded cloud router turn surface was already installed; this \
                         composition root's router is NOT serving turns — check for a \
                         duplicated wiring path or a changed composition order"
                        );
                    }
                }
                None => {
                    warn!(
                        workspace = "sdkwork-agents",
                        "sdkwork-cloudrouter is declared as an embedded dependency surface but its \
                     contribution router was not captured; cloud router turns will fail closed \
                     until the assembly exposes one"
                    );
                }
            }
        }
    }

    #[cfg(feature = "foundation-generations")]
    if workspace_surface_enabled(config, "sdkwork-generations") {
        // The pricing engine is owned by Cloud Router. A platform gateway mounts
        // Generations as its own module while composing Cloud Router in the same
        // process, so the shared estimator Cloud Router built must be injected
        // here; otherwise `pricing/estimate` answers 501 on every deployment
        // that follows the standard platform composition.
        #[cfg(feature = "foundation-cloudrouter")]
        let generations_pricing_port = workspace_surface_enabled(config, "sdkwork-cloudrouter")
            .then(sdkwork_api_cloudrouter_assembly::generations_pricing_port)
            .flatten();
        #[cfg(not(feature = "foundation-cloudrouter"))]
        let generations_pricing_port: Option<
            std::sync::Arc<dyn sdkwork_api_generations_assembly::GenerationPricingPort>,
        > = None;
        let module = sdkwork_api_generations_assembly::web_module_with_pool_and_pricing(
            pool.clone(),
            generations_pricing_port.clone(),
        )
        .await
        .map_err(|message| workspace_build_error(config, "sdkwork-generations", message))?;
        // APPLICATION_GATEWAY_SPEC §2.3 / APP_SDK_INTEGRATION_SPEC §5.2: the
        // generations MCP tools reach the generations app-api exactly the way
        // the chat turn reaches CloudRouter — through the surface this
        // composition root mounted, never by dialling this process' own
        // published origin. The dispatcher needs the **served** router (the
        // contribution router is unwrapped because the host applies the Web
        // Framework once for the whole composition), so the assembly builds one
        // from the shared pool for this in-process consumer only.
        #[cfg(feature = "foundation-agents-generations-embedded")]
        let generations_app_surface =
            match sdkwork_api_generations_assembly::served_router_with_pool_and_pricing(
                pool.clone(),
                generations_pricing_port,
            )
            .await
            {
                Ok(router) => Some(router),
                Err(message) => {
                    warn!(
                        workspace = "sdkwork-generations",
                        error = %message,
                        "generations served surface could not be built for in-process MCP tool \
                         dispatch; generations tool calls will fail closed"
                    );
                    None
                }
            };
        modules.push(module);
        #[cfg(feature = "foundation-agents-generations-embedded")]
        if workspace_surface_enabled(config, "sdkwork-agents") {
            if cloudrouter_surface_preinstalled {
                info!(
                    workspace = "sdkwork-agents",
                    "reusing the embedded generations surface installed by the CloudRouter \
                     runtime for in-process MCP tool dispatch"
                );
            } else {
                match generations_app_surface {
                    Some(router) => {
                        let dispatcher: sdkwork_agents_tool_cloudrouter::EmbeddedSurfaceDispatcher =
                            std::sync::Arc::new(move |request: axum::extract::Request| {
                                let router = router.clone();
                                Box::pin(async move {
                                    tower::ServiceExt::oneshot(router, request).await
                                })
                            });
                        let installed =
                            sdkwork_api_agents_assembly::install_embedded_generations_surface(
                                dispatcher,
                            );
                        // `false` means an earlier installation was kept; the
                        // transport already logged an error for it.
                        if installed {
                            info!(
                                workspace = "sdkwork-agents",
                                "embedded generations surface installed for in-process MCP tool \
                             dispatch (no loopback HTTP base URL is used)"
                            );
                        } else {
                            warn!(
                                workspace = "sdkwork-agents",
                                "an embedded generations surface was already installed; this \
                             composition root's router is NOT serving generations tool calls — \
                             check for a duplicated wiring path or a changed composition order"
                            );
                        }
                    }
                    None => {
                        warn!(
                            workspace = "sdkwork-agents",
                            "sdkwork-generations is composed but its app-api router was not captured; \
                         generations tool calls will fail closed until the assembly exposes one"
                        );
                    }
                }
            }
        }
    }

    #[cfg(feature = "foundation-aiot")]
    if workspace_surface_enabled(config, "sdkwork-aiot") {
        let module = sdkwork_api_aiot_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-aiot", message))?;
        modules.push(module);
        #[cfg(feature = "foundation-aiot-realtime")]
        if config.aiot_realtime.enabled {
            let handle = bootstrap_aiot_realtime_contribution(config)?;
            runtime.retain_aiot_runtime(handle);
        }
    }

    #[cfg(feature = "foundation-promotion")]
    if workspace_surface_enabled(config, "sdkwork-promotion") {
        let module = sdkwork_api_promotion_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-promotion", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-knowledgebase")]
    if workspace_surface_enabled(config, "sdkwork-knowledgebase") {
        let knowledgebase_environment = std::env::var("SDKWORK_KNOWLEDGEBASE_ENVIRONMENT")
            .unwrap_or_else(|_| config.service.environment.clone());
        let module = sdkwork_api_knowledgebase_assembly::web_module_with_pool_for_environment(
            pool.clone(),
            &knowledgebase_environment,
        )
        .await
        .map_err(|message| workspace_build_error(config, "sdkwork-knowledgebase", message))?;
        // APPLICATION_GATEWAY_SPEC §2.3 / APP_SDK_INTEGRATION_SPEC §5.2: the
        // Agents knowledge grounding adapter must dispatch the retrieval request
        // into the mounted surface instead of dialling this process' own
        // listener. The dispatcher needs the served router (the contribution
        // router is unwrapped because the host applies the Web Framework once
        // for the whole composition), so the assembly builds one for this
        // in-process consumer only.
        #[cfg(feature = "foundation-agents-knowledgebase-embedded")]
        let knowledgebase_served_surface =
            match sdkwork_api_knowledgebase_assembly::served_router_with_pool(
                pool.clone(),
                &knowledgebase_environment,
            )
            .await
            {
                Ok(router) => Some(router),
                Err(message) => {
                    warn!(
                        workspace = "sdkwork-knowledgebase",
                        error = %message,
                        "knowledgebase served surface could not be built for in-process agent \
                         grounding; knowledge grounding will fail closed"
                    );
                    None
                }
            };
        modules.push(module);
        #[cfg(feature = "foundation-agents-knowledgebase-embedded")]
        if workspace_surface_enabled(config, "sdkwork-agents") {
            match knowledgebase_served_surface {
                Some(router) => {
                    let dispatcher: sdkwork_agents_tool_cloudrouter::EmbeddedSurfaceDispatcher =
                        std::sync::Arc::new(move |request: axum::extract::Request| {
                            let router = router.clone();
                            Box::pin(
                                async move { tower::ServiceExt::oneshot(router, request).await },
                            )
                        });
                    let installed =
                        sdkwork_api_agents_assembly::install_embedded_knowledgebase_surface(
                            dispatcher,
                        );
                    if installed {
                        info!(
                            workspace = "sdkwork-agents",
                            "embedded knowledgebase surface installed for in-process agent \
                             grounding (no loopback HTTP base URL is used)"
                        );
                    } else {
                        warn!(
                            workspace = "sdkwork-agents",
                            "an embedded knowledgebase surface was already installed; this \
                             composition root's router is NOT serving knowledge grounding"
                        );
                    }
                }
                None => {
                    warn!(
                        workspace = "sdkwork-agents",
                        "sdkwork-knowledgebase is composed but its served router was not built; \
                         knowledge grounding will fail closed"
                    );
                }
            }
        }
    }

    #[cfg(feature = "foundation-customerservice")]
    if workspace_surface_enabled(config, "sdkwork-customerservice") {
        let module = sdkwork_api_customerservice_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-customerservice", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-manager")]
    if workspace_surface_enabled(config, "sdkwork-manager") {
        let module = sdkwork_api_manager_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-manager", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-cms")]
    if workspace_surface_enabled(config, "sdkwork-cms") {
        let module = sdkwork_api_cms_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-cms", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-forum")]
    if workspace_surface_enabled(config, "sdkwork-forum") {
        let module = sdkwork_api_forum_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-forum", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-modelkit")]
    if workspace_surface_enabled(config, "sdkwork-modelkit") {
        let module = sdkwork_api_modelkit_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-modelkit", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-account")]
    if workspace_surface_enabled(config, "sdkwork-account") {
        let module = sdkwork_api_account_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-account", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-catalog")]
    if workspace_surface_enabled(config, "sdkwork-catalog") {
        let module = sdkwork_api_catalog_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-catalog", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-gameengine")]
    if workspace_surface_enabled(config, "sdkwork-gameengine") {
        let module = sdkwork_api_gameengine_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-gameengine", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-local-router")]
    if workspace_surface_enabled(config, "sdkwork-local-router") {
        // The bundle carries the owner runtime handle; its background tasks are
        // detached process-lifetime workers, so the gateway installs only the
        // module and never binds the local-router listener.
        let module = sdkwork_api_local_router_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-local-router", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-appbase-data")]
    if workspace_surface_enabled(config, "sdkwork-appbase") {
        let module = sdkwork_api_appbase_assembly::web_module()
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-appbase", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-birdcoder")]
    if workspace_surface_enabled(config, "sdkwork-birdcoder") {
        let module = sdkwork_api_birdcoder_assembly::web_module()
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-birdcoder", message))?;
        modules.push(module);
    }

    // The new BirdCoder2 app system: one assembly owns the mobile App API
    // (`/app/v3/api/birdcoder`), the host-runtime Internal API
    // (`/internal/v3/api/birdcoder`), and the installation identity App API
    // (`/app/v3/api/installation`) the About surface reads. Mounting one module
    // keeps the relay surfaces on the same in-process host registry
    // (API_ASSEMBLY_SPEC §4.1.1); splitting them would break pairing, lease, and
    // turn ownership across the two ends.
    #[cfg(feature = "foundation-birdcoder2")]
    if workspace_surface_enabled(config, "sdkwork-birdcoder2") {
        let module = sdkwork_api_birdcoder2_assembly::web_module()
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-birdcoder2", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-canvas")]
    if workspace_surface_enabled(config, "sdkwork-canvas") {
        let module = sdkwork_api_canvas_assembly::web_module()
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-canvas", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-company")]
    if workspace_surface_enabled(config, "sdkwork-company") {
        let module = sdkwork_api_company_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-company", message))?;
        modules.push(module);
    }

    // Cross-type favorites (`/app/v3/api/collections`). The assembly owns the
    // route manifest, OpenAPI definition, PostgreSQL schema lifecycle and
    // readiness; the gateway supplies the process-shared pool only.
    #[cfg(feature = "foundation-collections")]
    if workspace_surface_enabled(config, "sdkwork-collections") {
        let module = sdkwork_api_collections_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-collections", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-feeds")]
    if workspace_surface_enabled(config, "sdkwork-feeds") {
        let module = sdkwork_api_feeds_assembly::web_module()
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-feeds", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-github")]
    if workspace_surface_enabled(config, "sdkwork-github") {
        let module = sdkwork_api_github_assembly::web_module()
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-github", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-log")]
    if workspace_surface_enabled(config, "sdkwork-log") {
        let module = sdkwork_api_log_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-log", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-messaging")]
    if workspace_surface_enabled(config, "sdkwork-messaging") {
        let module = sdkwork_api_messaging_assembly::web_module()
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-messaging", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-notes")]
    if workspace_surface_enabled(config, "sdkwork-notes") {
        let module = sdkwork_api_notes_assembly::web_module()
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-notes", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-search")]
    if workspace_surface_enabled(config, "sdkwork-search") {
        let module = sdkwork_api_search_assembly::web_module()
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-search", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-settings")]
    if workspace_surface_enabled(config, "sdkwork-settings") {
        // The settings surface stores its CORS policy and preferences in
        // PostgreSQL only (DATABASE_SPEC: authoritative-server persistence is
        // PostgreSQL). `DatabasePool` carries a compile-time `Sqlite` variant
        // whenever any crate in the build graph enables
        // `sdkwork-database-sqlx/sqlite`, so this binding must handle that
        // variant explicitly instead of assuming a single-variant enum.
        let DatabasePool::Postgres(pg_pool, _) = pool else {
            return Err(workspace_build_error(
                config,
                "sdkwork-settings",
                "the embedded sdkwork-settings surface requires a PostgreSQL pool".to_owned(),
            ));
        };
        let cors_authorizer = Arc::new(GatewaySettingsCorsAuthorizer(
            crate::platform_authority::IamPlatformAuthority::new(pg_pool.clone(), config),
        ));
        let module = sdkwork_api_settings_assembly::web_module_with_pool_and_cors_authorizer(
            pool.clone(),
            cors_authorizer,
        )
        .await
        .map_err(|message| workspace_build_error(config, "sdkwork-settings", message))?;
        modules.push(module);
    }

    #[cfg(feature = "foundation-plugins")]
    if workspace_surface_enabled(config, "sdkwork-plugins") {
        let module = sdkwork_api_plugins_assembly::web_module_with_pool(pool.clone())
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-plugins", message))?;
        modules.push(module);
    }

    Ok(EmbeddedDependencyBootstrap { modules, runtime })
}

#[cfg(feature = "foundation-settings")]
struct GatewaySettingsCorsAuthorizer(crate::platform_authority::IamPlatformAuthority);

#[cfg(feature = "foundation-settings")]
impl sdkwork_api_settings_assembly::PlatformCorsAuthorizer for GatewaySettingsCorsAuthorizer {
    fn is_platform_cors_admin<'a>(
        &'a self,
        ctx: &'a sdkwork_web_core::WebRequestContext,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool, String>> + Send + 'a>>
    {
        use crate::platform_authority::PlatformAuthority;
        self.0.is_platform_admin(ctx)
    }
}

fn workspace_surface_enabled(config: &GatewayRuntimeConfig, workspace: &str) -> bool {
    config
        .dependency_surfaces
        .iter()
        .any(|surface| surface.workspace == workspace)
}

/// Only compiled when the webserver surface is: the sole call site sits behind
/// `#[cfg(feature = "foundation-webserver")]`, and container image profiles
/// deliberately omit that feature (container runtime never boots sdkwork-webserver).
#[cfg(feature = "foundation-webserver")]
fn container_runtime_skips_webserver() -> bool {
    match std::env::var("SDKWORK_API_CLOUD_GATEWAY_RUNTIME_TARGET") {
        Ok(value) => value.eq_ignore_ascii_case("container"),
        Err(_) => false,
    }
}

/// Bootstraps the embedded IM realtime plane and the IM Web Module wired to that
/// plane (`ADR-20260809-platform-gateway-realtime-hosting`).
///
/// Order matters: the plane resolves membership-gated scope access from the IM
/// process-shared pools, so those pools must be installed first (idempotent;
/// the module reuses the same singleton pools).
///
/// The returned IM runtime is handed back to the host because IM background
/// workers must be aborted on gateway shutdown.
#[cfg(feature = "foundation-im-realtime")]
async fn bootstrap_im_realtime_contribution(
    config: &GatewayRuntimeConfig,
) -> Result<
    (
        WebModule,
        sdkwork_api_im_assembly::ApiAssemblyRuntime,
        session_gateway::GatewayEmbeddedRealtimePlane,
    ),
    GatewayRuntimeError,
> {
    sdkwork_im_database_pool::bootstrap_im_process_database_pools_from_env()
        .await
        .map_err(|message| workspace_build_error(config, "sdkwork-im", message))?;
    let plane = session_gateway::bootstrap_gateway_embedded_realtime_plane()
        .await
        .map_err(|message| workspace_build_error(config, "sdkwork-im", message))?;
    let (module, im_runtime) =
        sdkwork_api_im_assembly::web_module_with_realtime_bootstrap(Some(&plane.bootstrap))
            .await
            .map_err(|message| workspace_build_error(config, "sdkwork-im", message))?;
    Ok((module, im_runtime, plane))
}

#[cfg(feature = "foundation-aiot-realtime")]
fn bootstrap_aiot_realtime_contribution(
    config: &GatewayRuntimeConfig,
) -> Result<sdkwork_aiot_device_edge_runtime::DeviceEdgeRuntimeHandle, GatewayRuntimeError> {
    sdkwork_aiot_device_edge_runtime::spawn_device_edge_runtime(
        sdkwork_aiot_device_edge_runtime::DeviceEdgeRuntimeConfig {
            bind_addr: config.aiot_realtime.bind.clone(),
            mqtt_bridge_enabled: Some(config.aiot_realtime.mqtt_bridge_enabled),
        },
    )
    .map_err(|message| workspace_build_error(config, "sdkwork-aiot", message))
}

fn workspace_build_error(
    config: &GatewayRuntimeConfig,
    workspace: &str,
    message: String,
) -> GatewayRuntimeError {
    let service_id = config
        .dependency_surfaces
        .iter()
        .find(|surface| surface.workspace == workspace)
        .map(|surface| surface.service_id.clone())
        .unwrap_or_else(|| workspace.to_owned());
    GatewayRuntimeError::EmbeddedRouterBuild {
        service_id,
        message,
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use sdkwork_api_cloud_gateway_config::GatewayRuntimeConfig;

    #[cfg(any(feature = "foundation-community", feature = "foundation-collections"))]
    use super::bootstrap_embedded_dependency_contributions;
    use super::workspace_surface_enabled;

    /// The platform gateway mounts Generations as its own module while Cloud
    /// Router owns the credit estimator. Without this injection every
    /// `POST /app/v3/api/generations/pricing/estimate` answered 501 in
    /// production even though Cloud Router was composed in the same process.
    #[test]
    fn generations_module_receives_the_cloudrouter_pricing_port() {
        let source = include_str!("embedded_dependency_routes.rs");
        assert!(source.contains("web_module_with_pool_and_pricing"));
        assert!(source.contains("served_router_with_pool_and_pricing"));
        assert!(source.contains("generations_pricing_port"));
    }

    #[test]
    fn contribution_selection_uses_declared_workspace_ownership() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let config = GatewayRuntimeConfig::from_application_root(root)
            .expect("gateway application manifest parses");

        assert!(workspace_surface_enabled(&config, "sdkwork-iam"));
        assert!(workspace_surface_enabled(&config, "sdkwork-order"));
        assert!(workspace_surface_enabled(&config, "sdkwork-membership"));
        assert!(workspace_surface_enabled(&config, "sdkwork-skills"));
        assert!(workspace_surface_enabled(&config, "sdkwork-prompts"));
        assert!(workspace_surface_enabled(&config, "sdkwork-documents"));
        assert!(workspace_surface_enabled(&config, "sdkwork-course"));
        assert!(workspace_surface_enabled(&config, "sdkwork-image"));
        assert!(workspace_surface_enabled(&config, "sdkwork-community"));
        assert!(workspace_surface_enabled(&config, "sdkwork-dezhou"));
        assert!(workspace_surface_enabled(&config, "sdkwork-doudizhu"));
        assert!(workspace_surface_enabled(&config, "sdkwork-mahjong"));
        assert!(workspace_surface_enabled(&config, "sdkwork-xiangqi"));
        assert!(workspace_surface_enabled(&config, "sdkwork-notary"));
        assert!(workspace_surface_enabled(&config, "sdkwork-news"));
        assert!(workspace_surface_enabled(&config, "sdkwork-assets"));
        assert!(workspace_surface_enabled(&config, "sdkwork-drive"));
        assert!(workspace_surface_enabled(&config, "sdkwork-payment"));
        assert!(workspace_surface_enabled(&config, "sdkwork-im"));
        assert!(workspace_surface_enabled(&config, "sdkwork-deployments"));
        assert!(workspace_surface_enabled(&config, "sdkwork-cloudrouter"));
        assert!(workspace_surface_enabled(&config, "sdkwork-inventory"));
        assert!(workspace_surface_enabled(&config, "sdkwork-invoice"));
        assert!(workspace_surface_enabled(&config, "sdkwork-portal"));
        assert!(workspace_surface_enabled(&config, "sdkwork-shop"));
        assert!(workspace_surface_enabled(&config, "sdkwork-voice"));
        assert!(workspace_surface_enabled(&config, "sdkwork-appstore"));
        assert!(workspace_surface_enabled(&config, "sdkwork-rtc"));
        assert!(workspace_surface_enabled(&config, "sdkwork-mail"));
        assert!(workspace_surface_enabled(&config, "sdkwork-mcp"));
        assert!(workspace_surface_enabled(&config, "sdkwork-browser"));
        assert!(workspace_surface_enabled(&config, "sdkwork-llm"));
        assert!(workspace_surface_enabled(&config, "sdkwork-agents"));
        assert!(workspace_surface_enabled(&config, "sdkwork-generations"));
        assert!(workspace_surface_enabled(&config, "sdkwork-aiot"));
        assert!(workspace_surface_enabled(&config, "sdkwork-promotion"));
        assert!(workspace_surface_enabled(&config, "sdkwork-knowledgebase"));
        assert!(workspace_surface_enabled(
            &config,
            "sdkwork-customerservice"
        ));
        assert!(workspace_surface_enabled(&config, "sdkwork-manager"));
        assert!(workspace_surface_enabled(&config, "sdkwork-cms"));
        assert!(workspace_surface_enabled(&config, "sdkwork-forum"));
        assert!(workspace_surface_enabled(&config, "sdkwork-modelkit"));
        assert!(workspace_surface_enabled(&config, "sdkwork-account"));
        assert!(workspace_surface_enabled(&config, "sdkwork-catalog"));
        assert!(workspace_surface_enabled(&config, "sdkwork-gameengine"));
        assert!(workspace_surface_enabled(&config, "sdkwork-local-router"));
        assert!(workspace_surface_enabled(&config, "sdkwork-appbase"));
        assert!(workspace_surface_enabled(&config, "sdkwork-birdcoder"));
        assert!(workspace_surface_enabled(&config, "sdkwork-birdcoder2"));
        assert!(workspace_surface_enabled(&config, "sdkwork-canvas"));
        assert!(workspace_surface_enabled(&config, "sdkwork-collections"));
        assert!(workspace_surface_enabled(&config, "sdkwork-company"));
        assert!(workspace_surface_enabled(&config, "sdkwork-feeds"));
        assert!(workspace_surface_enabled(&config, "sdkwork-github"));
        assert!(workspace_surface_enabled(&config, "sdkwork-log"));
        assert!(workspace_surface_enabled(&config, "sdkwork-messaging"));
        assert!(workspace_surface_enabled(&config, "sdkwork-notes"));
        assert!(workspace_surface_enabled(&config, "sdkwork-search"));
        assert!(workspace_surface_enabled(&config, "sdkwork-settings"));
        assert!(workspace_surface_enabled(&config, "sdkwork-plugins"));
        assert!(!workspace_surface_enabled(&config, "unknown-workspace"));
    }

    #[cfg(feature = "foundation-community")]
    #[tokio::test]
    #[ignore = "requires an explicit, initialized PostgreSQL integration profile"]
    async fn community_contribution_uses_the_process_shared_pool() {
        std::env::set_var("SDKWORK_DATABASE_AUTO_MIGRATE", "false");
        std::env::set_var("SDKWORK_DATABASE_SEED_ON_BOOT", "false");

        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut config = GatewayRuntimeConfig::from_application_root(root)
            .expect("gateway application manifest parses");
        config.dependency_surfaces.retain(|surface| {
            matches!(
                surface.workspace.as_str(),
                "sdkwork-iam" | "sdkwork-community"
            )
        });

        let pool = crate::embedded_database_bootstrap::bootstrap_embedded_databases(&config)
            .await
            .expect("bootstrap process database pool")
            .expect("embedded profile requires PostgreSQL");
        let bootstrap = bootstrap_embedded_dependency_contributions(&config, &pool)
            .await
            .expect("assemble embedded IAM and Community web modules");
        let community = bootstrap
            .modules
            .iter()
            .find(|module| module.owner() == "sdkwork-community")
            .expect("Community module is selected");
        let contribution = community
            .contributions()
            .first()
            .expect("Community module carries its route contribution");

        assert_eq!(contribution.route_manifest.routes().len(), 26);
        contribution
            .readiness_check
            .check()
            .await
            .expect("Community module uses the healthy process pool");

        drop(bootstrap);
        pool.close().await;
    }

    /// The Collections App API is composed as an owner module, not proxied: its
    /// six declared operations come from the module's own route manifest and
    /// its readiness answers from the process-shared pool.
    #[cfg(feature = "foundation-collections")]
    #[tokio::test]
    #[ignore = "requires an explicit, initialized PostgreSQL integration profile"]
    async fn collections_contribution_serves_the_declared_app_surface() {
        std::env::set_var("SDKWORK_DATABASE_AUTO_MIGRATE", "false");
        std::env::set_var("SDKWORK_DATABASE_SEED_ON_BOOT", "false");

        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut config = GatewayRuntimeConfig::from_application_root(root)
            .expect("gateway application manifest parses");
        config.dependency_surfaces.retain(|surface| {
            matches!(
                surface.workspace.as_str(),
                "sdkwork-iam" | "sdkwork-collections"
            )
        });

        let pool = crate::embedded_database_bootstrap::bootstrap_embedded_databases(&config)
            .await
            .expect("bootstrap process database pool")
            .expect("embedded profile requires PostgreSQL");
        let bootstrap = bootstrap_embedded_dependency_contributions(&config, &pool)
            .await
            .expect("assemble embedded IAM and Collections web modules");
        let collections = bootstrap
            .modules
            .iter()
            .find(|module| module.owner() == "sdkwork-collections")
            .expect("Collections module is selected");
        let contribution = collections
            .contributions()
            .first()
            .expect("Collections module carries its route contribution");

        let routes = contribution.route_manifest.routes();
        assert_eq!(routes.len(), 6);
        assert!(
            routes
                .iter()
                .any(|route| route.path == "/app/v3/api/collections"),
            "the listing route must be part of the composed manifest: {routes:?}"
        );
        assert!(routes
            .iter()
            .all(|route| route.path.starts_with("/app/v3/api/collections")));
        contribution
            .readiness_check
            .check()
            .await
            .expect("Collections module uses the healthy process pool");

        drop(bootstrap);
        pool.close().await;
    }
}
