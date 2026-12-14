#!/usr/bin/env node
/**
 * Canonical browser CORS configuration for the SDKWork platform API edge.
 *
 * Single source of truth for the two halves of the edge CORS contract:
 *
 *   1. the **registered console host pattern**
 *        `<scheme>://<label><environment-suffix>.<registered base domain>`
 *      materialized as SDKWORK_CORS_CONSOLE_HOST_{LABELS,SUFFIX,SCHEMES}; and
 *   2. the small **exact origin list** (loopback seeds and any legacy surface the
 *      pattern cannot express) materialized as SDKWORK_CORS_ALLOWED_ORIGINS.
 *
 * Why the pattern exists: the edge matches browser `Origin` values exactly
 * (handled in `sdkwork-web-core`; only private-network/localhost, `app://`,
 * `tauri://` and the WeChat mini-program runtime are special-cased). Every
 * module browser console is served on its own cloud sub-domain and calls the
 * platform API edge cross-origin, so enumerating them costs
 * `labels x 16 base domains x schemes` origins per environment — roughly 3000
 * entries and ~100 KiB for non-production, close enough to the Linux 128 KiB
 * single-environment-variable limit to be a deployment hazard. The pattern
 * expresses the same closure in about 1 KiB.
 *
 * Base domains: APP_RUNTIME_TOPOLOGY_NAMING §9.3 Base Domain Registry.
 * Environment axis: ENVIRONMENT_SPEC §2 (development/test/staging/demo/production).
 *
 * Consumers:
 *   - scripts/derive-cors-allowed-origins.mjs  (materializes every carrier)
 *   - scripts/validate-docker-deployment.mjs   (fail-closed gate)
 *   - scripts/cors-allowed-origins.test.mjs    (unit tests)
 */

import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

import { ENVIRONMENT_HOST_PORTS } from './deployment-environments.mjs';

const REPO_ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');

/**
 * Registered public base-domain family (ENVIRONMENT_SPEC §5.1.0.1). The edge
 * serves `api<env-suffix>.<base-domain>` and every module console
 * `<label><env-suffix>.<base-domain>` for each entry.
 *
 * Mirrors `SDKWORK_REGISTERED_SERVICE_BASE_DOMAINS` in
 * `sdkwork-web-framework/crates/sdkwork-web-core/src/registered_console_hosts.rs`;
 * keep both in step.
 */
export const BASE_DOMAINS = Object.freeze([
  'sdkwork.com',
  'aidaxuesheng.com',
  'birdcoder.com',
  'dtupay.com',
  'noaper.com',
  'sdkwork.cn',
  'birdcoder.cn',
  'dtupay.cn',
  'noaper.cn',
  'skubc.com',
  'skubc.cn',
  'zowalk.com',
  'zowalk.cn',
  'offer86.com',
  'offer86.cn',
  '86offer.com',
  '86offer.cn',
]);

/** Lifecycle environment -> console host label suffix (production = none). */
export const CONSOLE_ENV_SUFFIX = Object.freeze({
  development: '-dev',
  test: '-test',
  staging: '-staging',
  demo: '-demo',
  production: '',
});

/**
 * Scheme axis. Every non-production console is reachable over plain HTTP on its
 * environment edge port and over HTTPS once TLS terminates in front of it;
 * production consoles are HTTPS-only, so production stays minimal.
 */
export const CONSOLE_ENV_SCHEMES = Object.freeze({
  development: Object.freeze(['http', 'https']),
  test: Object.freeze(['http', 'https']),
  staging: Object.freeze(['http', 'https']),
  demo: Object.freeze(['http', 'https']),
  production: Object.freeze(['https']),
});

/**
 * Registered console host label registry: every `<label>` the platform serves a
 * public host on, without the environment suffix.
 *
 * Derived from the fleet deployment inventory — every host an application
 * declares for itself in `deployments/**\/server.*.toml` (`serverName`),
 * `deployments/**\/nginx*.conf` (`server_name`) or `etc/topology/*.env`
 * (`*_PUBLIC_HTTP_URL`) is reduced to `host - environment suffix - base domain`
 * and kept only when the result is a single DNS label. The reduction is a
 * superset of the previously materialized exact allow-list, so swapping the
 * enumeration for the pattern cannot drop a console.
 *
 * This is *data*, not framework code: covering a new module console means adding
 * its label here, never cutting a `sdkwork-web-framework` release. The `api`
 * label is included on purpose — the API plane host is itself a page origin in
 * some environments (the development PC console is served from
 * `api-dev.<domain>`), and it was present in the previously verified list.
 */
