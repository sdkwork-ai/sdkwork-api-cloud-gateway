use std::{
    collections::{HashMap, HashSet},
    fs,
};

use sdkwork_api_cloud_gateway_config::{DependencyRuntimeMode, GatewayMode, GatewayRuntimeConfig};

#[test]
fn default_config_is_embedded_only() {
    let config = GatewayRuntimeConfig::default();
    assert_eq!(config.mode, GatewayMode::Embedded);
    assert!(config
        .dependency_surfaces
        .iter()
        .all(|surface| surface.runtime_mode == DependencyRuntimeMode::Embedded));
}

#[test]
fn retired_gateway_modes_are_rejected() {
    assert!(GatewayMode::parse("split").is_err());
    assert!(GatewayMode::parse("split-or-embedded").is_err());
}

#[test]
fn retired_dependency_modes_are_rejected() {
    let toml = r#"
        mode = "embedded"

        [[dependencySurfaces]]
        serviceId = "legacy"
        workspace = "legacy"
        sdkFamily = "legacy"
        apiAuthority = "legacy"
        surface = "app"
        apiPrefix = "/legacy"
        runtimeMode = "split"
    "#;
    assert!(toml::from_str::<GatewayRuntimeConfig>(toml).is_err());
}

#[test]
fn per_dependency_base_urls_are_rejected() {
    let toml = r#"
        [[dependencySurfaces]]
        serviceId = "sdkwork-drive-app-api"
        workspace = "sdkwork-drive"
        sdkFamily = "sdkwork-drive-app-sdk"
        apiAuthority = "sdkwork-drive-app-api"
        surface = "app"
        apiPrefix = "/app/v3/api/drive"
        runtimeMode = "embedded"
        baseUrl = "http://127.0.0.1:4900"
        executableExport = "sdkwork_api_drive_assembly::assemble_api_router"
        cargoFeature = "foundation-drive"
        cargoDependency = "sdkwork-api-drive-assembly"
        coverage = "embedded-assembly-routes"
    "#;
    assert!(GatewayRuntimeConfig::from_toml_str(toml).is_err());

    let manifest = r#"{
      "appId": "sdkwork-api-cloud-gateway",
      "sdkDependencies": [{
        "serviceId": "sdkwork-drive-app-api",
        "workspace": "sdkwork-drive",
        "sdkFamily": "sdkwork-drive-app-sdk",
        "apiAuthority": "sdkwork-drive-app-api",
        "surface": "app",
        "apiPrefix": "/app/v3/api/drive",
        "runtimeMode": "embedded",
        "upstreamUrl": "http://127.0.0.1:4900",
        "executableExport": "sdkwork_api_drive_assembly::assemble_api_router",
        "cargoFeature": "foundation-drive",
        "cargoDependency": "sdkwork-api-drive-assembly",
        "coverage": "embedded-assembly-routes"
      }]
    }"#;
    assert!(GatewayRuntimeConfig::from_agent_manifest_str(manifest).is_err());
}

#[test]
fn embedded_surfaces_require_complete_assembly_evidence() {
    let toml = r#"
        [[dependencySurfaces]]
        serviceId = "sdkwork-drive-app-api"
        workspace = "sdkwork-drive"
        sdkFamily = "sdkwork-drive-app-sdk"
        apiAuthority = "sdkwork-drive-app-api"
        surface = "app"
        apiPrefix = "/app/v3/api/drive"
        runtimeMode = "embedded"
    "#;
    assert!(GatewayRuntimeConfig::from_toml_str(toml).is_err());
}

#[test]
fn production_app_api_rejects_permissive_or_empty_cors() {
    for cors in [
        "allowAnyOrigin = true\nallowedOrigins = []",
        "allowAnyOrigin = false\nallowedOrigins = []",
    ] {
        let toml = format!(
            r#"
            [service]
            environment = "production"

            [[dependencySurfaces]]
            serviceId = "sdkwork-iam-app-api"
            workspace = "sdkwork-appbase"
            sdkFamily = "sdkwork-iam-app-sdk"
            apiAuthority = "sdkwork-iam-app-api"
            surface = "app"
            apiPrefix = "/app/v3/api"
            runtimeMode = "embedded"

            [cors]
            {cors}
            "#
        );
        assert!(GatewayRuntimeConfig::from_toml_str(&toml).is_err());
    }
}

#[test]
fn production_app_api_accepts_exact_cors_origins() {
    let toml = r#"
        [service]
        environment = "production"

        [[dependencySurfaces]]
        serviceId = "sdkwork-iam-app-api"
        workspace = "sdkwork-appbase"
        sdkFamily = "sdkwork-iam-app-sdk"
        apiAuthority = "sdkwork-iam-app-api"
        surface = "app"
        apiPrefix = "/app/v3/api"
        runtimeMode = "embedded"
        executableExport = "sdkwork_api_iam_assembly::web_module_with_pool"
        cargoFeature = "foundation-appbase"
        cargoDependency = "sdkwork-api-iam-assembly"
        coverage = "embedded-assembly-routes"

        [cors]
        allowAnyOrigin = false
        allowedOrigins = ["https://app.sdkwork.com", "http://127.0.0.1:1420"]
    "#;
    GatewayRuntimeConfig::from_toml_str(toml).expect("exact origins should be accepted");
}

#[test]
fn production_app_api_accepts_desktop_custom_scheme_origin() {
    let toml = r#"
        [service]
        environment = "production"

        [[dependencySurfaces]]
        serviceId = "sdkwork-iam-app-api"
        workspace = "sdkwork-appbase"
        sdkFamily = "sdkwork-iam-app-sdk"
        apiAuthority = "sdkwork-iam-app-api"
        surface = "app"
        apiPrefix = "/app/v3/api"
        runtimeMode = "embedded"
        executableExport = "sdkwork_api_iam_assembly::web_module_with_pool"
        cargoFeature = "foundation-appbase"
        cargoDependency = "sdkwork-api-iam-assembly"
        coverage = "embedded-assembly-routes"

        [cors]
        allowAnyOrigin = false
        allowedOrigins = ["https://app.sdkwork.com", "app://dsh"]
    "#;
    GatewayRuntimeConfig::from_toml_str(toml).expect("desktop origin should be accepted");
}

#[test]
fn production_app_api_accepts_branded_desktop_origins() {
    let toml = r#"
        [service]
        environment = "production"

        [[dependencySurfaces]]
        serviceId = "sdkwork-iam-app-api"
        workspace = "sdkwork-appbase"
        sdkFamily = "sdkwork-iam-app-sdk"
        apiAuthority = "sdkwork-iam-app-api"
        surface = "app"
        apiPrefix = "/app/v3/api"
        runtimeMode = "embedded"
        executableExport = "sdkwork_api_iam_assembly::web_module_with_pool"
        cargoFeature = "foundation-appbase"
        cargoDependency = "sdkwork-api-iam-assembly"
        coverage = "embedded-assembly-routes"

        [cors]
        allowAnyOrigin = false
        allowedOrigins = ["https://app.sdkwork.com", "app://dsh", "app://birdcoder", "app://sdkwork", "app://dtupay"]
    "#;
    GatewayRuntimeConfig::from_toml_str(toml).expect("branded desktop origins should be accepted");
}

