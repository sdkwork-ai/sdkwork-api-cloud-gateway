#!/usr/bin/env node
/**
 * Regression tests for the canonical browser CORS configuration.
 *
 * Guards the invariants the compact (pattern) form depends on:
 *   - the label registry stays a superset of the previously materialized exact
 *     allow-list, so swapping enumeration for the pattern cannot drop a console;
 *   - the pattern still expresses the full
 *     `label x base domain x environment x scheme` closure;
 *   - production stays HTTPS-only while non-production keeps HTTP;
 *   - the edge self-origin (`api`), the webserver consoles (`server*`) and every
 *     module console family stay covered;
 *   - port-bearing, nested-host and loopback origins behave as the framework
 *     matches them.
 */

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import { ENVIRONMENTS } from './deployment-environments.mjs';
import {
  BASE_DOMAINS,
  canonicalConsoleHostConfig,
  canonicalConsoleOrigins,
  canonicalDeploymentManagedOrigins,
  canonicalSeedOrigins,
  canonicalSubdomainHostConfig,
  CONSOLE_ENV_SCHEMES,
  CONSOLE_ENV_SUFFIX,
  consoleHostLabelRegistry,
  deploymentManagedBaseDomains,
  isCanonicalConsoleOrigin,
  isConsoleHostForEnvironment,
  isManagedConsoleOrigin,
  isPatternCoveredOrigin,
  isRegisteredClientOrigin,
  oemCustomerManagedBaseDomains,
  SUBDOMAIN_TRUSTED_BASE_DOMAINS,
  SUBDOMAIN_TRUSTED_SCHEMES,
  WEB_CONSOLE_CLIENT_ROLES,
} from './cors-allowed-origins.mjs';

const APP_ROOT = path.join(path.dirname(fileURLToPath(import.meta.url)), '..');

/**
 * Labels the previously materialized (and five-environment verified) exact
 * allow-list carried. The pattern must remain a superset of these: if one is
 * dropped, the compact form is a silent CORS regression.
 */
const PREVIOUSLY_MATERIALIZED_LABELS = [
  'account',
  'admin',
  'agents',
  'agentstudio',
  'api',
  'appstore',
  'assets',
  'cloudrouter',
  'cms',
  'code',
  'community',
  'drive',
  'iam',
  'im',
  'portal',
  'router',
  'router-admin',
  'router-open',
  'settings',
];

test('label registry is a superset of the previously materialized allow-list', () => {
  const registry = new Set(consoleHostLabelRegistry());
  for (const label of PREVIOUSLY_MATERIALIZED_LABELS) {
    assert.ok(registry.has(label), `label ${label} was dropped by the compact form`);
  }
  assert.ok(
    registry.size >= PREVIOUSLY_MATERIALIZED_LABELS.length,
    'registry shrank below the enumerated allow-list',
  );
});

test('every registered label is a single lowercase DNS label and unique', () => {
  const labels = consoleHostLabelRegistry();
  assert.equal(new Set(WEB_CONSOLE_CLIENT_ROLES).size, WEB_CONSOLE_CLIENT_ROLES.length);
  for (const label of labels) {
    assert.match(label, /^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$/, `not a DNS label: ${label}`);
    assert.ok(!label.includes('.'), `labels must not nest: ${label}`);
  }
});

test('the pattern expresses the full label x base-domain x scheme closure', () => {
  for (const environment of ENVIRONMENTS) {
    const origins = canonicalConsoleOrigins(environment);
    const expected =
      consoleHostLabelRegistry().length *
      BASE_DOMAINS.length *
      CONSOLE_ENV_SCHEMES[environment].length;
    assert.equal(origins.length, expected, `${environment}: closure size`);
    assert.equal(new Set(origins).size, origins.length, `${environment}: deduplicated`);
    for (const origin of origins) {
      assert.ok(isCanonicalConsoleOrigin(origin, environment), `${environment}: ${origin}`);
      assert.ok(isPatternCoveredOrigin(origin, environment), `${environment}: ${origin}`);
    }
  }
});

test('the reported preflight failure is covered in every environment', () => {
  // http://api-dev.sdkwork.com/... called from http://im-dev.sdkwork.com was
  // blocked because the carrier omitted the origin.
  assert.ok(isPatternCoveredOrigin('http://im-dev.sdkwork.com', 'development'));
  assert.ok(isPatternCoveredOrigin('http://im-test.sdkwork.com', 'test'));
  assert.ok(isPatternCoveredOrigin('http://im-staging.sdkwork.com', 'staging'));
  assert.ok(isPatternCoveredOrigin('http://im-demo.sdkwork.com', 'demo'));
  assert.ok(isPatternCoveredOrigin('https://im.sdkwork.com', 'production'));
});

