use std::{collections::HashMap, env, net::SocketAddr};

use anyhow::{anyhow, Context};
use opentelemetry::trace::TracerProvider as _;
use opentelemetry_otlp::WithExportConfig;
#[cfg(not(all(feature = "foundation-appbase", feature = "foundation-im-realtime")))]
use sdkwork_api_cloud_gateway::build_sdkwork_api_cloud_gateway_router;
#[cfg(any(
    all(feature = "foundation-appbase", feature = "foundation-im-realtime"),
    feature = "foundation-aiot-realtime"
))]
use sdkwork_api_cloud_gateway::build_sdkwork_api_cloud_gateway_router_with_embedded_realtime;
use sdkwork_api_cloud_gateway::{
    database_provisioning::provision_databases,
    embedded_database_bootstrap::{
        bootstrap_embedded_database_schemas, bootstrap_embedded_databases,
        migrate_embedded_databases, seed_embedded_databases,
    },
    load_gateway_config,
};
use sdkwork_api_cloud_gateway_config::GatewayRuntimeConfig;
#[cfg(feature = "foundation-appbase")]
use sdkwork_iam_bootstrap::{
    describe_postgres_deployment_account, ensure_postgres_deployment_account,
    reset_postgres_deployment_account_password, DeploymentAccountCreateOutcome,
    DEPLOYMENT_ACCOUNT_PASSWORD_ENV,
};
use tokio::net::TcpListener;
use tracing::info;
use tracing_subscriber::{
    filter::Filtered, fmt, layer::SubscriberExt, util::SubscriberInitExt, EnvFilter,
};

const GATEWAY_RUNTIME_STACK_SIZE: usize = 16 * 1024 * 1024;
const PROVISION_DATABASES_ARG: &str = "--provision-databases";
const BOOTSTRAP_DATABASES_ARG: &str = "--bootstrap-databases";
const MIGRATE_DATABASES_ARG: &str = "--migrate-databases";
const SEED_DATABASES_ARG: &str = "--seed-databases";
const ACCOUNT_CREATE_ARG: &str = "--account-create";
const ACCOUNT_SET_PASSWORD_ARG: &str = "--account-set-password";
const ACCOUNT_STATUS_ARG: &str = "--account-status";
const HELP_ARGS: [&str; 2] = ["-h", "--help"];
const VERSION_ARGS: [&str; 2] = ["-V", "--version"];

/// Canonical deployment-profile variable read by every Rust SDK consumer
/// (`APP_SDK_INTEGRATION_SPEC.md` §5.2). It is the single split-vs-embedded
/// authority in the process.
const DEPLOYMENT_PROFILE_ENV: &str = "SDKWORK_DEPLOYMENT_PROFILE";
/// Application-scoped alias the gateway's own launch scripts declare.
const GATEWAY_DEPLOYMENT_PROFILE_ENV: &str = "SDKWORK_API_CLOUD_GATEWAY_DEPLOYMENT_PROFILE";
/// Profile used when the deployment declares none: the application manifest's
/// default and the only profile in which this binary composes every dependency
/// surface (`agent.app.config.json` `runtime.defaultDeploymentProfile`).
const DEFAULT_DEPLOYMENT_PROFILE: &str = "standalone";
const DEPLOYMENT_PROFILES: [&str; 2] = ["standalone", "cloud"];

#[derive(Clone, Debug, Eq, PartialEq)]
enum ProcessMode {
    Serve,
    ProvisionDatabases,
    BootstrapDatabases,
    MigrateDatabases,
    SeedDatabases,
    AccountCreate(String),
    AccountSetPassword(String),
    AccountStatus(String),
    Help,
    Version,
}

/// Installs the payment provider credential cipher when the deployment mounts a
/// master key file.
///
/// The unified gateway composes the payment surfaces, so tenant PSP credentials
/// stored as ciphertext must be decryptable in this process. Without it every
/// tenant-configured provider degrades to "provider is not configured", and the
/// checkout falls back to the unenriched path. A missing key file is not an
/// error (deployments may keep credentials in the environment), and an
/// already-installed cipher wins.
fn install_payment_credential_cipher_from_env() {
    use std::sync::Arc;
    if sdkwork_payment_providers::payment_credential_cipher_is_installed() {
        return;
    }
    let Some(path) = normalized_env("SDKWORK_PAYMENT_CREDENTIAL_MASTER_KEY_FILE") else {
        return;
    };
    match sdkwork_payment_providers::LocalFilePaymentCredentialCipher::load(&path) {
        Ok(cipher) => {
            let _ = sdkwork_payment_providers::install_payment_credential_cipher(Arc::new(cipher));
        }
        Err(error) => {
            tracing::warn!(
                %error,
                "payment credential master key could not be loaded; tenant PSP credentials stay unreadable"
            );
        }
    }
}