#[test]
fn production_app_api_rejects_wildcard_desktop_origin() {
    let toml = r#"
        [service]
        environment = "production"

        [[dependencySurfaces]]
        serviceId = "sdkwork-iam-app-api"
        workspace = "sdkwork-appbase"
        sdkFamily = "sdkwork-iam-app-sdk"
        apiAuthority = "sdkwork-iam-app-api"
        surface = "app"
        apiPrefix = "/app/v3/api"
        runtimeMode = "embedded"
        executableExport = "sdkwork_api_iam_assembly::web_module_with_pool"
        cargoFeature = "foundation-appbase"
        cargoDependency = "sdkwork-api-iam-assembly"
        coverage = "embedded-assembly-routes"

        [cors]
        allowAnyOrigin = false
        allowedOrigins = ["https://app.sdkwork.com", "app://sdkwork*"]
    "#;
    assert!(GatewayRuntimeConfig::from_toml_str(toml).is_err());
}

#[test]
fn development_cors_can_be_overridden_for_lan_clients() {
    let mut env = HashMap::new();
    env.insert(
        "SDKWORK_API_CLOUD_GATEWAY_CORS_ALLOW_ANY_ORIGIN".to_owned(),
        "true".to_owned(),
    );
    env.insert("SDKWORK_CORS_ALLOWED_ORIGINS".to_owned(), String::new());

    let config = GatewayRuntimeConfig::from_toml_str(
        r#"
        [service]
        environment = "development"

        [cors]
        allowAnyOrigin = false
        allowedOrigins = ["http://127.0.0.1:5173"]
        "#,
    )
    .expect("development config")
    .with_env_overrides(&env)
    .expect("LAN CORS overrides");

    assert!(config.cors.allow_any_origin);
    assert!(config.cors.allowed_origins.is_empty());
}

#[test]
fn local_debug_origins_accept_loopback_with_an_explicit_port() {
    let config = GatewayRuntimeConfig::from_toml_str(
        r#"
        [service]
        environment = "production"

        [cors]
        allowAnyOrigin = false
        allowedOrigins = ["https://api.sdkwork.com"]
        localDebugOrigins = ["http://127.0.0.1:4173", "http://localhost:4173", "http://[::1]:4173"]
        "#,
    )
    .expect("loopback debug origins are valid in a production profile");

    assert_eq!(
        config.cors.local_debug_origins,
        vec![
            "http://127.0.0.1:4173".to_owned(),
            "http://localhost:4173".to_owned(),
            "http://[::1]:4173".to_owned(),
        ]
    );
    // The debug list stays separate from the production exact allowlist.
    assert!(!config
        .cors
        .allowed_origins
        .contains(&"http://127.0.0.1:4173".to_owned()));

    let mut env = HashMap::new();
    env.insert(
        "SDKWORK_CORS_LOCAL_DEBUG_ORIGINS".to_owned(),
        "http://127.0.0.1:5173, http://localhost:5173".to_owned(),
    );
    let overridden = GatewayRuntimeConfig::from_toml_str(
        r#"
        [service]
        environment = "production"

        [cors]
        allowAnyOrigin = false
        allowedOrigins = ["https://api.sdkwork.com"]
        "#,
    )
    .expect("production config")
    .with_env_overrides(&env)
    .expect("local debug origin override");
    assert_eq!(
        overridden.cors.local_debug_origins,
        vec![
            "http://127.0.0.1:5173".to_owned(),
            "http://localhost:5173".to_owned(),
        ]
    );
}

#[test]
fn local_debug_origins_reject_remote_hosts_and_malformed_entries() {
    for origin in [
        "http://10.0.0.5:4173",
        "https://console.sdkwork.com",
        "http://127.0.0.1",
        "http://127.0.0.1:0",
        "http://127.0.0.1:99999",
        "http://localhost:4173/path",
        "http://*.localhost:4173",
    ] {
        let toml = format!(
            r#"
            [service]
            environment = "production"

            [cors]
            allowAnyOrigin = false
            allowedOrigins = ["https://api.sdkwork.com"]
            localDebugOrigins = ["{origin}"]
            "#
        );
        assert!(
            GatewayRuntimeConfig::from_toml_str(&toml).is_err(),
            "local debug origin should be rejected: {origin}"
        );
    }
}

#[test]
fn local_debug_origins_accept_the_loopback_port_wildcard() {
    let config = GatewayRuntimeConfig::from_toml_str(
        r#"
        [service]
        environment = "production"

        [cors]
        allowAnyOrigin = false
        allowedOrigins = ["https://api.sdkwork.com"]
        localDebugOrigins = [
            "http://localhost:*",
            "https://localhost:*",
            "http://127.0.0.1:*",
            "https://127.0.0.1:*",
            "http://[::1]:*",
            "https://[::1]:*",
        ]
        "#,
    )
    .expect("loopback port wildcards are valid in a production profile");

    assert_eq!(config.cors.local_debug_origins.len(), 6);
    // The wildcard stays a loopback exception: it never enters the production
    // exact allowlist that the posture check owns.
    assert!(!config
        .cors
        .allowed_origins
        .iter()
        .any(|origin| origin.contains('*')));

    let mut env = HashMap::new();
    env.insert(
        "SDKWORK_CORS_LOCAL_DEBUG_ORIGINS".to_owned(),
        "http://localhost:*, http://127.0.0.1:*".to_owned(),
    );
    let overridden = GatewayRuntimeConfig::from_toml_str(
        r#"
        [service]
        environment = "development"

        [cors]
        allowAnyOrigin = false
        allowedOrigins = ["http://127.0.0.1:3900"]
        "#,
    )
    .expect("development config")
    .with_env_overrides(&env)
    .expect("loopback wildcard environment override");
    assert_eq!(
        overridden.cors.local_debug_origins,
        vec![
            "http://localhost:*".to_owned(),
            "http://127.0.0.1:*".to_owned(),
        ]
    );
}

#[test]
fn local_debug_origins_reject_non_loopback_port_wildcards() {
    for origin in [
        "http://localhost.example:*",
        "http://10.0.0.5:*",
        "https://console.sdkwork.com:*",
        "http://*.localhost:*",
        "http://localhost:*:5173",
        "http://user@localhost:*",
        "http://localhost:*/path",
        "http://localhost:**",
    ] {
        let toml = format!(
            r#"
            [service]
            environment = "production"

            [cors]
            allowAnyOrigin = false
            allowedOrigins = ["https://api.sdkwork.com"]
            localDebugOrigins = ["{origin}"]
            "#
        );
        assert!(
            GatewayRuntimeConfig::from_toml_str(&toml).is_err(),
            "non-loopback port wildcard should be rejected: {origin}"
        );
    }
}

#[test]
fn finalize_registered_client_cors_merges_desktop_and_mini_program_origins() {
    let config = GatewayRuntimeConfig::from_toml_str(
        r#"
        [service]
        environment = "production"

        [cors]
        allowAnyOrigin = false
        allowedOrigins = ["https://console.sdkwork.com"]
        "#,
    )
    .expect("production config");

    for origin in [
        "app://dsh",
        "app://birdcoder",
        "app://sdkwork",
        "app://dtupay",
        "tauri://localhost",
        "https://servicewechat.com",
    ] {
        assert!(
            config.cors.allowed_origins.contains(&origin.to_owned()),
            "expected registered client origin `{origin}`"
        );
    }
}