export const WEB_CONSOLE_CLIENT_ROLES = Object.freeze([
  'account',
  'admin',
  'agent',
  'agents',
  'agents-admin',
  'agents-app',
  'agents-open',
  'agentstudio',
  'agentstudio-admin',
  'agentstudio-app',
  'aiot',
  'aiot-admin',
  'aiot-app',
  'api',
  'appbase',
  'appstore',
  'assets',
  'audio',
  'audio-api',
  'birdcoder2',
  'browser',
  'canvas',
  'cloudrouter',
  'cms',
  'code',
  'codebox',
  'community',
  'company',
  'console',
  'course',
  'customer-service',
  'deploy',
  'deploy-admin',
  'deploy-app',
  'dezhou',
  'discovery',
  'discovery-admin',
  'doc',
  'documents',
  'documents-admin',
  'documents-open',
  'doudizhu',
  'drama',
  'drive',
  'drive-internal',
  'events',
  'feeds',
  'forum',
  'gameengine',
  'games',
  'generations',
  'github',
  'github-workflow',
  'harness',
  'iam',
  'im',
  'image',
  'inventory',
  'invoice',
  'kernel',
  'knowledge',
  'knowledgebase',
  'knowledgebase-admin',
  'llm',
  'llm-admin',
  'llm-app',
  'llm-open',
  'local-router',
  'mahjong',
  'mail',
  'mcp',
  'mem',
  'membership',
  'memory',
  'memory-admin',
  'memory-app',
  'memory-open',
  'merchandise',
  'messaging',
  'modelkit',
  'models',
  'music',
  'news',
  'notary',
  'notary-admin',
  'notes',
  'order',
  'partner',
  'payment',
  'portal',
  'promotion',
  'prompts',
  'router',
  'router-admin',
  'router-open',
  'rtc',
  'search',
  'server',
  'server-admin',
  'server-app',
  'settings',
  'shop',
  'skills',
  'terminal',
  'tts',
  'video',
  'video-cut',
  'voice',
  'web-internal',
  'web-provider-events',
  'xiangqi',
]);

/** Environment keys that carry the registered console host pattern. */
export const CONSOLE_HOST_LABELS_ENV_KEY = 'SDKWORK_CORS_CONSOLE_HOST_LABELS';
export const CONSOLE_HOST_SUFFIX_ENV_KEY = 'SDKWORK_CORS_CONSOLE_HOST_SUFFIX';
export const CONSOLE_HOST_SCHEMES_ENV_KEY = 'SDKWORK_CORS_CONSOLE_HOST_SCHEMES';
export const CONSOLE_HOST_BASE_DOMAINS_ENV_KEY = 'SDKWORK_CORS_CONSOLE_HOST_BASE_DOMAINS';

/**
 * Opt-in registered sub-domain origin rule (`CORS_SPEC.md` §5.1).
 *
 * The console pattern above matches exactly one registered label per host, so it
 * cannot express an operator-chosen brand host (`platform.birdcoder.com`), the
 * apex (`sdkwork.com`) or a nested name (`region.console.sdkwork.com`). These
 * base domains are declared **wholly** trusted instead: every host under them,
 * at any depth, is a first-party browser origin.
 *
 * Trust is still bounded by the registered platform base-domain registry (the
 * Rust `RegisteredSubdomainHosts::validate` rejects anything else), and matching
 * is anchored on whole DNS labels, so `evil-sdkwork.com`,
 * `notsdkwork.com` and `sdkwork.com.attacker.example` stay rejected.
 *
 * Production carries plain HTTP too: the production operator console set that
 * motivated this rule already publishes HTTP origins for these hosts, and the
 * browser is the final arbiter (a mixed-content request is dropped client-side).
 */
export const SUBDOMAIN_TRUSTED_BASE_DOMAINS = Object.freeze([
  'sdkwork.com',
  'aidaxuesheng.com',
  'birdcoder.com',
  'sdkwork.cn',
  'birdcoder.cn',
]);

/** Accepted schemes for the sub-domain rule in every lifecycle environment. */
export const SUBDOMAIN_TRUSTED_SCHEMES = Object.freeze(['http', 'https']);