test('the edge self-origin and the bundled webserver consoles stay covered', () => {
  // `api` is a registered label: the development PC console is served from the
  // API plane host, and that origin was in the previously verified allow-list.
  assert.ok(isPatternCoveredOrigin('http://api-dev.sdkwork.com', 'development'));
  assert.ok(isPatternCoveredOrigin('https://api.sdkwork.com', 'production'));
  for (const label of ['server', 'server-admin', 'server-app']) {
    assert.ok(isPatternCoveredOrigin(`http://${label}-dev.sdkwork.com`, 'development'), label);
    assert.ok(isPatternCoveredOrigin(`https://${label}.sdkwork.com`, 'production'), label);
  }
});

test('production is HTTPS-only while non-production keeps HTTP', () => {
  assert.ok(!isPatternCoveredOrigin('http://im.sdkwork.com', 'production'));
  assert.ok(isPatternCoveredOrigin('https://im.sdkwork.com', 'production'));
  assert.ok(isPatternCoveredOrigin('http://im-dev.sdkwork.com', 'development'));
  assert.ok(isPatternCoveredOrigin('https://im-dev.sdkwork.com', 'development'));
  assert.ok(!isPatternCoveredOrigin('http://im-dev.sdkwork.com', 'production'));
  assert.ok(!isPatternCoveredOrigin('https://im-dev.sdkwork.com', 'production'));
});

test('the pattern is exact: ports yes, nesting no', () => {
  // A dev console served on a non-standard port is still the same host.
  assert.ok(isPatternCoveredOrigin('http://im-dev.sdkwork.com:13800', 'development'));
  // Prefix matching must never swallow a nested host.
  assert.ok(!isPatternCoveredOrigin('http://router.open.sdkwork.com', 'production'));
  assert.ok(!isPatternCoveredOrigin('http://im-dev.sdkwork.com.attacker.example', 'development'));
  assert.ok(!isPatternCoveredOrigin('http://notregistered.example.com', 'development'));
  assert.ok(!isPatternCoveredOrigin('http://user@im-dev.sdkwork.com', 'development'));
  assert.ok(!isPatternCoveredOrigin('ftp://im-dev.sdkwork.com', 'development'));
  assert.ok(!isPatternCoveredOrigin('null', 'development'));
  assert.ok(!isPatternCoveredOrigin('app://dsh', 'development'));
});

test('loopback seeds are exact-only and never pattern-covered', () => {
  for (const environment of ENVIRONMENTS) {
    const seeds = canonicalSeedOrigins(environment);
    assert.equal(seeds.length, 2, `${environment}: loopback seeds`);
    for (const seed of seeds) {
      assert.match(seed, /^http:\/\/(localhost|127\.0\.0\.1):\d+$/u, seed);
      assert.ok(!isPatternCoveredOrigin(seed, environment), `${environment}: ${seed}`);
    }
  }
});

test('registered client origins are merged by the framework, not listed', () => {
  for (const origin of ['app://dsh', 'tauri://localhost', 'https://servicewechat.com']) {
    assert.ok(isRegisteredClientOrigin(origin), origin);
    assert.ok(!isManagedConsoleOrigin(origin), origin);
  }
});

test('managed-console classifier tracks the registry', () => {
  assert.ok(isManagedConsoleOrigin('http://im-dev.sdkwork.com'));
  assert.ok(isManagedConsoleOrigin('http://router-admin-dev.sdkwork.com'));
  assert.ok(isManagedConsoleOrigin('https://account.sdkwork.com'));
  assert.ok(isManagedConsoleOrigin('http://cloudrouter-dev.sdkwork.com'));
  assert.ok(isManagedConsoleOrigin('http://server-dev.sdkwork.com'));
  // The API plane host is registered now that `api` is a label.
  assert.ok(isManagedConsoleOrigin('http://api-dev.sdkwork.com'));
  // Dead placeholders and non-console origins never became labels.
  assert.ok(!isManagedConsoleOrigin('http://router-admin-{s}.sdkwork.com'));
  assert.ok(!isManagedConsoleOrigin('http://localhost:3910'));
  assert.ok(!isManagedConsoleOrigin('http://router.open.sdkwork.com'));
});

test('environment suffix and scheme tables match the deployment registry', () => {
  for (const environment of ENVIRONMENTS) {
    assert.ok(CONSOLE_ENV_SUFFIX[environment] !== undefined, `${environment}: suffix`);
    assert.ok(CONSOLE_ENV_SCHEMES[environment]?.length > 0, `${environment}: schemes`);
    const config = canonicalConsoleHostConfig(environment);
    assert.equal(config.suffix, CONSOLE_ENV_SUFFIX[environment]);
    assert.equal(config.labels.split(',').length, consoleHostLabelRegistry().length);
    assert.ok(
      isConsoleHostForEnvironment(
        `im${CONSOLE_ENV_SUFFIX[environment]}.sdkwork.com`,
        environment,
      ),
    );
  }
});

test('base domain registry mirrors the platform base-domain family', () => {
  assert.equal(BASE_DOMAINS.length, 17);
  assert.equal(new Set(BASE_DOMAINS).size, BASE_DOMAINS.length);
  assert.ok(BASE_DOMAINS.includes('sdkwork.com'));
  assert.ok(BASE_DOMAINS.includes('aidaxuesheng.com'));
  assert.ok(BASE_DOMAINS.includes('86offer.cn'));
});