#[test]
fn production_cors_env_override_cannot_enable_any_origin() {
    let mut env = HashMap::new();
    env.insert(
        "SDKWORK_API_CLOUD_GATEWAY_CORS_ALLOW_ANY_ORIGIN".to_owned(),
        "true".to_owned(),
    );

    let config = GatewayRuntimeConfig::from_toml_str(
        r#"
        [service]
        environment = "production"

        [cors]
        allowAnyOrigin = false
        allowedOrigins = ["https://app.sdkwork.com"]
        "#,
    )
    .expect("production config");

    assert!(config.with_env_overrides(&env).is_err());
}

#[test]
fn production_app_api_rejects_non_origin_cors_entries() {
    for origin in [
        "*",
        "https://*.sdkwork.com",
        "https://app.sdkwork.com/login",
        "https://user@app.sdkwork.com",
        "file://desktop",
    ] {
        let toml = format!(
            r#"
            [service]
            environment = "production"

            [[dependencySurfaces]]
            serviceId = "sdkwork-iam-app-api"
            workspace = "sdkwork-appbase"
            sdkFamily = "sdkwork-iam-app-sdk"
            apiAuthority = "sdkwork-iam-app-api"
            surface = "app"
            apiPrefix = "/app/v3/api"
            runtimeMode = "embedded"

            [cors]
            allowAnyOrigin = false
            allowedOrigins = ["{origin}"]
            "#
        );
        assert!(
            GatewayRuntimeConfig::from_toml_str(&toml).is_err(),
            "origin should be rejected: {origin}"
        );
    }
}

#[test]
fn production_cors_accepts_registered_console_host_pattern() {
    // The console closure is declared as a closed pattern instead of an
    // enumeration: `labels x base domains x suffix x schemes`. An empty exact
    // allow-list is therefore correct (only the loopback seeds are missing
    // here), because the pattern — not the list — admits the consoles.
    let config = GatewayRuntimeConfig::from_toml_str(
        r#"
        [service]
        environment = "production"

        [cors]
        allowAnyOrigin = false
        allowedOrigins = []

        [cors.registeredConsoleHosts]
        labels = ["im", "shop", "server-app", "api"]
        environmentSuffix = ""
        schemes = ["https"]
        "#,
    )
    .expect("registered console host pattern should be accepted in production");

    let hosts = config
        .cors
        .registered_console_hosts
        .as_ref()
        .expect("pattern parsed");
    assert_eq!(hosts.environment_suffix, "");
    assert_eq!(hosts.schemes, vec!["https".to_owned()]);
    // Omitted `baseDomains` falls back to the registered platform registry, so
    // a deployment can never widen the rule by accident.
    assert_eq!(
        hosts.base_domains.len(),
        17,
        "registered base domain registry"
    );
    assert!(hosts
        .base_domains
        .iter()
        .any(|domain| domain == "sdkwork.com"));
}

#[test]
fn production_cors_rejects_unregistered_console_host_base_domain() {
    let toml = r#"
        [service]
        environment = "production"

        [cors]
        allowAnyOrigin = false
        allowedOrigins = []

        [cors.registeredConsoleHosts]
        labels = ["im"]
        environmentSuffix = ""
        schemes = ["https"]
        baseDomains = ["attacker.example"]
        "#;
    assert!(GatewayRuntimeConfig::from_toml_str(toml).is_err());
}

#[test]
fn production_cors_accepts_registered_subdomain_rule() {
    // Operator-chosen brand hosts (`platform.birdcoder.com`), the apex and nested
    // names are not in the console label registry; a deployment declares the whole
    // base-domain space instead (CORS_SPEC.md §5.1).
    let config = GatewayRuntimeConfig::from_toml_str(
        r#"
        [service]
        environment = "production"

        [cors]
        allowAnyOrigin = false
        allowedOrigins = []

        [cors.registeredSubdomainHosts]
        baseDomains = ["sdkwork.com", "birdcoder.com", "sdkwork.cn", "birdcoder.cn"]
        schemes = ["http", "https"]
        "#,
    )
    .expect("registered sub-domain rule should be accepted in production");

    let hosts = config
        .cors
        .registered_subdomain_hosts
        .as_ref()
        .expect("sub-domain rule parsed");
    assert!(hosts.matches("https://platform.birdcoder.com"));
    assert!(hosts.matches("https://a.b.sdkwork.com"));
    assert!(!hosts.matches("https://sdkwork.com.attacker.example"));
}

#[test]
fn production_cors_rejects_unregistered_subdomain_base_domain() {
    let toml = r#"
        [service]
        environment = "production"

        [cors]
        allowAnyOrigin = false
        allowedOrigins = []

        [cors.registeredSubdomainHosts]
        baseDomains = ["attacker.example"]
        schemes = ["https"]
        "#;
    assert!(GatewayRuntimeConfig::from_toml_str(toml).is_err());
}

#[test]
fn subdomain_rule_env_override_is_fail_closed() {
    let base = r#"
        [service]
        environment = "production"

        [cors]
        allowAnyOrigin = false
        allowedOrigins = ["https://api.sdkwork.com"]
        "#;

    // Base domains without schemes is a half-configured policy: fail at startup
    // rather than silently rejecting first-party preflights.
    let mut partial = HashMap::new();
    partial.insert(
        "SDKWORK_CORS_SUBDOMAIN_BASE_DOMAINS".to_owned(),
        "sdkwork.com".to_owned(),
    );
    assert!(GatewayRuntimeConfig::from_toml_str(base)
        .expect("base config")
        .with_env_overrides(&partial)
        .is_err());

    let mut complete = HashMap::new();
    complete.insert(
        "SDKWORK_CORS_SUBDOMAIN_BASE_DOMAINS".to_owned(),
        "sdkwork.com,birdcoder.com".to_owned(),
    );
    complete.insert(
        "SDKWORK_CORS_SUBDOMAIN_SCHEMES".to_owned(),
        "http,https".to_owned(),
    );
    let config = GatewayRuntimeConfig::from_toml_str(base)
        .expect("base config")
        .with_env_overrides(&complete)
        .expect("complete sub-domain rule");
    let hosts = config
        .cors
        .registered_subdomain_hosts
        .expect("sub-domain rule applied");
    assert!(hosts.matches("https://platform.birdcoder.com"));

    let mut unregistered = HashMap::new();
    unregistered.insert(
        "SDKWORK_CORS_SUBDOMAIN_BASE_DOMAINS".to_owned(),
        "attacker.example".to_owned(),
    );
    unregistered.insert(
        "SDKWORK_CORS_SUBDOMAIN_SCHEMES".to_owned(),
        "https".to_owned(),
    );
    assert!(GatewayRuntimeConfig::from_toml_str(base)
        .expect("base config")
        .with_env_overrides(&unregistered)
        .is_err());
}

