# Deploy application admission

## Status

Accepted for the SDKWork Web Framework and its API hosts. Not a release or
production-deployment authorization.

## Decision

- **sdkwork-web-core** owns the reusable admission contracts: `DeployAppPolicy`
  (availability SPI), `DeployAppCredentialValidator`, `DeployVerificationCapability`,
  the optional immutable request verification proof, and the additive interceptor
  after authentication. It also owns the reusable `DeployAppPolicyCache` /
  `DeployAppSource` / `DeployAppInvalidator` pipeline (bounded expiring cache,
  fail-closed lookups, periodic refresh, owner-notification revalidation, stale
  read fencing). It contains no IAM or Deploy schema dependency.
- **sdkwork-web-store-redis** owns the optional distributed L2
  `RedisDeployAppRefreshBackend` (lease, epoch fence, TTL freshness, snapshot
  validation) for multi-replica API hosts. The backend is transport-only and
  knows no Deploy or IAM schema.
- **sdkwork-web-bootstrap** owns the shared PostgreSQL owner-change listener
  (`listen_for_deploy_app_changes`) and the one-call
  `build_deploy_app_admission` builder that composes the cache, Redis L2,
  periodic refresh task and listener for any API host.
- **sdkwork-iam-web-adapter** resolves the session's signing key, both JWT
  signatures, stored pair, scope, and deploy anchor. The installed credential
  verifier requires an enabled installation and the same signed `app_id` and
  `aud` in the dual-token pair. Whenever an application's resolver is created
  with the authoritative PostgreSQL pool, the adapter also installs the
  process-wide default deploy admission policy (`PostgresDeployAppSource` +
  900-second cache + owner-change listener) so every independently deployed
  backend application gets the same enforcement without per-application code.
  `WebFrameworkBuilder::build` and the low-level `WebFrameworkLayer::new`
  automatically apply those defaults unless the host explicitly installs a
  custom admission policy. Bootstrap application tokens remain on the separate
  bootstrap channel; API-key, OAuth, refresh, public, and machine profiles are
  not promoted to dual-token sessions.
- **sdkwork-deployments** owns the status machine. Updates of status, metadata,
  and ownership publish a transaction-local `pg_notify` with only app id,
  tenant, UUID and version. Rollback cancels the notification. Uninstall
  receives the same refresh in its archive transaction. Its API assembly
  exposes `DeploymentsAdmissionSource` (an implementation of the framework
  `DeployAppSource`) so any host composing Deployments can read the owner state
  and subscribe to updates without reimplementing SQL or notification parsing.
- **sdkwork-api-cloud-gateway** is only a host composition: it maps `[deployApp]`
  configuration and the gateway environment into the shared builder, wires the
  shared IAM pair verifier + admission policy onto its Web Framework layer, and
  retains the background tasks for process lifetime. Other independently
  deployed backend API applications use the same shared crates and builder.

Every API host must reject a request before lifecycle lookup unless the exact
dual-token pair is cryptographically verified and bound to the same
`(tenant_id, app_id, session_id, user_id, login_scope)` identity. The deploy
application status must then be `ACTIVE`; inactive/archived/paused/draft states
return the frontend-visible error contract below. Cache entries are refreshed at
least every 15 minutes by default and proactively revalidated on owner change
notifications; source outages fail closed rather than serving stale `ACTIVE`.

## Configuration and compatibility

Default shared refresh interval: 900 seconds; default capacity: 4096. The
gateway `[deployApp]` configuration remains `enabled = true`,
`refreshIntervalSeconds = 900`, `cacheCapacity = 4096`,
`trustedIssuers = ["sdkwork-iam-local"]`, and explicit `requiredClaims`.
Other API hosts pass the equivalent `DeployAppAdmissionConfig` to the shared
builder. An enabled policy requires the authoritative shared PostgreSQL pool and
its Deploy/IAM schema.

HTTP error contract: inactive or unavailable app -> `403`, code `40301`, reason
`deploy-app-inactive` or `deploy-app-unavailable`; DB/timeout/unknown state ->
`503`, code `50301`, reason `deploy-app-status-unavailable`;
app/tenant/signature/claim disagreement -> `401`, code `40103`. Problem
responses retain correlation IDs.

The gateway's own tenant-scoped (`tenant_id=100001` or `1`, organization `0`)
management console is a limited migration exception for recovering a
misconfigured or archived app using the existing app-management routes. This
exception does not apply to tenant applications or business endpoints.

## Ownership and review

Changes span framework, IAM, Deploy and host composition contracts; a release
must carry those revisions together. Rollback is fix-forward: deploy a new
compatible version, not a history rewrite. Verify the framework tests, gateway
cache/HTTP tests, Deploy writer notification tests, configuration checks and the
workspace security suites before publication.