test('the sub-domain rule is opt-in, registered and environment-independent', () => {
  assert.deepEqual([...SUBDOMAIN_TRUSTED_BASE_DOMAINS], [
    'sdkwork.com',
    'aidaxuesheng.com',
    'birdcoder.com',
    'sdkwork.cn',
    'birdcoder.cn',
  ]);
  assert.deepEqual([...SUBDOMAIN_TRUSTED_SCHEMES], ['http', 'https']);
  // Every trusted base domain is a registered platform domain; nothing else may
  // ever be added here (the Rust validator rejects it at startup).
  for (const domain of SUBDOMAIN_TRUSTED_BASE_DOMAINS) {
    assert.ok(BASE_DOMAINS.includes(domain), domain);
  }
  assert.equal(new Set(SUBDOMAIN_TRUSTED_BASE_DOMAINS).size, SUBDOMAIN_TRUSTED_BASE_DOMAINS.length);
  const config = canonicalSubdomainHostConfig();
  assert.equal(config.baseDomains, SUBDOMAIN_TRUSTED_BASE_DOMAINS.join(','));
  assert.equal(config.schemes, SUBDOMAIN_TRUSTED_SCHEMES.join(','));
});

test('the reported conditional-write failure is covered by the sub-domain rule', () => {
  // The production console `platform.birdcoder.com` is not a registered console
  // label, so the single-label pattern cannot express it. The reported preflight
  // failure (`Request header field if-match is not allowed`) came from that
  // origin, and it must stay reachable through the whole-sub-domain rule.
  assert.ok(!isPatternCoveredOrigin('https://platform.birdcoder.com', 'production'));
  assert.ok(SUBDOMAIN_TRUSTED_BASE_DOMAINS.includes('birdcoder.com'));
});

test('deployment-managed origin families derive from the deployment declaration', () => {
  // CORS_SPEC.md section 5.2: an OEM/white-label brand or a customer-managed
  // host family is data, not a source constant. The authority is the public host
  // the deployment declares in its own index, so onboarding a new OEM domain is
  // one declaration plus this derivation.
  const declaration = JSON.parse(
    readFileSync(path.join(APP_ROOT, 'etc', 'sdkwork.deployment.config.json'), 'utf8'),
  );
  const productionHosts = declaration.environments.production.publicHosts;
  assert.ok(
    productionHosts.includes('api.aidaxuesheng.com'),
    'the production campaign host must stay declared',
  );
  // `aidaxuesheng.com` entered the registered product registry
  // (APP_RUNTIME_TOPOLOGY_NAMING section 9.3), so its apex plus every
  // sub-domain is trusted through the section 5.1 registered sub-domain rule
  // (SUBDOMAIN_TRUSTED_BASE_DOMAINS), not a section 5.2 wildcard family in the
  // exact allow-list: the specs CORS scanner rejects host wildcards on
  // registered base domains by design.
  assert.ok(BASE_DOMAINS.includes('aidaxuesheng.com'));
  assert.ok(SUBDOMAIN_TRUSTED_BASE_DOMAINS.includes('aidaxuesheng.com'));
  assert.deepEqual(deploymentManagedBaseDomains('production'), []);
  assert.deepEqual(canonicalDeploymentManagedOrigins('production'), []);

  // The family never overlaps the registered product registry: those bases are
  // governed by the console pattern / registered sub-domain rule instead.
  for (const base of deploymentManagedBaseDomains('production')) {
    assert.ok(!BASE_DOMAINS.includes(base), `${base} must not be a registered base domain`);
  }
  // Production is HTTPS-only; no other lifecycle declares an out-of-registry
  // public host today, so their carriers stay seed-only.
  assert.ok(canonicalDeploymentManagedOrigins('production').every((origin) => origin.startsWith('https://')));
  for (const environment of ['development', 'test', 'staging', 'demo']) {
    assert.deepEqual(deploymentManagedBaseDomains(environment), [], environment);
    assert.deepEqual(canonicalDeploymentManagedOrigins(environment), [], environment);
  }
});

test('only customer-managed OEM bindings widen the deployment-managed families', () => {
  // OEM_DEPLOYMENT_SPEC.md section 2.3: a `family` binding names a registered
  // product base domain and never widens the trust boundary; only a
  // `customer-managed` binding declares a domain outside the framework registry.
  const bindings = [
    { brand: { primaryDomain: 'birdcoder.com' } },
    { brand: { primaryDomain: 'sdkwork.com', domainClass: 'family' } },
    {
      brand: { primaryDomain: 'acme.dev', domainClass: 'customer-managed' },
      environments: { production: { publicHosts: ['acme.dev'] } },
    },
    { brand: { primaryDomain: 'other.io', domainClass: 'customer-managed' } },
  ];
  assert.deepEqual(oemCustomerManagedBaseDomains(bindings), ['acme.dev', 'other.io']);
  assert.deepEqual(oemCustomerManagedBaseDomains([]), []);
  assert.deepEqual(oemCustomerManagedBaseDomains(undefined), []);
});