#[test]
fn console_host_pattern_env_override_is_fail_closed() {
    let base = r#"
        [service]
        environment = "production"

        [cors]
        allowAnyOrigin = false
        allowedOrigins = ["https://api.sdkwork.com"]
        "#;

    // A half-configured pattern must fail loudly instead of silently serving a
    // console the edge will reject with "No 'Access-Control-Allow-Origin'".
    let mut partial = HashMap::new();
    partial.insert(
        "SDKWORK_CORS_CONSOLE_HOST_LABELS".to_owned(),
        "im,shop".to_owned(),
    );
    assert!(GatewayRuntimeConfig::from_toml_str(base)
        .expect("base config")
        .with_env_overrides(&partial)
        .is_err());

    let mut complete = HashMap::new();
    complete.insert(
        "SDKWORK_CORS_CONSOLE_HOST_LABELS".to_owned(),
        "im,shop".to_owned(),
    );
    complete.insert("SDKWORK_CORS_CONSOLE_HOST_SUFFIX".to_owned(), String::new());
    complete.insert(
        "SDKWORK_CORS_CONSOLE_HOST_SCHEMES".to_owned(),
        "https".to_owned(),
    );
    let config = GatewayRuntimeConfig::from_toml_str(base)
        .expect("base config")
        .with_env_overrides(&complete)
        .expect("complete pattern");
    let hosts = config
        .cors
        .registered_console_hosts
        .as_ref()
        .expect("pattern parsed from env");
    assert_eq!(hosts.labels, vec!["im".to_owned(), "shop".to_owned()]);
    assert_eq!(hosts.environment_suffix, "");
}

#[test]
fn application_component_publishes_only_embedded_assembly_surfaces() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("workspace root");
    let config = GatewayRuntimeConfig::from_application_root(root).expect("load app manifest");

    assert!(!config.dependency_surfaces.is_empty());
    for surface in &config.dependency_surfaces {
        assert_eq!(surface.runtime_mode, DependencyRuntimeMode::Embedded);
        assert!(surface
            .cargo_feature
            .as_deref()
            .is_some_and(|value| !value.is_empty()));
        assert!(surface
            .cargo_dependency
            .as_deref()
            .is_some_and(|value| !value.is_empty()));
        assert!(surface
            .executable_export
            .as_deref()
            .is_some_and(|value| !value.is_empty()));
    }
}

#[test]
fn catalog_app_authority_publishes_every_owned_prefix() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("workspace root");
    let config = GatewayRuntimeConfig::from_application_root(root).expect("load app manifest");
    let catalog = config
        .dependency_surfaces
        .iter()
        .filter(|surface| surface.service_id == "sdkwork-catalog-app-api")
        .collect::<Vec<_>>();
    let prefixes = catalog
        .iter()
        .map(|surface| surface.api_prefix.as_str())
        .collect::<HashSet<_>>();

    assert_eq!(prefixes, HashSet::from(["/app/v3/api/catalog"]));
    assert!(catalog.iter().all(|surface| {
        surface.workspace == "sdkwork-catalog"
            && surface.cargo_feature.as_deref() == Some("foundation-catalog")
            && surface.cargo_dependency.as_deref() == Some("sdkwork-api-catalog-assembly")
            && surface.executable_export.as_deref()
                == Some("sdkwork_api_catalog_assembly::web_module_with_pool")
    }));
}

#[test]
fn assets_app_authority_publishes_assets_prefix() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("workspace root");
    let config = GatewayRuntimeConfig::from_application_root(root).expect("load app manifest");
    let assets = config
        .dependency_surfaces
        .iter()
        .filter(|surface| surface.service_id == "sdkwork-assets-app-api")
        .collect::<Vec<_>>();
    let prefixes = assets
        .iter()
        .map(|surface| surface.api_prefix.as_str())
        .collect::<HashSet<_>>();

    assert_eq!(prefixes, HashSet::from(["/app/v3/api/assets"]));
    assert!(assets.iter().all(|surface| {
        surface.workspace == "sdkwork-assets"
            && surface.api_authority == "sdkwork-assets-app-api"
            && surface.sdk_family == "sdkwork-assets-app-sdk"
            && surface.cargo_feature.as_deref() == Some("foundation-assets")
            && surface.cargo_dependency.as_deref() == Some("sdkwork-api-assets-assembly")
            && surface.executable_export.as_deref()
                == Some("sdkwork_api_assets_assembly::web_module_with_pool")
    }));
}

#[test]
fn drive_app_authority_publishes_the_drive_prefix() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("workspace root");
    let config = GatewayRuntimeConfig::from_application_root(root).expect("load app manifest");
    let drive = config
        .dependency_surfaces
        .iter()
        .filter(|surface| surface.service_id == "sdkwork-drive-app-api")
        .collect::<Vec<_>>();
    let prefixes = drive
        .iter()
        .map(|surface| surface.api_prefix.as_str())
        .collect::<HashSet<_>>();

    assert_eq!(prefixes, HashSet::from(["/app/v3/api/drive"]));
    assert!(drive.iter().all(|surface| {
        surface.workspace == "sdkwork-drive"
            && surface.api_authority == "sdkwork-drive-app-api"
            && surface.sdk_family == "sdkwork-drive-app-sdk"
            && surface.cargo_feature.as_deref() == Some("foundation-drive")
            && surface.cargo_dependency.as_deref() == Some("sdkwork-api-drive-assembly")
            && surface.executable_export.as_deref()
                == Some("sdkwork_api_drive_assembly::web_module_with_postgres_pool")
    }));
}

#[test]
fn source_runtime_configs_publish_the_manager_operations_suite() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("workspace root");
    let expected_prefixes = [
        "/backend/v3/api/drive",
        "/backend/v3/api/orders",
        "/backend/v3/api/after_sales",
        "/backend/v3/api/shipments",
        "/backend/v3/api/account_value_packages",
        "/backend/v3/api/token_bank_plans",
        "/backend/v3/api/refund_requests",
        "/backend/v3/api/withdrawal_requests",
        "/backend/v3/api/promotions",
        "/backend/v3/api/payments",
    ];

    for profile in ["development", "production", "test"] {
        let path = root
            .join("etc")
            .join(format!("sdkwork-api-cloud-gateway.{profile}.toml"));
        let config = GatewayRuntimeConfig::from_path(&path)
            .and_then(|config| config.with_application_component_surfaces(root))
            .unwrap_or_else(|error| panic!("load {}: {error}", path.display()));
        assert_eq!(config.mode, GatewayMode::Embedded);
        for prefix in expected_prefixes {
            assert!(
                config
                    .dependency_surfaces
                    .iter()
                    .any(|surface| surface.api_prefix == prefix),
                "{} contains {prefix}",
                path.display()
            );
        }
    }
}