/** Environment keys that carry the registered sub-domain rule. */
export const SUBDOMAIN_HOST_BASE_DOMAINS_ENV_KEY = 'SDKWORK_CORS_SUBDOMAIN_BASE_DOMAINS';
export const SUBDOMAIN_HOST_SCHEMES_ENV_KEY = 'SDKWORK_CORS_SUBDOMAIN_SCHEMES';

/** The sub-domain rule as the comma-separated values every carrier declares. */
export function canonicalSubdomainHostConfig() {
  return Object.freeze({
    baseDomains: SUBDOMAIN_TRUSTED_BASE_DOMAINS.join(','),
    schemes: SUBDOMAIN_TRUSTED_SCHEMES.join(','),
  });
}

/**
 * Registered client origins the web framework merges into every policy
 * (WEB_FRAMEWORK_SPEC §12), so carriers never need to list them.
 * Mirrors `REGISTERED_SDKWORK_DESKTOP_CORS_ORIGINS` +
 * `REGISTERED_SDKWORK_MINI_PROGRAM_CORS_ORIGINS` in `sdkwork-web-core`.
 */
export const REGISTERED_CLIENT_ORIGINS = Object.freeze([
  'app://dsh',
  'app://birdcoder',
  'app://sdkwork',
  'app://dtupay',
  'tauri://localhost',
  'https://servicewechat.com',
]);

function requireEnvironment(environment) {
  if (!Object.hasOwn(CONSOLE_ENV_SUFFIX, environment)) {
    throw new Error(`unsupported console environment: ${environment}`);
  }
}

/** `router`, `router-admin`, `server-app`, ... -> canonical console host. */
export function consoleHost(role, environment) {
  requireEnvironment(environment);
  return `${role}${CONSOLE_ENV_SUFFIX[environment]}`;
}

/** Every console host label registered for the platform (sorted, deduped). */
export function consoleHostLabelRegistry() {
  return [...new Set(WEB_CONSOLE_CLIENT_ROLES)].sort();
}

/** Registry as the comma-separated value of the labels environment key. */
export function consoleHostLabelsCsv() {
  return consoleHostLabelRegistry().join(',');
}

/** Environment suffix carried by the suffix environment key. */
export function consoleHostSuffix(environment) {
  requireEnvironment(environment);
  return CONSOLE_ENV_SUFFIX[environment];
}

/** Accepted schemes for `environment` (sorted, deduped). */
export function consoleHostSchemes(environment) {
  requireEnvironment(environment);
  return [...new Set(CONSOLE_ENV_SCHEMES[environment])].sort();
}

/** Schemes as the comma-separated value of the schemes environment key. */
export function consoleHostSchemesCsv(environment) {
  return consoleHostSchemes(environment).join(',');
}

/** The complete registered console host configuration for `environment`. */
export function canonicalConsoleHostConfig(environment) {
  return Object.freeze({
    labels: consoleHostLabelsCsv(),
    suffix: consoleHostSuffix(environment),
    schemes: consoleHostSchemesCsv(environment),
  });
}

/**
 * Console host labels for one environment, longest first so that
 * `router-admin-dev` wins over `router-dev` when stripping prefixes.
 */
export function consoleHostLabels(environment) {
  requireEnvironment(environment);
  return consoleHostLabelRegistry()
    .map((role) => `${role}${CONSOLE_ENV_SUFFIX[environment]}`)
    .sort((a, b) => b.length - a.length);
}

/**
 * Every canonical console origin for one environment (sorted, deduped).
 *
 * Retained for gates and tests that need the concrete closure; deployments carry
 * the pattern instead of this list.
 */
export function canonicalConsoleOrigins(environment) {
  requireEnvironment(environment);
  const origins = new Set();
  for (const role of consoleHostLabelRegistry()) {
    for (const domain of BASE_DOMAINS) {
      for (const scheme of CONSOLE_ENV_SCHEMES[environment]) {
        origins.add(`${scheme}://${role}${CONSOLE_ENV_SUFFIX[environment]}.${domain}`);
      }
    }
  }
  return [...origins].sort();
}

