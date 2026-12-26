# Deploy application admission

## Status

Accepted for the gateway. Not a release or production-deployment authorization.

## Decision

- **sdkwork-web-core** owns `DeployAppPolicy` (the availability SPI), `DeployAppCredentialValidator` (the credential-validator SPI), the optional immutable request verification proof, and an additive interceptor after authentication. It contains no IAM or Deploy schema dependency.
- **sdkwork-iam-web-adapter** resolves the session's signing key, both JWT signatures, stored pair, scope, and deploy anchor. The optional credential wrapper requires an enabled installation and the same signed `app_id` and `aud` in the dual-token pair. Bootstrap application tokens remain on the separate bootstrap channel; API-key, OAuth, refresh, public, and machine profiles are not promoted to dual-token sessions.
- **sdkwork-deployments** owns the status machine. Updates of status, metadata, and ownership publish a transaction-local `pg_notify` with only app id, tenant, UUID and version. Rollback cancels the notification. Uninstall receives the same refresh in its archive transaction.
- **sdkwork-api-cloud-gateway** provides `DeployAppSource` (replaceable read/change transport), `PolicyCache` (bounded, expiring, fail-closed cache), and `PolicyCache::invalidator` (in-process invalidation and cross-replica notices). Each gateway replica listens; notices cause source revalidation rather than trusting payloads as state. Expiry evicts before refresh; a failed expiration refresh cannot revive a previous ACTIVE value. Generation checks drop reads overtaken by invalidation. The background owner is retained in the gateway runtime and aborted on its drop.

## Configuration and compatibility

`[deployApp]` is enabled by default, with `refreshIntervalSeconds = 900`, `cacheCapacity = 4096`, `trustedIssuers = ["sdkwork-iam-local"]`, and explicit `requiredClaims`. These may be typed configuration or env overrides supported by the existing gateway config loader. The component can also be omitted when explicitly disabled or replaced with another resolver/policy wiring. An enabled policy requires the authoritative shared PostgreSQL pool and its Deploy/ IAM schema.

HTTP error contract: inactive or unavailable app -> `403`, code `40301`, reason `deploy-app-inactive` or `deploy-app-unavailable`; DB/timeout/unknown state -> `503`, code `50301`, reason `deploy-app-status-unavailable`; app/tenant/signature/claim disagreement -> `401`, code `40103`. Problem responses retain correlation IDs.

The gateway's own tenant-scoped (`tenant_id=100001` or `1`, organization `0`) management console is a limited migration exception for recovering a misconfigured or archived app using the existing app-management routes. This exception does not apply to tenant applications or business endpoints.

## Ownership and review

Changes span framework, IAM, Deploy and gateway contracts; a release must carry those revisions together. Rollback is fix-forward: deploy a new compatible version, not a history rewrite. Verify the framework tests, gateway cache/HTTP tests, Deploy writer notification tests, configuration checks and the workspace security suites before publication.