#[test]
fn im_and_cloudrouter_use_their_api_assemblies() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("workspace root");
    let config = GatewayRuntimeConfig::from_application_root(root).expect("load app manifest");
    let im = config
        .dependency_surfaces
        .iter()
        .filter(|surface| surface.workspace == "sdkwork-im")
        .collect::<Vec<_>>();
    let im_prefixes = im
        .iter()
        .map(|surface| surface.api_prefix.as_str())
        .collect::<HashSet<_>>();
    let expected_im_prefixes = HashSet::from([
        "/app/v3/api/automation",
        "/app/v3/api/chat/conversations",
        "/app/v3/api/media",
        "/app/v3/api/notifications",
        "/app/v3/api/portal/access",
        "/app/v3/api/portal/automation",
        "/app/v3/api/portal/conversations",
        "/app/v3/api/portal/dashboard",
        "/app/v3/api/portal/governance",
        "/app/v3/api/portal/home",
        "/app/v3/api/portal/media",
        "/app/v3/api/portal/realtime",
        "/app/v3/api/portal/workspace",
        "/app/v3/api/streams",
        "/im/v3/api",
        "/im/v3/api/realtime/ws",
        "/backend/v3/api/automation",
        "/backend/v3/api/control",
        "/backend/v3/api/audit",
        "/backend/v3/api/ops",
        "/backend/v3/api/admin/cloud/applications",
    ]);
    assert_eq!(im_prefixes, expected_im_prefixes);
    let im_service_ids = im
        .iter()
        .map(|surface| surface.service_id.as_str())
        .collect::<HashSet<_>>();
    assert_eq!(
        im_service_ids,
        HashSet::from([
            "sdkwork-im-app-api",
            "sdkwork-im-backend-api",
            "sdkwork-im-open-api",
            "sdkwork-im-realtime-plane",
        ])
    );
    assert!(im.iter().all(|surface| {
        (surface.cargo_feature.as_deref() == Some("foundation-im")
            && surface.cargo_dependency.as_deref() == Some("sdkwork-api-im-assembly")
            && surface.executable_export.as_deref()
                == Some("sdkwork_api_im_assembly::web_module_with_realtime_bootstrap"))
            || (surface.cargo_feature.as_deref() == Some("foundation-im-realtime")
                && surface.cargo_dependency.as_deref() == Some("session-gateway")
                && surface.executable_export.as_deref()
                    == Some("session_gateway::bootstrap_gateway_embedded_realtime_plane"))
    }));

    let cloudrouter = config
        .dependency_surfaces
        .iter()
        .filter(|surface| surface.workspace == "sdkwork-cloudrouter")
        .collect::<Vec<_>>();
    let cloudrouter_prefixes = cloudrouter
        .iter()
        .map(|surface| surface.api_prefix.as_str())
        .collect::<HashSet<_>>();
    let expected_cloudrouter_prefixes = HashSet::from([
        "/app/v3/api/ai",
        "/app/v3/api/iam/api_keys",
        "/app/v3/api/iam/users/settings",
        "/app/v3/api/notification",
        "/app/v3/api/partner_join",
        "/app/v3/api/runtime",
        "/app/v3/api/system/app",
        "/backend/v3/api/ai",
        "/backend/v3/api/billing",
        "/backend/v3/api/payments",
        "/backend/v3/api/pricing",
        "/backend/v3/api/recharges",
        "/backend/v3/api/storage",
        "/backend/v3/api/system",
        "/alibaba/api",
        "/anthropic/v1",
        "/api",
        "/black_forest_labs/v1",
        "/bytedance/api",
        "/dream-machine",
        "/elevenlabs/v1",
        "/ent",
        "/google/v1beta",
        "/jimeng/v1",
        "/kling/v1",
        "/luma_ai/dream-machine",
        "/minimax/v1",
        "/motion-control",
        "/mureka/v1",
        "/openapi",
        "/pixverse/openapi",
        "/runway/v1",
        "/stability_ai/v2beta",
        "/suno/v1",
        "/typesafe/v1",
        "/v1",
        "/v1beta",
        "/v2beta",
        "/vidu/ent",
        "/volcengine/api",
        "/xai/v1",
        "/zhipu/api",
    ]);
    assert!(expected_cloudrouter_prefixes.is_subset(&cloudrouter_prefixes));
    let cloudrouter_service_ids = cloudrouter
        .iter()
        .map(|surface| surface.service_id.as_str())
        .collect::<HashSet<_>>();
    assert_eq!(
        cloudrouter_service_ids,
        HashSet::from([
            "sdkwork-cloudrouter-app-api",
            "sdkwork-cloudrouter-backend-api",
            "sdkwork-cloudrouter-open-api",
        ])
    );
    assert!(cloudrouter.iter().all(|surface| {
        surface.cargo_feature.as_deref() == Some("foundation-cloudrouter")
            && surface.cargo_dependency.as_deref() == Some("sdkwork-api-cloudrouter-assembly")
    }));
}

#[test]
fn lifecycle_environment_env_override_is_canonical_and_validated() {
    let mut env = HashMap::new();
    env.insert(
        "SDKWORK_API_CLOUD_GATEWAY_ENVIRONMENT".to_owned(),
        "TEST".to_owned(),
    );
    let config = GatewayRuntimeConfig::default()
        .with_env_overrides(&env)
        .expect("canonical environment override");
    assert_eq!(config.service.environment, "test");

    env.insert(
        "SDKWORK_API_CLOUD_GATEWAY_ENVIRONMENT".to_owned(),
        "preview".to_owned(),
    );
    assert!(GatewayRuntimeConfig::default()
        .with_env_overrides(&env)
        .is_err());
}

/// Installation-time knobs operators set through the service EnvironmentFile
/// (PACKAGING_SPEC §5.5): bind address, rate-limit backend, and the Redis URLs
/// behind both the rate-limit store and the Web Framework shared stores.
#[test]
fn install_time_bind_and_redis_overrides_are_applied() {
    let mut env = HashMap::new();
    env.insert(
        "SDKWORK_API_CLOUD_GATEWAY_BIND".to_owned(),
        "127.0.0.1:3977".to_owned(),
    );
    env.insert(
        "SDKWORK_API_CLOUD_GATEWAY_RATE_LIMIT_BACKEND".to_owned(),
        "redis".to_owned(),
    );
    env.insert(
        "SDKWORK_API_CLOUD_GATEWAY_RATE_LIMIT_REDIS_URL".to_owned(),
        "redis://127.0.0.1:6380/1".to_owned(),
    );
    env.insert(
        "SDKWORK_API_CLOUD_GATEWAY_RATE_LIMIT_REDIS_KEY_PREFIX".to_owned(),
        "sdkwork:test:rl".to_owned(),
    );

    let config = GatewayRuntimeConfig::default()
        .with_env_overrides(&env)
        .expect("install-time overrides");
    assert_eq!(config.server.bind, "127.0.0.1:3977");
    assert_eq!(config.traffic.rate_limit_backend, "redis");
    assert_eq!(
        config.traffic.redis_url.as_deref(),
        Some("redis://127.0.0.1:6380/1")
    );
    assert_eq!(config.traffic.redis_key_prefix, "sdkwork:test:rl");

    // A redis backend without a URL is a configuration defect, not a silent
    // fallback: the gateway must refuse to start rather than pretend.
    let mut missing_url = HashMap::new();
    missing_url.insert(
        "SDKWORK_API_CLOUD_GATEWAY_RATE_LIMIT_BACKEND".to_owned(),
        "redis".to_owned(),
    );
    assert!(GatewayRuntimeConfig::default()
        .with_env_overrides(&missing_url)
        .is_err());

    let mut unsupported = HashMap::new();
    unsupported.insert(
        "SDKWORK_API_CLOUD_GATEWAY_RATE_LIMIT_BACKEND".to_owned(),
        "memcached".to_owned(),
    );
    assert!(GatewayRuntimeConfig::default()
        .with_env_overrides(&unsupported)
        .is_err());
}