fn main() -> anyhow::Result<()> {
    let process_mode = process_mode_from_args(env::args().skip(1));
    match &process_mode {
        ProcessMode::Help => {
            print_help();
            return Ok(());
        }
        ProcessMode::Version => {
            println!("sdkwork-api-cloud-gateway {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        ProcessMode::Serve
        | ProcessMode::ProvisionDatabases
        | ProcessMode::BootstrapDatabases
        | ProcessMode::MigrateDatabases
        | ProcessMode::SeedDatabases
        | ProcessMode::AccountCreate(_)
        | ProcessMode::AccountSetPassword(_)
        | ProcessMode::AccountStatus(_) => {}
    }

    publish_deployment_profile()?;
    install_process_crypto_provider()?;
    install_payment_credential_cipher_from_env();
    if matches!(
        &process_mode,
        ProcessMode::BootstrapDatabases | ProcessMode::MigrateDatabases
    ) {
        // SAFETY: this happens before the Tokio runtime or any worker thread is
        // created. The explicit lifecycle command must apply pending modules
        // even when the service runtime keeps auto-migration disabled.
        unsafe { env::set_var("SDKWORK_DATABASE_AUTO_MIGRATE", "true") };
        // Mark the process as the explicit lifecycle command so dependency-owned
        // production/staging guards (Cloud Router, Models, ...) admit this
        // operator path while plain runtime processes stay fail-closed.
        unsafe { env::set_var("SDKWORK_DATABASE_LIFECYCLE_COMMAND", "migrate") };
    }
    if matches!(&process_mode, ProcessMode::SeedDatabases) {
        // Mark the explicit seed command so dependency-owned lifecycle guards
        // admit the operator path; seeding remains ledger-guarded and must run
        // after the schema migration phase.
        unsafe { env::set_var("SDKWORK_DATABASE_LIFECYCLE_COMMAND", "seed") };
    }

    std::thread::Builder::new()
        .name("sdkwork-api-cloud-gateway-runtime".to_owned())
        .stack_size(GATEWAY_RUNTIME_STACK_SIZE)
        .spawn(move || run_gateway_process(process_mode))
        .context("failed to spawn the gateway runtime thread")?
        .join()
        .map_err(|_| anyhow!("gateway runtime thread panicked"))?
}

/// Publishes the process' canonical deployment profile before the runtime
/// thread, the dependency assemblies, and every SDK consumer start.
///
/// The gateway is a composition root. Its container and launch scripts declare
/// the profile under the application-scoped alias, while every embedded
/// dependency SDK resolves split-versus-embedded from
/// `SDKWORK_DEPLOYMENT_PROFILE` (`APP_SDK_INTEGRATION_SPEC.md` §5.2). Missing
/// that publication is a silent correctness defect: the agents turn path
/// classifies the process as `split`, skips the in-process Cloud Router surface
/// the composition root installed, and dials the split default
/// `http://127.0.0.1:3900` — a port this process does not own when the listener
/// moved to `0.0.0.0:8080` (the production `50301` incident).
///
/// Resolution order: the explicit canonical value, then the application-scoped
/// alias, then the manifest default. A value outside `standalone`/`cloud` fails
/// bootstrap instead of letting different consumers disagree about the mode.
fn publish_deployment_profile() -> anyhow::Result<()> {
    let explicit = normalized_env(DEPLOYMENT_PROFILE_ENV);
    let app_scoped = normalized_env(GATEWAY_DEPLOYMENT_PROFILE_ENV);
    let profile = explicit
        .clone()
        .or_else(|| app_scoped.clone())
        .unwrap_or_else(|| DEFAULT_DEPLOYMENT_PROFILE.to_owned());
    if !DEPLOYMENT_PROFILES.contains(&profile.as_str()) {
        return Err(anyhow!(
            "invalid deployment profile `{profile}`: {DEPLOYMENT_PROFILE_ENV} and \
             {GATEWAY_DEPLOYMENT_PROFILE_ENV} accept only {}",
            DEPLOYMENT_PROFILES.join(" or ")
        ));
    }
    if let (Some(explicit), Some(app_scoped)) = (&explicit, &app_scoped) {
        if explicit != app_scoped {
            // The canonical value is the operator's explicit choice; keep it,
            // but make the contradiction visible instead of letting two parts
            // of the process silently disagree about their own mode.
            eprintln!(
                "warning: {DEPLOYMENT_PROFILE_ENV}={explicit} disagrees with \
                 {GATEWAY_DEPLOYMENT_PROFILE_ENV}={app_scoped}; keeping the canonical value"
            );
        }
    }
    // SAFETY: called from `main` before the gateway runtime thread, the
    // embedded dependency assemblies, and any request worker start.
    unsafe { env::set_var(DEPLOYMENT_PROFILE_ENV, &profile) };
    Ok(())
}

fn normalized_env(key: &str) -> Option<String> {
    env::var(key)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn run_gateway_process(process_mode: ProcessMode) -> anyhow::Result<()> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("failed to build the gateway Tokio runtime")?
        .block_on(run_gateway(process_mode))
}

async fn run_gateway(process_mode: ProcessMode) -> anyhow::Result<()> {
    sdkwork_database_sqlx::enable_process_shared_database_pool();

    let env = env::vars().collect::<HashMap<_, _>>();
    let mut config = load_gateway_config(env::args().skip(1), &env, ".")?;
    init_tracing(&config)?;
    info!(
        deployment_profile = %env::var(DEPLOYMENT_PROFILE_ENV).unwrap_or_default(),
        "canonical deployment profile published for embedded SDK consumers"
    );
    if matches!(&process_mode, ProcessMode::ProvisionDatabases) {
        let report = provision_databases(&config).await?;
        info!(
            role_created = report.role_created,
            database_created = report.database_created,
            schema_created = report.schema_created,
            extensions = ?report.extensions_converged,
            warnings = report.warnings,
            "sdkwork api gateway database provisioning completed"
        );
        return Ok(());
    }
    if matches!(&process_mode, ProcessMode::BootstrapDatabases) {
        bootstrap_embedded_database_schemas(&config).await?;
        info!("sdkwork api gateway database schema bootstrap completed");
        return Ok(());
    }
    if matches!(&process_mode, ProcessMode::MigrateDatabases) {
        migrate_embedded_databases(&config)
            .await?
            .ok_or_else(|| anyhow!("no embedded database modules are enabled"))?;
        info!("sdkwork api gateway database migration completed");
        return Ok(());
    }
    if matches!(&process_mode, ProcessMode::SeedDatabases) {
        seed_embedded_databases(&config).await?;
        info!("sdkwork api gateway database seed completed");
        return Ok(());
    }
    if matches!(
        &process_mode,
        ProcessMode::AccountCreate(_)
            | ProcessMode::AccountSetPassword(_)
            | ProcessMode::AccountStatus(_)
    ) {
        run_deployment_account_command(&config, &process_mode).await?;
        return Ok(());
    }
    let bind: SocketAddr = config
        .server
        .bind
        .parse()
        .with_context(|| format!("invalid bind address `{}`", config.server.bind))?;
    publish_embedded_cloudrouter_ingress(&config);

    // Bind first so the registry can publish the exact port this process owns,
    // then install the registry resolver BEFORE any dependency assembly builds
    // an HTTP SDK client. Embedded consumers (generations media providers,
    // canvas/notes/course drive facades, image host, ...) construct their
    // clients during router construction, so a resolver installed afterwards
    // would be invisible to them and they would keep the configured fallback.
    let listener = TcpListener::bind(bind).await?;
    let local_addr = listener.local_addr()?;
    // Embedded consumers resolve this process through the HTTP service registry
    // and call back over the advertised private endpoint, so that origin is an
    // accepted Host regardless of the public-domain allowlist.
    sdkwork_api_cloud_gateway::service_registry::accept_own_published_origin(
        &mut config,
        local_addr,
    );
    let registry_config = config.clone();
    // Registration is fail-open: a registry outage degrades to the authored
    // topology values instead of failing startup.
    let service_registry =
        sdkwork_api_cloud_gateway::service_registry::ServiceRegistryRuntime::start(
            &registry_config,
            local_addr,
        )
        .await;

    // The realtime builder additionally returns shutdown handles so the
    // embedded IM realtime plane (WebSocket upgrade + TCP/UDP/QUIC link
    // listeners) drains its routes before the process exits.
    #[cfg(any(
        all(feature = "foundation-appbase", feature = "foundation-im-realtime"),
        feature = "foundation-aiot-realtime"
    ))]
    let (app, shutdown) =
        build_sdkwork_api_cloud_gateway_router_with_embedded_realtime(config).await?;
    #[cfg(not(any(
        all(feature = "foundation-appbase", feature = "foundation-im-realtime"),
        feature = "foundation-aiot-realtime"
    )))]
    let app = build_sdkwork_api_cloud_gateway_router(config).await?;

    info!(%local_addr, "sdkwork api gateway listening");
    // Connect info carries the unspoofable socket peer into the router, so
    // per-IP rate limits identify east-west registry calls and direct clients
    // instead of collapsing every peer into one shared bucket.
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;

    if let Some(service_registry) = service_registry {
        service_registry.shutdown().await;
    }

    #[cfg(any(
        all(feature = "foundation-appbase", feature = "foundation-im-realtime"),
        feature = "foundation-aiot-realtime"
    ))]
    shutdown.shutdown().await;

    Ok(())
}