/**
 * Non-console origins every carrier keeps verbatim: the per-environment loopback
 * surface operators use to reach the edge locally. The framework only widens a
 * loopback origin when the allow-list carries the `http://localhost` sentinel, so
 * the concrete per-port entries are load-bearing. Desktop shell and
 * mini-program origins are deliberately absent — the web framework merges them
 * into every policy, so repeating them in a carrier only invites drift.
 */
export function canonicalSeedOrigins(environment) {
  requireEnvironment(environment);
  const port = ENVIRONMENT_HOST_PORTS[environment];
  return [`http://localhost:${port}`, `http://127.0.0.1:${port}`];
}

function readJson(path) {
  try {
    return JSON.parse(readFileSync(path, 'utf8').replace(/^\uFEFF/u, ''));
  } catch {
    return null;
  }
}

/** Hosts of a URL or bare authority value, or `null` when it carries none. */
function authorityOf(value) {
  const raw = String(value ?? '').trim();
  if (raw.length === 0) return null;
  const withoutScheme = raw.replace(/^[a-z][a-z0-9+.-]*:\/\//iu, '');
  const authority = withoutScheme.split('/')[0].replace(/:\d+$/u, '').toLowerCase();
  return /^[a-z0-9.-]+$/u.test(authority) && authority.includes('.') ? authority : null;
}

/**
 * Registrable base domain of a declared public host.
 *
 * Every base domain this module reasons about is a registrable two-label domain
 * (`sdkwork.com`, `acme.dev`); a deeper host belongs to the family of its last
 * two labels.
 */
function registrableBaseDomain(host) {
  const labels = String(host ?? '').toLowerCase().split('.');
  if (labels.length < 2) return null;
  const base = labels.slice(-2).join('.');
  return /^[a-z0-9-]+\.[a-z]{2,63}$/u.test(base) ? base : null;
}

/** Every `etc/oem/<key>/oem.json` deployment binding of this repository. */
function readOemBindings() {
  const oemDir = join(REPO_ROOT, 'etc', 'oem');
  if (!existsSync(oemDir)) return [];
  const bindings = [];
  for (const entry of readdirSync(oemDir).sort()) {
    const binding = readJson(join(oemDir, entry, 'oem.json'));
    if (binding) bindings.push(binding);
  }
  return bindings;
}

/**
 * Customer-managed OEM binding domains, read from parsed bindings
 * (`OEM_DEPLOYMENT_SPEC.md` §2.3). A `family` binding names a registered base
 * domain and never contributes a deployment-managed family.
 */
export function oemCustomerManagedBaseDomains(bindings) {
  const bases = new Set();
  for (const binding of bindings ?? []) {
    // A `family` binding names a framework-registered product base domain; it is
    // ordered by etc/brand-domains.json and never widens the trust boundary.
    // Only a `customer-managed` binding declares a domain outside the registry.
    if (String(binding?.brand?.domainClass ?? 'family').trim() !== 'customer-managed') continue;
    const values = [binding?.brand?.primaryDomain];
    for (const lifecycle of Object.values(binding?.environments ?? {})) {
      for (const host of lifecycle?.publicHosts ?? []) values.push(host);
    }
    for (const value of values) {
      const base = registrableBaseDomain(authorityOf(value));
      if (base && !BASE_DOMAINS.includes(base)) bases.add(base);
    }
  }
  return [...bases].sort();
}

/**
 * Browser origin families this deployment owns outside the registered product
 * registry — an OEM/white-label brand, a customer alias, or a campaign host
 * (`OEM_DEPLOYMENT_SPEC.md` §2.1, `APP_RUNTIME_TOPOLOGY_NAMING.md` §9.3).
 *
 * The authority is the deployment's own declaration, never a source constant:
 * the deployment index (`etc/sdkwork.deployment.config.json`) declares every
 * public host the installation serves, and every selected `customer-managed`
 * OEM binding (`etc/oem/<key>/oem.json`) declares its `brand.primaryDomain` plus
 * lifecycle `publicHosts`. A base domain outside the registered family becomes
 * a deployment-managed family, so onboarding a new OEM domain is one declaration
 * followed by the carrier derivation — no code change (`CORS_SPEC.md` §5.2).
 */
export function deploymentManagedBaseDomains(environment) {
  requireEnvironment(environment);
  const bases = new Set();
  const declaration = readJson(join(REPO_ROOT, 'etc', 'sdkwork.deployment.config.json'));
  const entry = declaration?.environments?.[environment] ?? {};
  const hosts = [...(entry.publicHosts ?? [])];
  for (const url of String(entry.cloudApiBaseUrl ?? '').split(';')) hosts.push(url);
  for (const value of hosts) {
    const base = registrableBaseDomain(authorityOf(value));
    if (base && !BASE_DOMAINS.includes(base)) bases.add(base);
  }
  for (const base of oemCustomerManagedBaseDomains(readOemBindings())) bases.add(base);
  return [...bases].sort();
}

/**
 * The allowlist entries that trust a deployment-managed family: the apex (a
 * host wildcard never matches the apex) plus the one-label and multi-label host
 * wildcards `sdkwork-web-core::cors_wildcard` matches.
 *
 * Production carries `https` only (`CORS_SPEC.md` §4.1); non-production adds the
 * plain-HTTP counterpart because that edge also terminates HTTP.
 */
export function canonicalDeploymentManagedOrigins(environment) {
  requireEnvironment(environment);
  const schemes = environment === 'production' ? ['https'] : ['https', 'http'];
  const origins = [];
  for (const scheme of schemes) {
    for (const base of deploymentManagedBaseDomains(environment)) {
      origins.push(`${scheme}://${base}`, `${scheme}://*.${base}`, `${scheme}://**.${base}`);
    }
  }
  return origins;
}

/** True when `origin` is one of the registered desktop/mini-program origins. */
export function isRegisteredClientOrigin(origin) {
  return REGISTERED_CLIENT_ORIGINS.includes(origin);
}

/**
 * True when `origin` is a console origin owned by the canonical registry for any
 * lifecycle environment, i.e. a console entry the pattern already covers and
 * that must not be repeated in the exact allow-list.
 *
 * The host must match `<label><suffix>.<registered base domain>` exactly. Prefix
 * matching would swallow unrelated hosts such as `router.open.sdkwork.com`.
 */
export function isManagedConsoleOrigin(origin) {
  const match = /^https?:\/\/([^/]+)$/u.exec(origin);
  if (!match) return false;
  const host = match[1];
  for (const environment of Object.keys(CONSOLE_ENV_SUFFIX)) {
    for (const label of consoleHostLabels(environment)) {
      for (const domain of BASE_DOMAINS) {
        if (host === `${label}.${domain}`) return true;
      }
    }
  }
  return false;
}

/**
 * True when `origin` is exactly one of the canonical console origins for
 * `environment` (host must match and the scheme must be allowed).
 */
export function isCanonicalConsoleOrigin(origin, environment) {
  requireEnvironment(environment);
  const match = /^(https?):\/\/([^/]+)$/u.exec(origin);
  if (!match) return false;
  const [, scheme, host] = match;
  if (!CONSOLE_ENV_SCHEMES[environment].includes(scheme)) return false;
  for (const label of consoleHostLabels(environment)) {
    for (const domain of BASE_DOMAINS) {
      if (host === `${label}.${domain}`) return true;
    }
  }
  return false;
}

/**
 * True when `origin` is covered by the registered console host pattern for
 * `environment`, i.e. the deployment's pattern would allow it.
 */
export function isPatternCoveredOrigin(origin, environment) {
  requireEnvironment(environment);
  const match = /^(https?):\/\/([^/]+)$/u.exec(origin);
  if (!match) return false;
  const [, scheme, hostPort] = match;
  if (!CONSOLE_ENV_SCHEMES[environment].includes(scheme)) return false;
  const host = hostPort.replace(/:\d+$/, '');
  return consoleHostLabels(environment).some((label) =>
    BASE_DOMAINS.some((domain) => host === `${label}.${domain}`),
  );
}

/**
 * True when `host` is a console host for `environment`, i.e. the deployment's
 * registered console host pattern accepts it.
 */
export function isConsoleHostForEnvironment(host, environment) {
  requireEnvironment(environment);
  return consoleHostLabels(environment).some((label) =>
    BASE_DOMAINS.some((domain) => host === `${label}.${domain}`),
  );
}

/**
 * Protocol-agnostic host of an exact http(s) origin, or undefined when the
 * origin is not a plain browser origin (app://, tauri://, ...).
 */
export function httpHostOf(origin) {
  const match = /^https?:\/\/([^/]+)$/u.exec(origin);
  return match ? match[1] : undefined;
}