#[test]
fn local_router_uses_conflict_free_canonical_open_api_prefixes() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("workspace root");
    let config = GatewayRuntimeConfig::from_application_root(root).expect("load app manifest");
    let prefixes = config
        .dependency_surfaces
        .iter()
        .filter(|surface| surface.workspace == "sdkwork-local-router")
        .map(|surface| surface.api_prefix.as_str())
        .collect::<HashSet<_>>();

    assert!(prefixes.contains("/app/v3/api/local_router"));
    assert!(prefixes.contains("/backend/v3/api/local_router"));
    assert!(prefixes.contains("/local-router/v1"));
    assert!(prefixes.contains("/local-router/anthropic"));
    assert!(prefixes.contains("/local-router/google"));
    assert!(!prefixes.contains("/v1"));
    assert!(!prefixes.contains("/anthropic"));
    assert!(!prefixes.contains("/google"));
}

#[test]
fn membership_app_and_backend_use_one_embedded_api_assembly() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("workspace root");
    let config = GatewayRuntimeConfig::from_application_root(root).expect("load app manifest");
    let membership = config
        .dependency_surfaces
        .iter()
        .filter(|surface| surface.workspace == "sdkwork-membership")
        .collect::<Vec<_>>();

    assert_eq!(membership.len(), 2);
    assert!(membership
        .iter()
        .any(|surface| surface.api_prefix == "/app/v3/api/memberships"));
    assert!(membership
        .iter()
        .any(|surface| surface.api_prefix == "/backend/v3/api/memberships"));
    assert!(membership.iter().all(|surface| {
        surface.runtime_mode == DependencyRuntimeMode::Embedded
            && surface.cargo_feature.as_deref() == Some("foundation-membership")
            && surface.cargo_dependency.as_deref() == Some("sdkwork-api-membership-assembly")
            && surface.executable_export.as_deref()
                == Some("sdkwork_api_membership_assembly::web_module_with_pool")
    }));
}

#[test]
fn env_cannot_select_a_retired_gateway_mode() {
    let env = HashMap::from([(
        "SDKWORK_API_CLOUD_GATEWAY_MODE".to_string(),
        "split".to_string(),
    )]);
    assert!(GatewayRuntimeConfig::default()
        .with_env_overrides(&env)
        .is_err());
}

#[test]
fn repository_contracts_contain_no_retired_runtime_markers() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("workspace root");
    for relative in ["agent.app.config.json", "specs/component.spec.json"] {
        let source = fs::read_to_string(root.join(relative)).expect("contract source");
        assert!(!source.contains("split-or-embedded"));
        assert!(!source.contains("\"split\""));
        assert!(!source.contains("upstream-routes"));
    }
}

#[test]
fn production_profile_ships_enforceable_operational_rules() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("workspace root");
    let config =
        GatewayRuntimeConfig::from_path(root.join("etc/sdkwork-api-cloud-gateway.production.toml"))
            .expect("production runtime profile parses and validates");

    // WAF must block, not merely monitor, once traffic is enforced in production.
    assert_eq!(config.security.waf.mode, "enforce");
    assert!(config.security.waf.enabled);

    // Traffic rules must be concrete: per-IP credential protection, a default
    // budget, and an instance-wide Host ceiling.
    assert!(!config.traffic.rate_limits.is_empty());
    assert!(config
        .traffic
        .rate_limits
        .iter()
        .any(|rule| rule.id == "auth-credential-ip" && rule.key == "client-ip"));
    assert!(config
        .traffic
        .rate_limits
        .iter()
        .any(|rule| rule.id == "global-ip-default"));
    assert!(config
        .traffic
        .rate_limits
        .iter()
        .any(|rule| rule.id == "instance-host-total" && rule.key == "host"));
    assert!(config.traffic.global_max_in_flight.unwrap_or(0) >= 1024);

    // Concurrency ceilings are per-surface, not a blanket default.
    assert!(config.traffic.concurrency_limits.len() >= 5);

    // Body budgets are explicit per surface.
    assert!(config.policy.rules.len() >= 5);
    assert!(config
        .policy
        .rules
        .iter()
        .any(|rule| rule.id == "auth-body-limit" && rule.max_body_bytes == Some(1024 * 1024)));

    // Browser CORS is a closed pattern plus exact seeds: the console closure is
    // declared by `[cors.registeredConsoleHosts]` (never enumerated, the full
    // closure is ~3000 origins), and the exact list keeps only the loopback
    // seeds the pattern cannot express.
    assert!(!config.cors.allow_any_origin);
    let hosts = config
        .cors
        .registered_console_hosts
        .as_ref()
        .expect("production profile declares the console host pattern");
    assert_eq!(hosts.environment_suffix, "");
    assert_eq!(hosts.schemes, vec!["https".to_owned()]);
    assert!(hosts.base_domains.len() == 17);
    // The API plane host and the bundled webserver consoles must be registered:
    // they are page origins in production, not just API hosts.
    for label in ["api", "server", "server-admin", "server-app", "im"] {
        assert!(
            hosts.labels.iter().any(|registered| registered == label),
            "label `{label}` must be registered"
        );
    }
    // The production profile declares loopback development origins and the
    // loader merges the registered SDKWork client origins (desktop shells and
    // the mini program runtime) on top, so this asserts that a loopback origin
    // is present for local diagnostics rather than that loopback is the only
    // entry. Exact-origin validity is enforced by `GatewayRuntimeConfig::
    // validate()` for every production-like profile and is covered by the
    // profile-parsing tests, so it is not duplicated here.
    assert!(
        config
            .cors
            .allowed_origins
            .iter()
            .any(|origin| origin.starts_with("http://localhost:")
                || origin.starts_with("http://127.0.0.1:")),
        "the production profile must ship a loopback origin for local diagnostics"
    );
}

/// `docker/config/config.toml` is the host-mounted override carrier documented
/// in `Dockerfile`: an operator who mounts it replaces the config baked into the
/// image. The two carriers therefore have to describe the same deployment, and
/// historically they drifted (the override was missing `[cors.dynamic]`,
/// `[aiotRealtime]` and `timeoutSeconds`, and still carried a leftover `bind`
/// under `[database]`). Comparing the parsed profiles keeps the carrier honest
/// without forbidding a different comment header.
#[test]
fn host_mounted_container_override_matches_the_baked_production_profile() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("workspace root");
    let baked =
        GatewayRuntimeConfig::from_path(root.join("etc/sdkwork-api-cloud-gateway.production.toml"))
            .expect("baked production profile parses and validates");
    let override_carrier = GatewayRuntimeConfig::from_path(root.join("docker/config/config.toml"))
        .expect("host-mounted override carrier parses and validates");

    assert_eq!(
        override_carrier, baked,
        "docker/config/config.toml must resolve to the same effective configuration as \
         etc/sdkwork-api-cloud-gateway.production.toml"
    );
}