fn process_mode_from_args<I, S>(args: I) -> ProcessMode
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let args: Vec<String> = args
        .into_iter()
        .map(|argument| argument.as_ref().to_owned())
        .collect();
    let mut mode = ProcessMode::Serve;
    let mut index = 0;
    while index < args.len() {
        let argument = args[index].as_str();
        if HELP_ARGS.contains(&argument) {
            return ProcessMode::Help;
        }
        if VERSION_ARGS.contains(&argument) {
            return ProcessMode::Version;
        }
        if argument == PROVISION_DATABASES_ARG {
            mode = ProcessMode::ProvisionDatabases;
        }
        if argument == BOOTSTRAP_DATABASES_ARG {
            mode = ProcessMode::BootstrapDatabases;
        }
        if argument == MIGRATE_DATABASES_ARG {
            mode = ProcessMode::MigrateDatabases;
        }
        if argument == SEED_DATABASES_ARG {
            mode = ProcessMode::SeedDatabases;
        }
        if matches!(
            argument,
            ACCOUNT_CREATE_ARG | ACCOUNT_SET_PASSWORD_ARG | ACCOUNT_STATUS_ARG
        ) {
            let value = args
                .get(index + 1)
                .filter(|value| !value.starts_with("--"))
                .cloned()
                .unwrap_or_default();
            mode = match argument {
                ACCOUNT_CREATE_ARG => ProcessMode::AccountCreate(value),
                ACCOUNT_SET_PASSWORD_ARG => ProcessMode::AccountSetPassword(value),
                ACCOUNT_STATUS_ARG => ProcessMode::AccountStatus(value),
                _ => unreachable!("matched deployment account option"),
            };
            index += 1;
        }
        index += 1;
    }
    mode
}