/// A per-IP token bucket is a shared budget: it is keyed on the caller's
/// address, not on the credential, so every operator behind one NAT shares it
/// and a single console page mount spends it. The strict bucket stays on the
/// credential surface only; `/backend/v3/api/iam` is the authenticated admin
/// API and must not carry one.
#[test]
fn only_the_credential_surface_carries_a_strict_per_ip_bucket() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("workspace root");
    let config =
        GatewayRuntimeConfig::from_path(root.join("etc/sdkwork-api-cloud-gateway.production.toml"))
            .expect("production runtime profile parses and validates");

    let strict_prefixes: Vec<&str> = config
        .traffic
        .rate_limits
        .iter()
        .filter(|rule| rule.key == "client-ip" && rule.capacity.unwrap_or(u64::MAX) < 40)
        .filter_map(|rule| rule.match_path_prefix.as_deref())
        .collect();
    assert_eq!(
        strict_prefixes,
        vec!["/app/v3/api/auth"],
        "the 20-request bucket belongs to the credential surface; the IAM admin \
         console issues 21 list calls in one mount burst and 429s its own save"
    );
}

#[test]
fn otel_export_config_parses_and_defaults_to_disabled() {
    let config = GatewayRuntimeConfig::default();
    assert!(!config.observability.otel.enabled);
    assert_eq!(config.observability.otel.endpoint, "http://localhost:4317");

    let toml = r#"
[service]
name = "sdkwork-api-cloud-gateway"

[observability]
tracingEnabled = true

[observability.otel]
enabled = true
endpoint = "http://otel-collector.internal:4317"
serviceName = "gateway-prod"
"#;
    let parsed = GatewayRuntimeConfig::from_toml_str(toml).expect("otel toml parses");
    assert!(parsed.observability.otel.enabled);
    assert_eq!(
        parsed.observability.otel.endpoint,
        "http://otel-collector.internal:4317"
    );
    assert_eq!(
        parsed.observability.otel.service_name.as_deref(),
        Some("gateway-prod")
    );
}

#[test]
fn redis_rate_limit_backend_requires_a_url() {
    let toml = r#"
[traffic]
rateLimitEnabled = true
rateLimitBackend = "redis"
"#;
    assert!(GatewayRuntimeConfig::from_toml_str(toml).is_err());

    let toml = r#"
[traffic]
rateLimitEnabled = true
rateLimitBackend = "redis"
redisUrl = "redis://redis.internal:6379"
"#;
    let parsed = GatewayRuntimeConfig::from_toml_str(toml).expect("redis traffic config parses");
    assert_eq!(parsed.traffic.rate_limit_backend, "redis");
    assert_eq!(
        parsed.traffic.redis_url.as_deref(),
        Some("redis://redis.internal:6379")
    );
    assert_eq!(parsed.traffic.redis_key_prefix, "sdkwork:gateway:ratelimit");
}

#[test]
fn memory_rate_limit_backend_is_the_default() {
    let config = GatewayRuntimeConfig::default();
    assert_eq!(config.traffic.rate_limit_backend, "memory");
    assert!(config.traffic.redis_url.is_none());
}

#[test]
fn realtime_toggle_defaults_off_and_parses_from_toml_and_env() {
    let mut env = HashMap::new();
    let config = GatewayRuntimeConfig::from_toml_str(
        r#"
        [service]
        environment = "development"

        [realtime]
        enabled = true
        "#,
    )
    .expect("realtime-enabled config")
    .with_env_overrides(&env)
    .expect("env overrides");

    assert!(config.realtime.enabled);

    env.insert(
        "SDKWORK_API_CLOUD_GATEWAY_REALTIME_ENABLED".to_owned(),
        "false".to_owned(),
    );
    let config = config
        .with_env_overrides(&env)
        .expect("env disables realtime");
    assert!(!config.realtime.enabled);

    assert!(!GatewayRuntimeConfig::default().realtime.enabled);
}

#[test]
fn realtime_env_override_rejects_invalid_boolean() {
    let mut env = HashMap::new();
    env.insert(
        "SDKWORK_API_CLOUD_GATEWAY_REALTIME_ENABLED".to_owned(),
        "sometimes".to_owned(),
    );
    let config = GatewayRuntimeConfig::default();
    assert!(config.with_env_overrides(&env).is_err());
}

#[test]
fn aiot_realtime_config_parses_and_env_overrides() {
    let toml = r#"
        [aiotRealtime]
        enabled = true
        bind = "127.0.0.1:18080"
        mqttBridgeEnabled = true
    "#;
    let config = GatewayRuntimeConfig::from_toml_str(toml).expect("aiot config");
    assert!(config.aiot_realtime.enabled);
    assert_eq!(
        config.aiot_realtime.bind.as_deref(),
        Some("127.0.0.1:18080")
    );
    assert!(config.aiot_realtime.mqtt_bridge_enabled);

    let env = HashMap::from([
        (
            "SDKWORK_API_CLOUD_GATEWAY_AIOT_REALTIME_ENABLED".to_string(),
            "false".to_string(),
        ),
        (
            "SDKWORK_API_CLOUD_GATEWAY_AIOT_REALTIME_BIND".to_string(),
            "127.0.0.1:18081".to_string(),
        ),
        (
            "SDKWORK_API_CLOUD_GATEWAY_AIOT_REALTIME_MQTT_BRIDGE_ENABLED".to_string(),
            "false".to_string(),
        ),
    ]);
    let overridden = config.with_env_overrides(&env).expect("env overrides");
    assert!(!overridden.aiot_realtime.enabled);
    assert_eq!(
        overridden.aiot_realtime.bind.as_deref(),
        Some("127.0.0.1:18081")
    );
    assert!(!overridden.aiot_realtime.mqtt_bridge_enabled);
}

/// The gateway relays the OpenAI-compatible `open-api` surface, whose buffered
/// non-streaming completions legitimately outlive the Web Framework's 30-second
/// production request budget. The gateway must therefore declare a budget above
/// that platform default, otherwise long chat completions are aborted with
/// `408` / `40801` ("request timed out").
#[test]
fn request_timeout_default_outlives_the_platform_request_budget() {
    let config = GatewayRuntimeConfig::default();
    assert_eq!(
        config.request.timeout_secs,
        sdkwork_api_cloud_gateway_config::DEFAULT_REQUEST_TIMEOUT_SECS
    );
    assert!(
        config.request.timeout_secs > 30,
        "the gateway request budget must exceed the platform 30s production default"
    );
    assert_eq!(
        30,
        sdkwork_api_cloud_gateway_config::MIN_REQUEST_TIMEOUT_SECS
    );
}

#[test]
fn request_timeout_parses_from_toml_and_env_and_is_bounded() {
    let config = GatewayRuntimeConfig::from_toml_str(
        r#"
        [request]
        timeoutSeconds = 600
    "#,
    )
    .expect("request timeout config");
    assert_eq!(600, config.request.timeout_secs);

    let env = HashMap::from([(
        "SDKWORK_API_CLOUD_GATEWAY_REQUEST_TIMEOUT_SECS".to_string(),
        "1200".to_string(),
    )]);
    let overridden = GatewayRuntimeConfig::default()
        .with_env_overrides(&env)
        .expect("env override");
    assert_eq!(1200, overridden.request.timeout_secs);

    // Freezing the gate back onto the platform default (or below it) is the
    // regression this budget exists to prevent, so the bound is enforced while
    // the profile is loaded, before a process can start with it.
    assert!(GatewayRuntimeConfig::from_toml_str(
        r#"
        [request]
        timeoutSeconds = 5
    "#,
    )
    .is_err());

    assert!(GatewayRuntimeConfig::from_toml_str(
        r#"
        [request]
        timeoutSeconds = 7200
    "#,
    )
    .is_err());
}