fn print_help() {
    println!(
        "sdkwork-api-cloud-gateway {}\n\
         \n\
         Usage: sdkwork-api-cloud-gateway [OPTIONS]\n\
         \n\
         Options:\n\
           --config <PATH>       Load the gateway runtime TOML file\n\
           --provision-databases Ensure the workspace PostgreSQL role, database,\n\
                                 schema, grants, and extensions, then exit\n\
           --bootstrap-databases Create/migrate every module schema without\n\
                                 composing owner assemblies, then exit\n\
           --migrate-databases   Run owner assembly database lifecycles and exit\n\
           --seed-databases      Seed every discovered module (ledger-guarded,\n\
                                 selected locale/profile) and exit; run after\n\
                                 --migrate-databases\n\
           --account-create <kind>\n\
                                 Create a deployment account (admin, developer,\n\
                                 manager, publisher, open_developer, ops,\n\
                                 finance, content_operator) when it does not\n\
                                 exist; the password\n\
                                 comes from SDKWORK_DEPLOY_ACCOUNT_PASSWORD\n\
           --account-set-password <kind>\n\
                                 Reset an existing deployment account password\n\
                                 (clears lockout) from the same environment\n\
           --account-status <kind> Print redacted deployment account status\n\
           -h, --help            Print help without initializing the runtime\n\
           -V, --version         Print version without initializing the runtime",
        env!("CARGO_PKG_VERSION")
    );
}

fn deployment_account_password() -> anyhow::Result<String> {
    std::env::var(DEPLOYMENT_ACCOUNT_PASSWORD_ENV)
        .ok()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            anyhow!(
                "{DEPLOYMENT_ACCOUNT_PASSWORD_ENV} is required for deployment account commands; \
                 the password is never accepted as a command-line argument"
            )
        })
}

async fn run_deployment_account_command(
    config: &GatewayRuntimeConfig,
    process_mode: &ProcessMode,
) -> anyhow::Result<()> {
    #[cfg(feature = "foundation-appbase")]
    {
        let kind = match process_mode {
            ProcessMode::AccountCreate(kind)
            | ProcessMode::AccountSetPassword(kind)
            | ProcessMode::AccountStatus(kind) => kind.as_str(),
            _ => anyhow::bail!("not a deployment account command"),
        };
        if kind.trim().is_empty() {
            anyhow::bail!(
                "deployment account commands require an account kind \
                 (admin, developer, manager, publisher, open_developer, ops, \
                 finance, content_operator)"
            );
        }
        let Some(pool) = bootstrap_embedded_databases(config).await? else {
            anyhow::bail!("deployment account commands require an enabled embedded IAM database");
        };
        let postgres = pool
            .as_postgres()
            .ok_or_else(|| anyhow!("deployment account commands require PostgreSQL"))?;
        match process_mode {
            ProcessMode::AccountCreate(_) => {
                let password = deployment_account_password()?;
                match ensure_postgres_deployment_account(postgres, kind, &password).await? {
                    DeploymentAccountCreateOutcome::Created => {
                        println!("deployment account '{kind}' created");
                    }
                    DeploymentAccountCreateOutcome::AlreadyExists => {
                        println!(
                            "deployment account '{kind}' already exists; its password was NOT changed"
                        );
                    }
                }
            }
            ProcessMode::AccountSetPassword(_) => {
                let password = deployment_account_password()?;
                reset_postgres_deployment_account_password(postgres, kind, &password).await?;
                println!("deployment account '{kind}' password reset and verified");
            }
            ProcessMode::AccountStatus(_) => {
                let status = describe_postgres_deployment_account(postgres, kind).await?;
                println!(
                    "account={} username={} user_id={} has_password={}",
                    status.kind,
                    status.username,
                    status.user_id.as_deref().unwrap_or("<missing>"),
                    status.has_password
                );
            }
            _ => anyhow::bail!("not a deployment account command"),
        }
        Ok(())
    }
    #[cfg(not(feature = "foundation-appbase"))]
    {
        let _ = (config, process_mode);
        anyhow::bail!(
            "deployment account commands require the foundation-appbase feature \
             (embedded IAM bootstrap)"
        )
    }
}

fn install_process_crypto_provider() -> anyhow::Result<()> {
    if rustls::crypto::CryptoProvider::get_default().is_some() {
        return Ok(());
    }

    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .map_err(|_| anyhow!("failed to install the process-level Rustls crypto provider"))
}

/// Directory segment of the gateway's canonical runtime layout
/// (`RUNTIME_DIRECTORY_SPEC.md` §4.5): `/var/log/sdkwork/api-gateway`.
const ERROR_LOG_APPLICATION_CODE: &str = "api-gateway";

/// Boxed dedicated `ERROR` file layer installed before the console layers.
type GatewayErrorLogLayer =
    Box<dyn tracing_subscriber::Layer<tracing_subscriber::Registry> + Send + Sync>;

/// Builds the dedicated `ERROR` file sink.
///
/// stdout/stderr remains the primary stream and keeps every configured level.
/// This sink mirrors only `ERROR` records into `<directory>/<fileName>` so the
/// complete failure trail is readable from a single file
/// (`RUNTIME_DIRECTORY_SPEC.md` §12). A sink that cannot be installed is never
/// fatal: the gateway keeps running with console logging.
fn prepare_error_log(
    config: &GatewayRuntimeConfig,
) -> Option<(GatewayErrorLogLayer, std::path::PathBuf)> {
    let error_log = &config.observability.error_log;
    if !error_log.enabled {
        return None;
    }
    let mut log_config = sdkwork_web_bootstrap::ErrorLogConfig::new(ERROR_LOG_APPLICATION_CODE);
    log_config.file_name = error_log.file_name.clone();
    log_config.directory = error_log.directory.as_deref().map(std::path::PathBuf::from);
    if log_config.directory.is_none() {
        if let Some(directory) = env::var("SDKWORK_API_CLOUD_GATEWAY_LOG_DIR")
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
        {
            log_config.directory = Some(std::path::PathBuf::from(directory));
        }
    }
    let directory = match sdkwork_web_bootstrap::resolve_error_log_directory(&log_config) {
        Ok(directory) => directory,
        Err(error) => {
            eprintln!("sdkwork-api-cloud-gateway: dedicated error log unavailable: {error}");
            return None;
        }
    };
    match sdkwork_web_bootstrap::build_error_log_layer::<tracing_subscriber::Registry>(&log_config)
    {
        Ok(Some(layer)) => Some((layer, directory)),
        Ok(None) => None,
        Err(error) => {
            eprintln!("sdkwork-api-cloud-gateway: dedicated error log unavailable: {error}");
            None
        }
    }
}

/// Install the tracing subscriber, optionally exporting request spans to the
/// configured OpenTelemetry OTLP endpoint, and mirror `ERROR` records into the
/// dedicated error log file.
fn init_tracing(config: &GatewayRuntimeConfig) -> anyhow::Result<()> {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("sdkwork_api_cloud_gateway=info,tower_http=info"));

    let error_log = prepare_error_log(config);
    let error_log_path = error_log
        .as_ref()
        .map(|(_, directory)| directory.join(&config.observability.error_log.file_name));
    let error_log_layer = error_log.map(|(layer, _)| layer);

    if !config.observability.otel.enabled {
        match error_log_layer {
            Some(layer) => {
                tracing_subscriber::registry()
                    .with(layer)
                    .with(Filtered::new(fmt::layer(), filter))
                    .init();
            }
            None => {
                fmt().with_env_filter(filter).init();
            }
        }
        if let Some(path) = error_log_path {
            info!(path = %path.display(), "dedicated error log enabled");
        }
        return Ok(());
    }

    let service_name = config
        .observability
        .otel
        .service_name
        .clone()
        .unwrap_or_else(|| config.service.name.clone());
    let exporter = opentelemetry_otlp::SpanExporter::builder()
        .with_tonic()
        .with_endpoint(config.observability.otel.endpoint.clone())
        .build()
        .with_context(|| {
            format!(
                "failed to build OTLP span exporter for {}",
                config.observability.otel.endpoint
            )
        })?;
    let provider = opentelemetry_sdk::trace::SdkTracerProvider::builder()
        .with_batch_exporter(exporter)
        .build();
    match error_log_layer {
        Some(layer) => {
            tracing_subscriber::registry()
                .with(layer)
                .with(Filtered::new(fmt::layer(), filter))
                .with(
                    tracing_opentelemetry::layer()
                        .with_tracer(provider.tracer(service_name.clone())),
                )
                .init();
        }
        None => {
            tracing_subscriber::registry()
                .with(Filtered::new(fmt::layer(), filter))
                .with(
                    tracing_opentelemetry::layer()
                        .with_tracer(provider.tracer(service_name.clone())),
                )
                .init();
        }
    }
    if let Some(path) = error_log_path {
        info!(path = %path.display(), "dedicated error log enabled");
    }
    info!(
        endpoint = %config.observability.otel.endpoint,
        service_name = %service_name,
        "OpenTelemetry span export enabled"
    );
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install terminate signal handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

/// Publishes this process' ingress bind for embedded consumers that reach the
/// Cloud Router surface **in-process**.
///
/// This function must never synthesize a loopback HTTP base URL for a surface
/// the gateway already composes in-process. Doing so is prohibited by
/// `APPLICATION_GATEWAY_SPEC.md` §2.3 and `APP_SDK_INTEGRATION_SPEC.md` §5.2:
/// the dependency is linked into this process, so it is consumed through the
/// declared in-process port and there is no HTTP base URL to derive. The
/// previous implementation formatted `http://127.0.0.1:{port}` from this
/// process' own bind for `GENERATIONS_MEDIA_GATEWAY_BASE_URL` and
/// `..._APPLICATION_OPEN_HTTP_URL`, which is exactly the self-loop the specs
/// forbid — and, because the gateway's bind is profile-dependent
/// (`0.0.0.0:8080` in container profiles, `3900`/`3906`/`3907` elsewhere),
/// every embedded SDK call dialled a port this process does not own and failed
/// with a transport connect error.
///
/// What remains correct here is publishing the **bind** value itself: a
/// same-process consumer that needs to know where this process listens reads
/// `SDKWORK_CLOUDROUTER_ROUTER_APPLICATION_PUBLIC_INGRESS_BIND`, and explicit
/// overrides from a split deployment still win.
#[cfg(feature = "foundation-cloudrouter")]
fn publish_embedded_cloudrouter_ingress(config: &GatewayRuntimeConfig) {
    let composed_in_process = config
        .dependency_surfaces
        .iter()
        .any(|surface| surface.workspace == "sdkwork-cloudrouter");
    if !composed_in_process {
        return;
    }
    let Some(port) = bind_port(&config.server.bind) else {
        return;
    };
    if env::var_os("SDKWORK_CLOUDROUTER_ROUTER_APPLICATION_PUBLIC_INGRESS_BIND").is_none() {
        // SAFETY: this runs on the gateway runtime thread before the HTTP
        // listener, the embedded dependency assemblies, and any request worker
        // read the process environment.
        unsafe {
            env::set_var(
                "SDKWORK_CLOUDROUTER_ROUTER_APPLICATION_PUBLIC_INGRESS_BIND",
                &config.server.bind,
            )
        };
    }
    info!(
        bind = %config.server.bind,
        open_http_port = port,
        "embedded cloud router ingress bind published for in-process consumers \
         (no loopback HTTP base URL is derived: the surface is composed in-process)"
    );
}