/// The platform Web Framework pipeline rate limit is not visible in this
/// configuration file unless the gateway declares it, and its dependency
/// default (120 requests / 60 s per tenant|credential|anonymous + path) rejects
/// ordinary batch and polling traffic. The gateway owns the raised default.
#[test]
fn web_rate_limit_defaults_are_raised_and_configurable() {
    let config = GatewayRuntimeConfig::default();
    assert_eq!(600, config.traffic.web_rate_limit_max_requests);
    assert_eq!(60, config.traffic.web_rate_limit_window_seconds);

    let parsed = GatewayRuntimeConfig::from_toml_str(
        r#"
        [traffic]
        rateLimitEnabled = true
        webRateLimitMaxRequests = 1500
        webRateLimitWindowSeconds = 30
    "#,
    )
    .expect("traffic web rate limit config parses");
    assert_eq!(1500, parsed.traffic.web_rate_limit_max_requests);
    assert_eq!(30, parsed.traffic.web_rate_limit_window_seconds);
}

#[test]
fn web_rate_limit_accepts_environment_overrides() {
    let env = HashMap::from([
        (
            "SDKWORK_API_CLOUD_GATEWAY_WEB_RATE_LIMIT_MAX_REQUESTS".to_string(),
            "2400".to_string(),
        ),
        (
            "SDKWORK_API_CLOUD_GATEWAY_WEB_RATE_LIMIT_WINDOW_SECONDS".to_string(),
            "120".to_string(),
        ),
    ]);
    let config = GatewayRuntimeConfig::default()
        .with_env_overrides(&env)
        .expect("env override");
    assert_eq!(2400, config.traffic.web_rate_limit_max_requests);
    assert_eq!(120, config.traffic.web_rate_limit_window_seconds);

    let invalid = HashMap::from([(
        "SDKWORK_API_CLOUD_GATEWAY_WEB_RATE_LIMIT_MAX_REQUESTS".to_string(),
        "many".to_string(),
    )]);
    assert!(GatewayRuntimeConfig::default()
        .with_env_overrides(&invalid)
        .is_err());
}

#[test]
fn web_rate_limit_zero_disables_and_a_zero_window_is_rejected() {
    // `0` requests is a deliberate "switch the stage off" value for routes that
    // declare no tier, so it must parse.
    let disabled = GatewayRuntimeConfig::from_toml_str(
        r#"
        [traffic]
        webRateLimitMaxRequests = 0
    "#,
    )
    .expect("zero disables the stage");
    assert_eq!(0, disabled.traffic.web_rate_limit_max_requests);

    assert!(GatewayRuntimeConfig::from_toml_str(
        r#"
        [traffic]
        webRateLimitWindowSeconds = 0
    "#,
    )
    .is_err());
}

#[test]
fn component_surface_route_generation_reaches_the_runtime_surface() {
    let config = GatewayRuntimeConfig::from_component_spec_str(
        r#"{
            "dependencies": [{
                "serviceId": "sdkwork-agent-realtime-plane",
                "workspace": "sdkwork-agents",
                "sdkFamily": "sdkwork-agent-app-sdk",
                "apiAuthority": "sdkwork-agent-app-api",
                "runtimeModes": ["embedded"],
                "executableExport": "sdkwork_api_agents_assembly::web_module_with_pool",
                "cargoFeature": "foundation-agents",
                "cargoDependency": "sdkwork-api-agents-assembly",
                "coverage": "sdkwork-agent-realtime-plane-embedded-bootstrap"
            }],
            "apiSurfaces": [
                {
                    "surface": "app",
                    "prefix": "/app/v3/api/ai",
                    "ownership": "dependency",
                    "dependencyServiceId": "sdkwork-agent-realtime-plane",
                    "routeGeneration": "dependency-surface-prefix-route"
                },
                {
                    "surface": "app",
                    "prefix": "/app/v3/api/ai/realtime/ws",
                    "ownership": "dependency",
                    "dependencyServiceId": "sdkwork-agent-realtime-plane",
                    "routeGeneration": "dependency-realtime-websocket-route"
                }
            ]
        }"#,
    )
    .expect("component contract parses");

    assert_eq!(config.dependency_surfaces.len(), 2);
    assert!(!config.dependency_surfaces[0].is_realtime_websocket_route());
    assert!(config.dependency_surfaces[1].is_realtime_websocket_route());
    assert_eq!(
        config.dependency_surfaces[1].route_generation,
        "dependency-realtime-websocket-route"
    );
}

#[test]
fn error_log_defaults_to_enabled_error_log() {
    let config = GatewayRuntimeConfig::default();
    assert!(config.observability.error_log.enabled);
    assert!(config.observability.error_log.directory.is_none());
    assert_eq!(config.observability.error_log.file_name, "error.log");
}

#[test]
fn error_log_env_overrides_enabled_directory_and_file_name() {
    let mut env = HashMap::new();
    env.insert(
        "SDKWORK_API_CLOUD_GATEWAY_ERROR_LOG_ENABLED".to_owned(),
        "false".to_owned(),
    );
    env.insert(
        "SDKWORK_API_CLOUD_GATEWAY_ERROR_LOG_DIR".to_owned(),
        "/var/log/sdkwork/api-gateway".to_owned(),
    );
    env.insert(
        "SDKWORK_API_CLOUD_GATEWAY_ERROR_LOG_FILE_NAME".to_owned(),
        "gateway-errors.log".to_owned(),
    );

    let config = GatewayRuntimeConfig::default()
        .with_env_overrides(&env)
        .expect("error log overrides apply");

    assert!(!config.observability.error_log.enabled);
    assert_eq!(
        config.observability.error_log.directory.as_deref(),
        Some("/var/log/sdkwork/api-gateway")
    );
    assert_eq!(
        config.observability.error_log.file_name,
        "gateway-errors.log"
    );
}

#[test]
fn error_log_rejects_path_in_file_name() {
    let mut env = HashMap::new();
    env.insert(
        "SDKWORK_API_CLOUD_GATEWAY_ERROR_LOG_FILE_NAME".to_owned(),
        "../escape.log".to_owned(),
    );

    assert!(GatewayRuntimeConfig::default()
        .with_env_overrides(&env)
        .is_err());
}

#[test]
fn error_log_section_parses_from_runtime_toml() {
    let toml = r#"
        [observability]
        accessLogEnabled = false

        [observability.errorLog]
        enabled = true
        directory = "/var/log/sdkwork/api-gateway"
        fileName = "error.log"
    "#;
    let config = GatewayRuntimeConfig::from_toml_str(toml).expect("runtime toml parses");

    assert!(config.observability.error_log.enabled);
    assert_eq!(
        config.observability.error_log.directory.as_deref(),
        Some("/var/log/sdkwork/api-gateway")
    );
    assert_eq!(config.observability.error_log.file_name, "error.log");
}