/// Compiles the publisher away when the Cloud Router surface is not linked in:
/// nothing composes the surface, so no SDK consumer needs its ingress.
#[cfg(not(feature = "foundation-cloudrouter"))]
fn publish_embedded_cloudrouter_ingress(_config: &GatewayRuntimeConfig) {}

/// Extracts the TCP port of an `address:port` bind string.
#[cfg(feature = "foundation-cloudrouter")]
/// Extracts the TCP port of an `address:port` bind string.
///
/// Thin alias over the shared component so every SDKWork process parses binds
/// identically; the previous private copy accepted a value the shared one
/// rejects (`[::]:3907` was fine, but an out-of-range port like `host:99999`
/// was silently accepted here and then failed at bind time).
#[cfg(feature = "foundation-cloudrouter")]
fn bind_port(bind: &str) -> Option<u16> {
    sdkwork_utils_rust::service_base_url::bind_port(bind)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_error_log_installs_no_layer() {
        let mut config = GatewayRuntimeConfig::default();
        config.observability.error_log.enabled = false;
        assert!(prepare_error_log(&config).is_none());
    }

    #[test]
    fn error_log_sink_uses_the_configured_directory() {
        let directory = std::env::temp_dir().join(format!(
            "sdkwork-gateway-error-log-test-{}",
            std::process::id()
        ));
        let mut config = GatewayRuntimeConfig::default();
        config.observability.error_log.directory = Some(directory.to_string_lossy().into_owned());

        let (_, resolved) = prepare_error_log(&config).expect("error log layer is prepared");
        assert_eq!(resolved, directory);
        assert!(directory.is_dir(), "error log directory is created");
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn init_tracing_mirrors_errors_into_the_dedicated_file() {
        let directory = std::env::temp_dir().join(format!(
            "sdkwork-gateway-init-error-log-test-{}",
            std::process::id()
        ));
        let mut config = GatewayRuntimeConfig::default();
        config.observability.error_log.directory = Some(directory.to_string_lossy().into_owned());

        init_tracing(&config).expect("tracing initialises");
        tracing::error!(probe = "gateway-error-log-test", "gateway error log probe");

        let contents = std::fs::read_to_string(directory.join("error.log"))
            .expect("dedicated error.log is written");
        assert!(
            contents.contains("gateway error log probe"),
            "contents: {contents}"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// Serializes env-mutating tests: `std::env` is process-global, so
    /// parallel tests would race on the same variables.
    fn profile_env_guard() -> &'static std::sync::Mutex<()> {
        static GUARD: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
        GUARD.get_or_init(|| std::sync::Mutex::new(()))
    }

    /// Snapshot/restore the two deployment-profile inputs so the process
    /// environment is left exactly as the test found it.
    struct ProfileEnvGuard {
        previous: [(String, Option<String>); 2],
    }

    impl ProfileEnvGuard {
        fn capture_and_clear() -> Self {
            let mut previous: [(String, Option<String>); 2] =
                std::array::from_fn(|_| (String::new(), None));
            for (slot, key) in [DEPLOYMENT_PROFILE_ENV, GATEWAY_DEPLOYMENT_PROFILE_ENV]
                .iter()
                .enumerate()
            {
                previous[slot] = (key.to_string(), std::env::var(key).ok());
                // SAFETY: test-only, serialized by profile_env_guard.
                unsafe { std::env::remove_var(key) };
            }
            Self { previous }
        }
    }

    impl Drop for ProfileEnvGuard {
        fn drop(&mut self) {
            for (key, value) in &self.previous {
                // SAFETY: test-only, serialized by profile_env_guard.
                unsafe {
                    match value {
                        Some(value) => std::env::set_var(key, value),
                        None => std::env::remove_var(key),
                    }
                }
            }
        }
    }

    #[test]
    fn publishes_the_application_scoped_profile_as_the_canonical_value() {
        let _guard = profile_env_guard().lock().expect("env test lock");
        let _env = ProfileEnvGuard::capture_and_clear();
        // SAFETY: test-only, serialized by profile_env_guard.
        unsafe { std::env::set_var(GATEWAY_DEPLOYMENT_PROFILE_ENV, "standalone") };

        publish_deployment_profile().expect("the application-scoped profile publishes");

        assert_eq!(
            std::env::var(DEPLOYMENT_PROFILE_ENV).as_deref(),
            Ok("standalone")
        );
    }

    #[test]
    fn defaults_to_the_embedded_profile_when_none_is_declared() {
        let _guard = profile_env_guard().lock().expect("env test lock");
        let _env = ProfileEnvGuard::capture_and_clear();

        publish_deployment_profile().expect("the manifest default publishes");

        assert_eq!(
            std::env::var(DEPLOYMENT_PROFILE_ENV).as_deref(),
            Ok(DEFAULT_DEPLOYMENT_PROFILE)
        );
    }

    #[test]
    fn the_explicit_canonical_profile_wins_over_the_application_alias() {
        let _guard = profile_env_guard().lock().expect("env test lock");
        let _env = ProfileEnvGuard::capture_and_clear();
        // SAFETY: test-only, serialized by profile_env_guard.
        unsafe {
            std::env::set_var(DEPLOYMENT_PROFILE_ENV, "cloud");
            std::env::set_var(GATEWAY_DEPLOYMENT_PROFILE_ENV, "standalone");
        }

        publish_deployment_profile().expect("the explicit profile publishes");

        assert_eq!(
            std::env::var(DEPLOYMENT_PROFILE_ENV).as_deref(),
            Ok("cloud")
        );
    }

    #[test]
    fn rejects_a_profile_outside_the_supported_axis() {
        let _guard = profile_env_guard().lock().expect("env test lock");
        let _env = ProfileEnvGuard::capture_and_clear();
        // SAFETY: test-only, serialized by profile_env_guard.
        unsafe { std::env::set_var(GATEWAY_DEPLOYMENT_PROFILE_ENV, "production") };

        let error = publish_deployment_profile().expect_err("an unknown profile must fail");

        assert!(error.to_string().contains("standalone or cloud"), "{error}");
    }

    /// Serializes env-mutating tests: `std::env` is process-global, so
    /// parallel tests would race on the same variables.
    #[cfg(feature = "foundation-cloudrouter")]
    fn env_test_guard() -> &'static std::sync::Mutex<()> {
        static GUARD: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
        GUARD.get_or_init(|| std::sync::Mutex::new(()))
    }

    #[cfg(feature = "foundation-cloudrouter")]
    fn embedded_cloudrouter_test_config() -> GatewayRuntimeConfig {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        GatewayRuntimeConfig::from_application_root(root)
            .expect("gateway application manifest parses")
    }

    /// Restores the published variables so other tests never observe a leaked
    /// default. Only the ingress bind is published now: the loopback base URLs
    /// the gateway used to fabricate for in-process surfaces are prohibited
    /// (`APPLICATION_GATEWAY_SPEC.md` §2.3, `APP_SDK_INTEGRATION_SPEC.md` §5.2).
    #[cfg(feature = "foundation-cloudrouter")]
    struct PublishedEnvGuard {
        previous: [(String, Option<String>); 3],
    }

    #[cfg(feature = "foundation-cloudrouter")]
    impl PublishedEnvGuard {
        const KEYS: [&str; 3] = [
            "SDKWORK_CLOUDROUTER_ROUTER_APPLICATION_PUBLIC_INGRESS_BIND",
            "GENERATIONS_MEDIA_GATEWAY_BASE_URL",
            "SDKWORK_CLOUDROUTER_APPLICATION_OPEN_HTTP_URL",
        ];

        fn capture_and_clear() -> Self {
            let mut previous: [(String, Option<String>); 3] =
                std::array::from_fn(|_| (String::new(), None));
            for (slot, key) in Self::KEYS.iter().enumerate() {
                previous[slot] = (key.to_string(), std::env::var(key).ok());
                // SAFETY: test-only, serialized by env_test_guard.
                unsafe { std::env::remove_var(key) };
            }
            Self { previous }
        }
    }

    #[cfg(feature = "foundation-cloudrouter")]
    impl Drop for PublishedEnvGuard {
        fn drop(&mut self) {
            for (key, value) in &self.previous {
                // SAFETY: test-only, serialized by env_test_guard.
                unsafe {
                    match value {
                        Some(value) => std::env::set_var(key, value),
                        None => std::env::remove_var(key),
                    }
                }
            }
        }
    }

    #[cfg(feature = "foundation-cloudrouter")]
    #[test]
    fn publishes_the_ingress_bind_without_fabricating_loopback_base_urls() {
        let _guard = env_test_guard().lock().unwrap();
        let _env = PublishedEnvGuard::capture_and_clear();
        let config = embedded_cloudrouter_test_config();
        assert!(
            config
                .dependency_surfaces
                .iter()
                .any(|surface| surface.workspace == "sdkwork-cloudrouter"),
            "test application manifest must compose the cloudrouter surface"
        );

        publish_embedded_cloudrouter_ingress(&config);

        assert_eq!(
            std::env::var("SDKWORK_CLOUDROUTER_ROUTER_APPLICATION_PUBLIC_INGRESS_BIND")
                .expect("ingress bind published"),
            config.server.bind
        );
        // The surface is composed in-process, so no HTTP base URL may be
        // derived for it. Publishing `http://127.0.0.1:{port}` here is the
        // self-loop that made every embedded SDK call dial a port this process
        // does not own.
        for key in [
            "GENERATIONS_MEDIA_GATEWAY_BASE_URL",
            "SDKWORK_CLOUDROUTER_APPLICATION_OPEN_HTTP_URL",
        ] {
            assert!(
                std::env::var_os(key).is_none(),
                "{key} must not be derived from this process' own bind \
                 (APPLICATION_GATEWAY_SPEC §2.3): a loopback base URL for an \
                 in-process surface is prohibited"
            );
        }
    }

    #[cfg(feature = "foundation-cloudrouter")]
    #[test]
    fn explicit_ingress_overrides_win_over_published_defaults() {
        let _guard = env_test_guard().lock().unwrap();
        let _env = PublishedEnvGuard::capture_and_clear();
        let config = embedded_cloudrouter_test_config();

        // Split deployment: CloudRouter runs as its own process elsewhere.
        // SAFETY: test-only, serialized by env_test_guard.
        unsafe {
            std::env::set_var(
                "SDKWORK_CLOUDROUTER_ROUTER_APPLICATION_PUBLIC_INGRESS_BIND",
                "cloudrouter.internal:443",
            )
        };
        publish_embedded_cloudrouter_ingress(&config);

        assert_eq!(
            std::env::var("SDKWORK_CLOUDROUTER_ROUTER_APPLICATION_PUBLIC_INGRESS_BIND")
                .expect("explicit override preserved"),
            "cloudrouter.internal:443"
        );
    }

    #[cfg(feature = "foundation-cloudrouter")]
    #[test]
    fn extracts_the_loopback_port_from_every_bind_form() {
        assert_eq!(bind_port("0.0.0.0:8080"), Some(8080));
        assert_eq!(bind_port("127.0.0.1:3900"), Some(3900));
        assert_eq!(bind_port("[::]:3907"), Some(3907));
        assert_eq!(bind_port("gateway:3906"), Some(3906));
        assert_eq!(bind_port("no-port"), None);
        assert_eq!(bind_port("host:"), None);
        assert_eq!(bind_port("host:39x0"), None);
        // Out-of-range ports are now rejected too: the private copy this
        // replaces accepted `host:99999` and failed later at bind time.
        assert_eq!(bind_port("host:99999"), None);
    }

    #[test]
    fn installs_a_process_crypto_provider_before_router_construction() {
        install_process_crypto_provider().expect("crypto provider should install");
        assert!(rustls::crypto::CryptoProvider::get_default().is_some());
    }

    #[test]
    fn recognizes_explicit_database_migration_mode() {
        assert_eq!(
            process_mode_from_args(["--config", "gateway.toml", MIGRATE_DATABASES_ARG]),
            ProcessMode::MigrateDatabases
        );
        assert_eq!(
            process_mode_from_args(["--config=gateway.toml"]),
            ProcessMode::Serve
        );
    }

    #[test]
    fn recognizes_explicit_database_schema_bootstrap_mode() {
        assert_eq!(
            process_mode_from_args(["--config", "gateway.toml", BOOTSTRAP_DATABASES_ARG]),
            ProcessMode::BootstrapDatabases
        );
    }

    #[test]
    fn recognizes_explicit_database_seed_mode_and_defaults_to_serve() {
        assert_eq!(
            process_mode_from_args(["--config", "gateway.toml", SEED_DATABASES_ARG]),
            ProcessMode::SeedDatabases
        );
        assert_eq!(
            process_mode_from_args([SEED_DATABASES_ARG]),
            ProcessMode::SeedDatabases
        );
        // Seed-on-start is opt-in: an ordinary start never selects the seed
        // phase and therefore never writes seed data.
        assert_eq!(
            process_mode_from_args(["--config=gateway.toml"]),
            ProcessMode::Serve
        );
    }

    #[test]
    fn recognizes_explicit_database_provisioning_mode() {
        assert_eq!(
            process_mode_from_args(["--config", "gateway.toml", PROVISION_DATABASES_ARG]),
            ProcessMode::ProvisionDatabases
        );
        assert_eq!(
            process_mode_from_args([PROVISION_DATABASES_ARG]),
            ProcessMode::ProvisionDatabases
        );
    }

    #[test]
    fn recognizes_side_effect_free_process_information_modes() {
        assert_eq!(process_mode_from_args(["--help"]), ProcessMode::Help);
        assert_eq!(process_mode_from_args(["-h"]), ProcessMode::Help);
        assert_eq!(process_mode_from_args(["--version"]), ProcessMode::Version);
        assert_eq!(process_mode_from_args(["-V"]), ProcessMode::Version);
        assert_eq!(
            process_mode_from_args([MIGRATE_DATABASES_ARG, "--help"]),
            ProcessMode::Help
        );
    }

    #[test]
    fn recognizes_deployment_account_commands_with_explicit_account_kind() {
        assert_eq!(
            process_mode_from_args([ACCOUNT_CREATE_ARG, "admin"]),
            ProcessMode::AccountCreate("admin".to_owned())
        );
        assert_eq!(
            process_mode_from_args([ACCOUNT_SET_PASSWORD_ARG, "developer"]),
            ProcessMode::AccountSetPassword("developer".to_owned())
        );
        assert_eq!(
            process_mode_from_args(["--config", "gateway.toml", ACCOUNT_STATUS_ARG, "developer"]),
            ProcessMode::AccountStatus("developer".to_owned())
        );
        // A missing kind is surfaced as an error by the command, never silently
        // defaulted to a privileged account.
        assert_eq!(
            process_mode_from_args([ACCOUNT_CREATE_ARG, "--config", "gateway.toml"]),
            ProcessMode::AccountCreate(String::new())
        );
    }
}
