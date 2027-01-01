import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { parse } from 'yaml';

import { parseDotEnv } from '../../sdkwork-specs/tools/postgres/postgres-config.mjs';
import {
  ENVIRONMENTS,
  ENVIRONMENT_HOST_PORTS,
} from './deployment-environments.mjs';
import {
  resolveExampleEnvironment,
  validateDeploymentEnvironment,
  validateDeploymentMatrix,
} from './validate-docker-deployment.mjs';
import {
  canonicalDeploymentManagedOrigins,
  canonicalSeedOrigins,
} from './cors-allowed-origins.mjs';

const appRoot = path.resolve('.');
const environments = ENVIRONMENTS;
const profiles = ['standalone', 'cloud'];
// Registered public base-domain family (ENVIRONMENT_SPEC §5.1.0.1). Keep
// aligned with bin/lib/deploy-environments.sh SDKWORK_DEPLOY_DOMAINS.
const baseDomains = [
  'sdkwork.com', 'aidaxuesheng.com', 'birdcoder.com', 'dtupay.com', 'noaper.com',
  'sdkwork.cn', 'birdcoder.cn', 'dtupay.cn', 'noaper.cn',
  'skubc.com', 'skubc.cn',
  'zowalk.com', 'zowalk.cn',
  'offer86.com', 'offer86.cn',
  '86offer.com', '86offer.cn',
];
const suffixes = {
  development: 'dev',
  test: 'test',
  staging: 'staging',
  demo: 'demo',
  production: '',
};

// The production campaign host `api.aidaxuesheng.com` leads the deployment
// index's production publicHosts list (declared ordering), even though the
// base now sits second in registry order; every other environment follows
// registry order exactly.
const campaignProductionHosts = ['api.aidaxuesheng.com'];

function expectedHosts(environment) {
  const role = suffixes[environment] ? `api-${suffixes[environment]}` : 'api';
  return baseDomains.map((domain) => `${role}.${domain}`);
}

function expectedRegistryHosts(environment) {
  return environment === 'production'
    ? [...campaignProductionHosts, ...expectedHosts(environment).filter((host) => !campaignProductionHosts.includes(host))]
    : expectedHosts(environment);
}

test('deployment index and topology expose the complete canonical profile matrix', () => {
  const index = JSON.parse(readFileSync(path.join(appRoot, 'etc', 'sdkwork.deployment.config.json')));
  const topology = JSON.parse(readFileSync(path.join(appRoot, 'specs', 'topology.spec.json')));
  for (const environment of environments) {
    assert.deepEqual(index.environments[environment].publicHosts, expectedRegistryHosts(environment));
    for (const deploymentProfile of profiles) {
      const profileId = `${deploymentProfile}.${environment}`;
      assert.equal(index.profiles[profileId].config, `topology/${profileId}.env`);
      assert.equal(topology.profileFiles[profileId], `etc/topology/${profileId}.env`);
      assert.ok(topology.orchestration.profiles[profileId]);
    }
  }
  const topologyHosts = topology.cloudPublicHosts['platform.api-gateway'].httpHosts;
  for (const host of expectedHosts('production')) {
    assert.ok(topologyHosts.includes(host), `topology missing ${host}`);
  }
});

test('docker examples bind exactly the registered host family', () => {
  for (const environment of environments) {
    const file = path.join(appRoot, 'docker', 'env', `${environment}.env.example`);
    const env = parseDotEnv(readFileSync(file, 'utf8'));
    const resolved = { ...env };
    resolved.GATEWAY_IMAGE = 'sdkwork-api-cloud-gateway:test';
    resolved.GATEWAY_POSTGRES_PASSWORD = 'test-only-password';
    for (const key of Object.keys(resolved)) {
      if (resolved[key] === '<CHANGE_ME>') {
        resolved[key] = `test-only-${key.toLowerCase()}`;
      }
    }
    const summary = validateDeploymentEnvironment(resolved, 'embedded');
    assert.deepEqual(summary.hosts, expectedHosts(environment));
    assert.equal(resolved.GATEWAY_IM_PRINCIPAL_DIRECTORY, 'postgres');
    assert.equal(resolved.GATEWAY_IM_ALLOW_ALL_PRINCIPALS, 'false');
    assert.match(resolved.GATEWAY_IM_ID_NODE_ID, /^(?:[0-9]|[1-9][0-9]{1,2}|10[01][0-9]|102[0-3])$/u);
    assert.ok(Number.parseInt(resolved.GATEWAY_KNOWLEDGEBASE_TENANT_ID, 10) > 0);
    assert.ok(
      resolved.GATEWAY_KNOWLEDGEBASE_ORGANIZATION_ID !== undefined
        && /^(?:0|[1-9][0-9]*)$/u.test(resolved.GATEWAY_KNOWLEDGEBASE_ORGANIZATION_ID),
      'GATEWAY_KNOWLEDGEBASE_ORGANIZATION_ID must be a nonnegative integer',
    );
  }
});

test('docker templates open the loopback-only local debug CORS allowance', () => {
  // CORS_SPEC section 4.2 keeps loopback origins out of production-like
  // profiles, so a browser console served by a local dev server cannot call a
  // deployed edge cross-origin. The explicit debug allowance is the narrow
  // exception: every loopback port (localhost / 127.0.0.1 / [::1], http or
  // https), declared by the packaged env templates and mapped by both compose
  // files.
  const debugOrigins =
    'http://localhost:*,https://localhost:*,http://127.0.0.1:*,https://127.0.0.1:*,http://[::1]:*,https://[::1]:*';
  const singleNode = readFileSync(path.join(appRoot, 'docker-compose.yml'), 'utf8');
  assert.match(
    singleNode,
    /SDKWORK_CORS_LOCAL_DEBUG_ORIGINS: \$\{GATEWAY_CORS_LOCAL_DEBUG_ORIGINS-http:\/\/localhost:\*,https:\/\/localhost:\*,http:\/\/127\.0\.0\.1:\*,https:\/\/127\.0\.0\.1:\*,http:\/\/\[::1\]:\*,https:\/\/\[::1\]:\*\}/u,
  );
  const bundle = readFileSync(path.join(appRoot, 'docker-compose.bundle.yml'), 'utf8');
  assert.match(
    bundle,
    /SDKWORK_CORS_LOCAL_DEBUG_ORIGINS: \$\{GATEWAY_CORS_LOCAL_DEBUG_ORIGINS:-\}/u,
  );
  for (const file of [
    ...environments.map((environment) => path.join(appRoot, 'docker', 'env', `${environment}.env.example`)),
    path.join(appRoot, 'docker', '.env.example'),
  ]) {
    const env = parseDotEnv(readFileSync(file, 'utf8'));
    assert.equal(
      env.GATEWAY_CORS_LOCAL_DEBUG_ORIGINS,
      debugOrigins,
      `${path.relative(appRoot, file)} must open the local debug CORS allowance`,
    );
  }
});

test('production carriers trust the aidaxuesheng family via the registered sub-domain rule', () => {
  // `aidaxuesheng.com` is in the registered product registry
  // (APP_RUNTIME_TOPOLOGY_NAMING section 9.3; CORS_SPEC.md section 5.1): the
  // apex plus every sub-domain is trusted by the whole-sub-domain rule carried
  // in GATEWAY_CORS_SUBDOMAIN_BASE_DOMAINS, while the exact allow-list stays
  // seed-only (host wildcards on registered bases are scanner defects).
  const productionEnv = parseDotEnv(readFileSync(
    path.join(appRoot, 'docker', 'env', 'production.env.example'),
    'utf8',
  ));
  assert.equal(
    productionEnv.GATEWAY_CORS_ALLOWED_ORIGINS,
    canonicalSeedOrigins('production').join(','),
  );
  assert.ok(
    productionEnv.GATEWAY_CORS_SUBDOMAIN_BASE_DOMAINS.split(',').includes('aidaxuesheng.com'),
    'production carriers must trust the aidaxuesheng.com apex and every sub-domain',
  );
  assert.deepEqual(canonicalDeploymentManagedOrigins('production'), []);

  // Dropping the base from the sub-domain rule is drift the deployment gate
  // must reject.
  const drifted = {
    ...productionEnv,
    GATEWAY_CORS_SUBDOMAIN_BASE_DOMAINS: productionEnv.GATEWAY_CORS_SUBDOMAIN_BASE_DOMAINS
      .split(',')
      .filter((domain) => domain !== 'aidaxuesheng.com')
      .join(','),
  };
  assert.throws(
    () => validateDeploymentEnvironment(resolveExampleEnvironment(drifted, 'embedded'), 'embedded'),
    /GATEWAY_CORS_SUBDOMAIN_BASE_DOMAINS is missing/u,
  );
  for (const environment of environments.filter((name) => name !== 'production')) {
    assert.deepEqual(canonicalDeploymentManagedOrigins(environment), [], environment);
  }
});

test('container deployment matrix covers both dependency modes in every environment', () => {
  const summaries = validateDeploymentMatrix(appRoot);
  assert.equal(summaries.length, environments.length * 2);
  assert.deepEqual(new Set(summaries.map(({ mode }) => mode)), new Set(['embedded', 'external']));
  assert.deepEqual(
    new Set(summaries.map(({ environment }) => environment)),
    new Set(environments),
  );

  const production = parseDotEnv(readFileSync(
    path.join(appRoot, 'docker', 'env', 'production.env.example'),
    'utf8',
  ));
  const external = resolveExampleEnvironment(production, 'external');
  assert.doesNotMatch(JSON.stringify(external), /<[^>]+>/u);
  assert.equal(external.GATEWAY_POSTGRES_HOST, 'postgres.validation.internal');
  assert.equal(external.GATEWAY_CLOUDROUTER_REDIS_HOST, 'redis.validation.internal');
});

test('derived PostgreSQL URLs reject reserved credentials unless an encoded URL is explicit', () => {
  const source = parseDotEnv(readFileSync(
    path.join(appRoot, 'docker', 'env', 'development.env.example'),
    'utf8',
  ));
  const env = resolveExampleEnvironment(source, 'embedded');
  env.GATEWAY_POSTGRES_PASSWORD = 'unsafe/password';
  assert.throws(
    () => validateDeploymentEnvironment(env, 'embedded'),
    /set an encoded SDKWORK_DATABASE_URL/u,
  );

  env.SDKWORK_DATABASE_URL =
    'postgresql://sdkwork_ai_dev:unsafe%2Fpassword@postgres:5432/sdkwork_ai_dev?sslmode=disable&options=-c%20search_path%3Dsdkwork_ai_dev';
  assert.doesNotThrow(() => validateDeploymentEnvironment(env, 'embedded'));

  delete env.SDKWORK_DATABASE_URL;
  env.GATEWAY_POSTGRES_PASSWORD = '';
  env.GATEWAY_POSTGRES_PASSWORD_FILE = '/run/secrets/sdkwork/database.password';
  assert.throws(
    () => validateDeploymentEnvironment(env, 'embedded'),
    /SDKWORK_DATABASE_URL is required/u,
  );
});

test('database, schema, and role identities stay canonical for every environment', () => {
  const source = parseDotEnv(readFileSync(
    path.join(appRoot, 'docker', 'env', 'development.env.example'),
    'utf8',
  ));
  const env = resolveExampleEnvironment(source, 'external');
  env.GATEWAY_POSTGRES_USER = 'managed_gateway_user';
  assert.throws(
    () => validateDeploymentEnvironment(env, 'external'),
    /GATEWAY_POSTGRES_USER must be sdkwork_ai_dev/u,
  );
});

test('all source topology profiles select the durable IM principal directory', () => {
  for (const environment of environments) {
    for (const deploymentProfile of profiles) {
      const profileId = `${deploymentProfile}.${environment}`;
      const env = parseDotEnv(
        readFileSync(path.join(appRoot, 'etc', 'topology', `${profileId}.env`), 'utf8'),
      );
      assert.equal(env.SDKWORK_IM_PRINCIPAL_DIRECTORY, 'postgres', profileId);
    }
  }
});

test('default compose uses external PostgreSQL/Redis; embedded is opt-in', () => {
  const compose = readFileSync(path.join(appRoot, 'docker-compose.yml'), 'utf8');
  const bundleCompose = readFileSync(path.join(appRoot, 'docker-compose.bundle.yml'), 'utf8');
  const embedded = readFileSync(path.join(appRoot, 'docker-compose.embedded.yml'), 'utf8');
  const externalShim = readFileSync(path.join(appRoot, 'docker-compose.external.yml'), 'utf8');
  assert.match(compose, /profiles: \["embedded"\]/u);
  assert.match(compose, /GATEWAY_POSTGRES_HOST:-host\.docker\.internal/u);
  assert.match(compose, /GATEWAY_CLOUDROUTER_REDIS_HOST:-host\.docker\.internal/u);
  assert.match(compose, /GATEWAY_CLOUDROUTER_REDIS_PORT:-6379/u);
  assert.match(compose, /SDKWORK_CLOUDROUTER_PROVIDER_RATE_LIMIT_ESTIMATED_INSTANCE_COUNT: \$\{GATEWAY_CLOUDROUTER_PROVIDER_RATE_LIMIT_ESTIMATED_INSTANCE_COUNT:-1\}/u);
  assert.match(bundleCompose, /SDKWORK_CLOUDROUTER_PROVIDER_RATE_LIMIT_ESTIMATED_INSTANCE_COUNT: \$\{GATEWAY_CLOUDROUTER_PROVIDER_RATE_LIMIT_ESTIMATED_INSTANCE_COUNT:-1\}/u);
  assert.match(compose, /SDKWORK_CLOUDROUTER_REDIS_PASSWORD: \$\{GATEWAY_CLOUDROUTER_REDIS_PASSWORD:-\}/u);
  assert.match(compose, /\/etc\/sdkwork\/api-gateway\/config\.toml/u);
  assert.match(compose, /host\.docker\.internal:host-gateway/u);
  assert.match(compose, /sdkwork-webserver is an independent Docker deployment/u);
  assert.doesNotMatch(compose, /SDKWORK_WEBSERVER_/u);
  assert.match(embedded, /SDKWORK_CLOUDROUTER_REDIS_HOST: redis/u);
  assert.match(embedded, /SDKWORK_CLOUDROUTER_REDIS_PASSWORD: ""/u);
  assert.match(externalShim, /external PostgreSQL\/Redis is now the default/u);
});

test('every container surface publishes the canonical deployment profile', () => {
  // APP_SDK_INTEGRATION_SPEC §5.2: embedded Rust SDK consumers resolve
  // split-versus-embedded from SDKWORK_DEPLOYMENT_PROFILE alone. A container
  // that declares only the application-scoped alias silently runs its dependency
  // assemblies as `split` and dials the Cloud Router split default
  // (http://127.0.0.1:3900) — the production 50301 incident on container port
  // 8080. Every compose input that can create the gateway container must carry
  // the canonical key, tracking the same GATEWAY_DEPLOYMENT_PROFILE input.
  for (const file of [
    'docker-compose.yml',
    'docker-compose.bundle.yml',
    'docker-compose.override.yml',
    'docker-compose.bundle.attach-override.yml',
  ]) {
    const compose = readFileSync(path.join(appRoot, file), 'utf8');
    assert.match(compose, /SDKWORK_DEPLOYMENT_PROFILE: \$\{GATEWAY_DEPLOYMENT_PROFILE:-standalone\}/u, file);
  }
  for (const file of ['docker-compose.yml', 'docker-compose.bundle.yml']) {
    const compose = readFileSync(path.join(appRoot, file), 'utf8');
    assert.match(compose, /SDKWORK_API_CLOUD_GATEWAY_DEPLOYMENT_PROFILE: \$\{GATEWAY_DEPLOYMENT_PROFILE:-standalone\}/u, file);
    assert.match(
      compose,
      /SDKWORK_API_CLOUD_GATEWAY_SEED_ON_START: \$\{SDKWORK_API_CLOUD_GATEWAY_SEED_ON_START:-false\}/u,
      file,
    );
  }
  const entrypoint = readFileSync(
    path.join(appRoot, 'bin', 'container', 'entrypoint'),
    'utf8',
  );
  assert.match(entrypoint, /export SDKWORK_DEPLOYMENT_PROFILE=/u);
  assert.match(entrypoint, /SDKWORK_API_CLOUD_GATEWAY_DEPLOYMENT_PROFILE:-standalone/u);
  assert.match(entrypoint, /standalone\|cloud/u);
  for (const environment of environments) {
    const env = parseDotEnv(readFileSync(
      path.join(appRoot, 'docker', 'env', `${environment}.env.example`),
      'utf8',
    ));
    assert.equal(env.GATEWAY_DEPLOYMENT_PROFILE, 'standalone', environment);
    assert.equal(
      env.SDKWORK_API_CLOUD_GATEWAY_SEED_ON_START,
      'false',
      `${environment}: seed-on-start must default off`,
    );
  }
});

test('container image packages the official Knowledgebase RPC sidecar', () => {
  const buildScript = readFileSync(
    path.join(appRoot, 'scripts', 'build-api-cloud-gateway-container.mjs'),
    'utf8',
  );
  const dockerfile = readFileSync(path.join(appRoot, 'Dockerfile'), 'utf8');

  assert.match(buildScript, /sdkwork-intelligence-knowledgebase-rpc-bin/u);
  assert.match(buildScript, /sdkwork-knowledgebase/u);
  assert.match(buildScript, /knowledgebaseRpcBinaryPath/u);
  assert.match(buildScript, /'bin', 'container', 'knowledgebase-rpc-entrypoint'/u);
  assert.match(dockerfile, /KNOWLEDGEBASE_RPC_BINARY/u);
  assert.match(dockerfile, /container\/knowledgebase-rpc-entrypoint/u);
});

test('container composition wires the IM Knowledgebase client through strict RPC security', () => {
  const compose = readFileSync(path.join(appRoot, 'docker-compose.yml'), 'utf8');
  const entrypoint = readFileSync(
    path.join(appRoot, 'bin', 'container', 'knowledgebase-rpc-entrypoint'),
    'utf8',
  );

  assert.match(compose, /knowledgebase-rpc:/u);
  assert.match(compose, /SDKWORK_KNOWLEDGEBASE_RPC_MTLS_ENABLED: "true"/u);
  assert.match(compose, /SDKWORK_KNOWLEDGEBASE_RPC_SPIFFE_TRUST_DOMAIN: sdkwork\.internal/u);
  assert.match(compose, /SDKWORK_KNOWLEDGEBASE_TENANT_ID:/u);
  assert.match(compose, /SDKWORK_KNOWLEDGEBASE_DEPLOYMENT_PROFILE: standalone/u);
  assert.match(compose, /SDKWORK_KNOWLEDGEBASE_SECRETS_ENCRYPTION_KEY_FILE:/u);
  assert.doesNotMatch(compose, /SDKWORK_WEBSERVER_/u);
  assert.match(compose, /sdkwork-webserver is an independent Docker deployment/u);
  assert.match(compose, /SDKWORK_IM_KNOWLEDGEBASE_RPC_CLIENT_ENDPOINT:/u);
  assert.match(compose, /SDKWORK_IM_ID_NODE_ID:/u);
  assert.match(compose, /SDKWORK_IM_GROUP_KNOWLEDGEBASE_LAUNCH_TICKET_SECRET_FILE:/u);
  assert.match(compose, /SDKWORK_DATABASE_URL: \$\{SDKWORK_DATABASE_URL:-postgresql:/u);
  assert.match(compose, /SDKWORK_RTC_STATE_REDIS_URL:/u);
  assert.match(compose, /SDKWORK_IM_KNOWLEDGEBASE_RPC_CLIENT_CA_CERT_PATH:/u);
  assert.match(compose, /SDKWORK_IM_KNOWLEDGEBASE_RPC_CLIENT_CERT_PATH:/u);
  assert.match(compose, /SDKWORK_IM_KNOWLEDGEBASE_RPC_CLIENT_KEY_PATH:/u);
  assert.match(compose, /SDKWORK_IM_KNOWLEDGEBASE_RPC_CLIENT_TLS_DOMAIN:/u);
  assert.match(
    compose,
    /SDKWORK_IM_KNOWLEDGEBASE_RPC_CLIENT_CALLER_CONTEXT_SIGNING_KEY_FILE:/u,
  );
  // Fresh installs must not deadlock: the sidecar validates drive tables that
  // only the gateway bootstrap creates, so ordering is service_started and the
  // gateway entrypoint performs the bounded RPC-port wait.
  assert.match(compose, /gateway:\s+[\s\S]*knowledgebase-rpc:\s+condition: service_started/u);
  assert.match(entrypoint, /URI:spiffe:\/\/sdkwork\.internal\/sdkwork\/service\/sdkwork-im/u);
  assert.match(entrypoint, /subjectAltName=DNS:knowledgebase\.local,DNS:knowledgebase-rpc/u);
  assert.match(entrypoint, /openssl rand -base64 32/u);
  assert.match(entrypoint, /openssl rand -base64 48/u);
  assert.match(entrypoint, /knowledgebase-secrets\.key/u);
  assert.match(entrypoint, /webserver-secrets\.key/u);
  assert.match(entrypoint, /chmod 0600 "\$secrets_tmp"\/\*\.key/u);
  assert.match(entrypoint, /mv "\$secrets_tmp" "\$secrets_root"/u);
});

test('container entrypoint does not bootstrap sdkwork-webserver secrets', () => {
  const gatewayEntrypoint = readFileSync(
    path.join(appRoot, 'bin', 'container', 'entrypoint'),
    'utf8',
  );
  const dockerfile = readFileSync(path.join(appRoot, 'Dockerfile'), 'utf8');
  const envExample = readFileSync(path.join(appRoot, 'docker', '.env.example'), 'utf8');
  assert.doesNotMatch(gatewayEntrypoint, /load_webserver_secret/u);
  assert.doesNotMatch(gatewayEntrypoint, /SDKWORK_WEBSERVER_/u);
  // The 0.1.18 lifecycle-discovery wave deliberately exports
  // SDKWORK_WEBSERVER_APP_ROOT (the packaged module discovery key) so the
  // gateway can resolve the sdkwork-webserver component root. That is a module
  // root, not secret bootstrap input, so it is the one exempt variable; every
  // other SDKWORK_WEBSERVER_* variable would provision webserver credentials or
  // secrets into this image and stays forbidden.
  assert.doesNotMatch(dockerfile, /SDKWORK_WEBSERVER_(?!APP_ROOT\b)/u);
  assert.doesNotMatch(envExample, /^GATEWAY_WEBSERVER_/mu);
});

test('ubuntu and container share api-gateway config layout; gateway does not own nginx', () => {
  const installer = readFileSync(path.join(appRoot, 'bin', 'packaging', 'install-ubuntu.sh'), 'utf8');
  const compose = readFileSync(path.join(appRoot, 'docker-compose.yml'), 'utf8');
  // The legacy deploy toolkit orchestrator (scripts/deploy/apply.sh) was removed
  // by the bin/ operator-surface consolidation. The "gateway owns no reverse
  // proxy" contract now lives on the surviving deploy channel: the bundle
  // entrypoint and the host-provisioning contract doc (DOCKER_SPEC.md §1).
  const deployReadme = readFileSync(path.join(appRoot, 'bin', 'host', 'README.md'), 'utf8');
  const bundleDeploy = readFileSync(
    path.join(appRoot, 'bin', 'docker-bundle-deploy.sh'),
    'utf8',
  );
  const ports = ENVIRONMENT_HOST_PORTS;

  assert.match(installer, /config_root=\$destdir\/etc\/sdkwork\/api-gateway/u);
  assert.match(installer, /config_target=\$config_root\/config\.toml/u);
  assert.match(installer, /env_target=\$config_root\/api-gateway\.env/u);
  assert.match(compose, /\/etc\/sdkwork\/api-gateway\/config\.toml/u);
  assert.match(compose, /SDKWORK_CLOUDROUTER_REDIS_PASSWORD: \$\{GATEWAY_CLOUDROUTER_REDIS_PASSWORD:-\}/u);
  assert.match(deployReadme, /owns the public\s+>?\s*reverse proxy edge/u);
  assert.doesNotMatch(bundleDeploy, /nginx/u);
  assert.ok(
    !existsSync(path.join(appRoot, 'scripts', 'deploy', 'generate-nginx-conf.sh')),
    'the gateway must not ship an nginx site-mapping generator',
  );

  for (const environment of environments) {
    const example = parseDotEnv(
      readFileSync(path.join(appRoot, 'docker', 'env', `${environment}.env.example`), 'utf8'),
    );
    assert.equal(example.GATEWAY_HOST_PORT, String(ports[environment]));
    assert.equal(example.GATEWAY_CLOUDROUTER_REDIS_PASSWORD, '');
    assert.equal(example.GATEWAY_CLOUDROUTER_REDIS_HOST, 'host.docker.internal');
    assert.equal(example.GATEWAY_POSTGRES_HOST, 'host.docker.internal');
  }
});

test('application manifest declares explicit package build targets', () => {
  const manifest = JSON.parse(readFileSync(path.join(appRoot, 'agent.app.config.json')));
  const targets = manifest.devApp.build.targets;
  assert.deepEqual(targets.map((target) => target.packageId), [
    'linux-x64-standalone-server-tar-gz',
    'linux-x64-cloud-server-tar-gz',
  ]);
  assert.ok(targets.every((target) => target.outputs.length === 1));
  assert.deepEqual(manifest.security, {
    checksumRequired: true,
    signatureRequired: true,
    sbomRequired: true,
  });

  const workflow = JSON.parse(readFileSync(path.join(appRoot, 'agent.workflow.json')));
  // GitHub artifact attestations are unavailable for user-owned private
  // repositories ("Feature not available for user-owned private
  // repositories"), so the framework attestation step is disabled and release
  // provenance is carried by the SLSA statement, the detached signature, and
  // the CycloneDX SBOM that the sign/sbom lifecycle produce.
  assert.deepEqual(workflow.security, {
    artifactAttestations: false,
    sbomRequired: true,
    signingRequired: true,
  });
  assert.ok(workflow.lifecycle.sign.some((step) => /release-evidence\.mjs sign/u.test(step.run)));
  assert.ok(workflow.lifecycle.sbom.some((step) => /release-evidence\.mjs sbom/u.test(step.run)));
  assert.ok(workflow.targets.every((target) => typeof target.artifactPath === 'string'));
});

test('packaged binary help and version bypass runtime initialization', () => {
  const listenerMain = readFileSync(
    path.join(
      appRoot,
      'crates',
      'sdkwork-api-cloud-gateway',
      'src',
      'listener_main.rs',
    ),
    'utf8',
  );
  assert.match(listenerMain, /ProcessMode::Help\s*=>\s*\{[\s\S]*return Ok\(\(\)\)/u);
  assert.match(listenerMain, /ProcessMode::Version\s*=>\s*\{[\s\S]*return Ok\(\(\)\)/u);
  assert.ok(
    listenerMain.indexOf('match &process_mode')
      < listenerMain.indexOf('install_process_crypto_provider()?'),
    'help/version dispatch must happen before process runtime initialization',
  );
});

test('Ubuntu installer uses canonical runtime paths and preserves operator config', () => {
  const installer = readFileSync(path.join(appRoot, 'bin', 'packaging', 'install-ubuntu.sh'), 'utf8');
  const moduleSh = readFileSync(path.join(appRoot, 'bin', 'lib', 'module.sh'), 'utf8');
  const gatewayUnit = readFileSync(
    path.join(appRoot, 'deployments', 'systemd', 'sdkwork-api-gateway.service'),
    'utf8',
  );
  const knowledgebaseUnit = readFileSync(
    path.join(appRoot, 'deployments', 'systemd', 'sdkwork-knowledgebase-rpc.service'),
    'utf8',
  );
  assert.match(installer, /\/opt\/sdkwork\/api-gateway/u);
  assert.match(installer, /\/etc\/sdkwork\/api-gateway/u);
  assert.match(installer, /\/var\/lib\/sdkwork\/api-gateway/u);
  assert.match(installer, /config\.toml/u);
  assert.match(installer, /api-gateway\.env/u);
  assert.match(installer, /if \[ ! -e "\$config_target" \]/u);
  assert.match(installer, /--destdir/u);
  assert.match(installer, /--seed-on-start/u);
  assert.match(installer, /SDKWORK_API_CLOUD_GATEWAY_SEED_ON_START=\$seed_on_start/u);
  assert.match(installer, /SDKWORK_API_CLOUD_GATEWAY_SEED_ON_START:-false/u);
  assert.match(installer, /set_env SDKWORK_API_CLOUD_GATEWAY_SEED_ON_START "true"/u);
  assert.match(moduleSh, /--seed-on-start/u);
  assert.match(installer, /SDKWORK_IM_PRINCIPAL_DIRECTORY=postgres/u);
  assert.match(installer, /sdkwork-intelligence-knowledgebase-rpc-bin/u);
  assert.match(installer, /SDKWORK_DATABASE_URL_FILE=\/etc\/sdkwork\/database\/database\.url\.secret/u);
  assert.match(installer, /knowledgebase-rpc-entrypoint.*--provision-only/u);
  assert.match(installer, /"\$binary_source" --version >\/dev\/null/u);
  assert.match(gatewayUnit, /EnvironmentFile=\/etc\/sdkwork\/api-gateway\/api-gateway\.env/u);
  // Wants, not Requires: the sidecar can fail on a fresh host until the
  // gateway schema bootstrap creates the drive tables it validates.
  assert.match(gatewayUnit, /Wants=sdkwork-knowledgebase-rpc\.service/u);
  assert.doesNotMatch(gatewayUnit, /Requires=sdkwork-knowledgebase-rpc\.service/u);
  assert.match(knowledgebaseUnit, /ExecStart=.*knowledgebase-rpc-entrypoint/u);
});

test('database lifecycle is explicit and delegated to owner assemblies', () => {
  const compose = readFileSync(path.join(appRoot, 'docker-compose.yml'), 'utf8');
  const entrypoint = readFileSync(path.join(appRoot, 'bin', 'container', 'entrypoint'), 'utf8');
  const systemd = readFileSync(
    path.join(appRoot, 'deployments', 'systemd', 'sdkwork-api-gateway.service'),
    'utf8',
  );
  const gatewayCargo = readFileSync(
    path.join(appRoot, 'crates', 'sdkwork-api-cloud-gateway', 'Cargo.toml'),
    'utf8',
  );
  const bootstrap = readFileSync(
    path.join(
      appRoot,
      'crates',
      'sdkwork-api-cloud-gateway',
      'src',
      'embedded_database_bootstrap.rs',
    ),
    'utf8',
  );

  assert.match(compose, /SDKWORK_API_CLOUD_GATEWAY_MIGRATE_ON_START:/u);
  assert.match(
    compose,
    /SDKWORK_API_CLOUD_GATEWAY_SEED_ON_START: \$\{SDKWORK_API_CLOUD_GATEWAY_SEED_ON_START:-false\}/u,
  );
  assert.match(compose, /SDKWORK_DATABASE_AUTO_MIGRATE:-false/u);
  assert.match(compose, /SDKWORK_DATABASE_PROVISION:/u);
  assert.match(compose, /SDKWORK_KNOWLEDGEBASE_RPC_WAIT_HOST/u);
  assert.doesNotMatch(
    compose,
    /knowledgebase-rpc:\s*\n\s+condition: service_healthy/u,
    'gateway startup must not deadlock on the sidecar that needs gateway-created tables',
  );
  assert.match(entrypoint, /SDKWORK_KNOWLEDGEBASE_RPC_WAIT_HOST/u);
  assert.match(entrypoint, /sdkwork-api-cloud-gateway --provision-databases/u);
  assert.match(entrypoint, /sdkwork-api-cloud-gateway --bootstrap-databases/u);
  assert.match(entrypoint, /sdkwork-api-cloud-gateway --migrate-databases/u);
  assert.match(entrypoint, /sdkwork-api-cloud-gateway --seed-databases/u);
  assert.match(entrypoint, /SDKWORK_API_CLOUD_GATEWAY_SEED_ON_START:-false/u);
  assert.match(systemd, /ExecStartPre=.* --provision-databases/u);
  assert.match(systemd, /ExecStartPre=.* --bootstrap-databases/u);
  assert.match(systemd, /ExecStartPre=.* --migrate-databases/u);
  assert.match(systemd, /--seed-databases/u);
  assert.match(systemd, /SDKWORK_API_CLOUD_GATEWAY_SEED_ON_START:-false/u);
  assert.ok(
    entrypoint.indexOf('sdkwork-api-cloud-gateway --provision-databases')
      < entrypoint.indexOf('sdkwork-api-cloud-gateway --bootstrap-databases'),
    'container workspace provisioning must run before module schema bootstrap',
  );
  assert.ok(
    entrypoint.indexOf('sdkwork-api-cloud-gateway --bootstrap-databases')
      < entrypoint.indexOf('sdkwork-api-cloud-gateway --migrate-databases'),
    'container module schema bootstrap must run before owner assembly migration',
  );
  assert.ok(
    systemd.indexOf('--provision-databases') < systemd.indexOf('--bootstrap-databases'),
    'systemd workspace provisioning must run before module schema bootstrap',
  );
  assert.ok(
    systemd.indexOf('--bootstrap-databases') < systemd.indexOf('--migrate-databases'),
    'systemd module schema bootstrap must run before owner assembly migration',
  );
  assert.ok(
    entrypoint.indexOf('--migrate-databases') < entrypoint.indexOf('--seed-databases'),
    'container seed phase must run after schema migration',
  );
  assert.ok(
    systemd.indexOf('--migrate-databases') < systemd.indexOf('--seed-databases'),
    'systemd seed phase must run after schema migration',
  );
  assert.doesNotMatch(gatewayCargo, /database-host/u);
  assert.doesNotMatch(bootstrap, /_database_host::/u);
  assert.match(
    bootstrap,
    /bootstrap_embedded_dependency_contributions\(/u,
    'installer lifecycle must use the same owner assembly integration point as runtime',
  );
});

test('single-node containers provision the Payment key in the canonical secret mount', () => {
  const compose = readFileSync(path.join(appRoot, 'docker-compose.yml'), 'utf8');
  const entrypoint = readFileSync(path.join(appRoot, 'bin', 'container', 'entrypoint'), 'utf8');

  assert.match(
    compose,
    /SDKWORK_PAYMENT_CREDENTIAL_MASTER_KEY_FILE: \/run\/secrets\/sdkwork\/api-gateway\//u,
  );
  assert.match(compose, /gateway-secrets:\/run\/secrets\/sdkwork\/api-gateway/u);
  assert.match(compose, /GATEWAY_PROVISION_PAYMENT_CREDENTIAL_KEY:-true/u);
  assert.match(
    compose,
    /SDKWORK_IM_PRINCIPAL_DIRECTORY: \$\{GATEWAY_IM_PRINCIPAL_DIRECTORY:-postgres\}/u,
  );
  assert.match(entrypoint, /SDKWORK_API_CLOUD_GATEWAY_PROVISION_PAYMENT_CREDENTIAL_KEY/u);
  assert.match(entrypoint, /\/run\/secrets\/sdkwork\/api-gateway\/\*/u);
  assert.match(entrypoint, /umask 077/u);
  assert.match(entrypoint, /dd if=\/dev\/urandom bs=32 count=1/u);
  assert.match(entrypoint, /set -C/u);
});

test('single-node containers provision the Deployments certificate master key', () => {
  const compose = readFileSync(path.join(appRoot, 'docker-compose.yml'), 'utf8');
  const bundleCompose = readFileSync(path.join(appRoot, 'docker-compose.bundle.yml'), 'utf8');
  const entrypoint = readFileSync(path.join(appRoot, 'bin', 'container', 'entrypoint'), 'utf8');

  for (const [name, contents] of [
    ['docker-compose.yml', compose],
    ['docker-compose.bundle.yml', bundleCompose],
  ]) {
    assert.match(
      contents,
      /SDKWORK_DEPLOY_CERTIFICATE_MASTER_KEY_FILE: \/run\/secrets\/sdkwork\/api-gateway\//u,
      `${name} must mount the certificate master key from the canonical secret volume`,
    );
    assert.match(
      contents,
      /SDKWORK_API_CLOUD_GATEWAY_PROVISION_CERTIFICATE_MASTER_KEY:/u,
      `${name} must expose the provisioning switch`,
    );
    assert.match(
      contents,
      /SDKWORK_DEPLOY_ENVIRONMENT: \$\{GATEWAY_DEPLOY_ENVIRONMENT/u,
      `${name} must expose the Deployments module environment as an explicit opt-in`,
    );
  }
  assert.match(entrypoint, /SDKWORK_API_CLOUD_GATEWAY_PROVISION_CERTIFICATE_MASTER_KEY/u);
  assert.match(entrypoint, /provision_certificate_master_key/u);
});

test('containers provision the anonymous cashier token secret like the Payment key', () => {
  const entrypoint = readFileSync(path.join(appRoot, 'bin', 'container', 'entrypoint'), 'utf8');
  const repoCompose = readFileSync(path.join(appRoot, 'docker-compose.yml'), 'utf8');
  const bundleCompose = readFileSync(path.join(appRoot, 'docker-compose.bundle.yml'), 'utf8');
  const installer = readFileSync(
    path.join(appRoot, 'bin', 'packaging', 'install-ubuntu.sh'),
    'utf8',
  );
  const devEnv = readFileSync(
    path.join(appRoot, 'scripts', 'dev', 'sdkwork-api-cloud-gateway-dev-env.mjs'),
    'utf8',
  );

  for (const compose of [repoCompose, bundleCompose]) {
    // The payment center stores the cashier signing keys encrypted in the
    // payment database; this deployment value is only the key-encryption key
    // (KEK) that wraps them. An explicit operator value must win over the
    // durable provisioned KEK.
    assert.match(
      compose,
      /SDKWORK_COMMERCE_CASHIER_TOKEN_SECRET: \$\{GATEWAY_COMMERCE_CASHIER_TOKEN_SECRET:-\}/u,
    );
    assert.match(
      compose,
      /SDKWORK_COMMERCE_CASHIER_TOKEN_SECRET_FILE: \/run\/secrets\/sdkwork\/api-gateway\/commerce-cashier-token\.secret/u,
    );
    // Rotation overlap: retired KEKs keep opening already-sealed secrets.
    assert.match(
      compose,
      /SDKWORK_COMMERCE_CASHIER_TOKEN_SECRET_RETIRED: \$\{GATEWAY_COMMERCE_CASHIER_TOKEN_SECRET_RETIRED:-\}/u,
    );
    assert.match(
      compose,
      /GATEWAY_PROVISION_COMMERCE_CASHIER_TOKEN_SECRET:-true/u,
    );
  }

  assert.match(
    entrypoint,
    /SDKWORK_API_CLOUD_GATEWAY_PROVISION_COMMERCE_CASHIER_TOKEN_SECRET/u,
  );
  assert.match(entrypoint, /openssl rand -hex 32 > "\$secret_file"/u);
  // A configured secret must never be rotated by a restart, but a configured
  // value that disagrees with the durable KEK must be reported: replacing the
  // KEK leaves every sealed signing secret unopenable, which silently downgrades
  // the anonymous cashier and surfaces only as a payment-center error.
  assert.match(
    entrypoint,
    /if \[ -n "\$\{SDKWORK_COMMERCE_CASHIER_TOKEN_SECRET:-\}" \]; then\n\s+warn_configured_cashier_token_secret_divergence\n\s+return 0\n\s+fi/u,
  );
  assert.match(
    entrypoint,
    /warn_configured_cashier_token_secret_divergence\(\) \{/u,
  );
  assert.match(
    entrypoint,
    /if \[ "\$cashier_durable_secret" = "\$SDKWORK_COMMERCE_CASHIER_TOKEN_SECRET" \]; then/u,
  );
  assert.match(
    entrypoint,
    /SDKWORK_COMMERCE_CASHIER_TOKEN_SECRET=\$\(tr -d '\\r\\n' < "\$secret_file"\)/u,
  );

  // Host-native installs persist a durable generated value in the systemd
  // EnvironmentFile instead of relying on container volume provisioning.
  assert.match(
    installer,
    /set_env SDKWORK_COMMERCE_CASHIER_TOKEN_SECRET "\$cashier_token_secret" "\$env_target"/u,
  );

  // `pnpm dev` must default a development-only secret; otherwise the cashier
  // link exchange fails closed with the indistinguishable 404.
  assert.match(devEnv, /SDKWORK_COMMERCE_CASHIER_TOKEN_SECRET:/u);
  assert.match(devEnv, /development-only-commerce-cashier-token-secret/u);

  // The bundle's per-environment env templates are the operator's live
  // configuration source (deploy.sh passes env/<environment>.env as the compose
  // env file), so they must expose the same provisioning switch and explicit
  // secret override as `docker/.env.example`; otherwise a multi-replica
  // operator cannot pin one shared secret through the canonical env file.
  for (const environment of environments) {
    const template = parseDotEnv(
      readFileSync(path.join(appRoot, 'docker', 'env', `${environment}.env.example`), 'utf8'),
    );
    assert.equal(template.GATEWAY_COMMERCE_CASHIER_TOKEN_SECRET, '');
    assert.equal(template.GATEWAY_PROVISION_COMMERCE_CASHIER_TOKEN_SECRET, 'true');
  }
});

test('deployment env templates are valid UTF-8', () => {
  // A lossy Windows round-trip once replaced the em dashes in the production
  // environment template with invalid bytes, leaving a tracked file that strict
  // decoders reject. The templates ship to operators, so keep them decodable.
  const decoder = new TextDecoder('utf-8', { fatal: true });
  const templates = [
    path.join(appRoot, 'docker', '.env.example'),
    ...environments.map((environment) =>
      path.join(appRoot, 'docker', 'env', `${environment}.env.example`)),
  ];
  for (const template of templates) {
    assert.doesNotThrow(() => decoder.decode(readFileSync(template)), template);
  }
});

test('production-like embedded PostgreSQL enables transport encryption', () => {
  const compose = readFileSync(path.join(appRoot, 'docker-compose.yml'), 'utf8');
  const embedded = readFileSync(path.join(appRoot, 'docker-compose.embedded.yml'), 'utf8');
  const postgresEntrypoint = readFileSync(
    path.join(appRoot, 'bin', 'container', 'postgres', 'entrypoint.sh'),
    'utf8',
  );

  assert.match(compose, /ssl=on/u);
  assert.match(compose, /ssl_cert_file=\/var\/lib\/postgresql\/server\.crt/u);
  assert.match(compose, /bin\/container\/postgres\/entrypoint\.sh:/u);
  assert.match(compose, /profiles: \["embedded"\]/u);
  assert.match(
    embedded,
    /POSTGRES_CA_FILE: \/run\/sdkwork\/postgres-tls\/server\.crt/u,
  );
  // The merged trust bundle must live OFF the ro postgres-ca-bundle.crt bind
  // mount target: the entrypoint writes <trust>.tmp.$$ beside it and mv would
  // fail on a read-only mount (startup crash loop).
  assert.match(
    embedded,
    /SSL_CERT_FILE: \/run\/sdkwork\/api-gateway\/postgres-ca-bundle\.merged\.crt/u,
  );
  assert.match(embedded, /postgres-tls:\/run\/sdkwork\/postgres-tls:ro/u);
  assert.match(postgresEntrypoint, /openssl req -new -x509 -nodes/u);
  assert.match(postgresEntrypoint, /chmod 0600 "\$private_key_tmp"/u);
  assert.match(postgresEntrypoint, /umask "\$original_umask"/u);
  assert.match(postgresEntrypoint, /cp "\$certificate" "\$shared_certificate_tmp"/u);
  const gatewayEntrypoint = readFileSync(path.join(appRoot, 'bin', 'container', 'entrypoint'), 'utf8');
  assert.match(
    gatewayEntrypoint,
    /cat "\$system_trust_bundle" "\$ca_file" > "\$trust_bundle_tmp"/u,
  );
  for (const environment of ['staging', 'production']) {
    const env = parseDotEnv(
      readFileSync(path.join(appRoot, 'docker', 'env', `${environment}.env.example`), 'utf8'),
    );
    assert.equal(env.GATEWAY_POSTGRES_SSL_MODE, 'require');
  }
});

test('server install manifest declares its self-referential checksum exclusions', () => {
  const packager = readFileSync(path.join(appRoot, 'scripts', 'package-server.mjs'), 'utf8');
  assert.match(
    packager,
    /contentManifestExclusions:\s*\[\s*'install-manifest\.json',\s*'checksums\.sha256'/u,
  );
});

test('bundle compose mounts the PostgreSQL CA trust bundle like the repo layout', () => {
  const bundle = readFileSync(path.join(appRoot, 'docker-compose.bundle.yml'), 'utf8');
  const repo = readFileSync(path.join(appRoot, 'docker-compose.yml'), 'utf8');
  // The bundle distribution must provide the same external-TLS trust anchor as
  // docker-compose.yml: GATEWAY_POSTGRES_SSL_CERT_FILE points at the mounted
  // bundle path, so dropping the mount silently breaks sslmode=require pools.
  // The default mount source is /dev/null in BOTH layouts: an absent host
  // source would make docker create a stray directory, and a real default file
  // mount collides with the entrypoint's merged trust-bundle write target.
  for (const compose of [bundle, repo]) {
    assert.match(
      compose,
      /SSL_CERT_FILE: \$\{GATEWAY_POSTGRES_SSL_CERT_FILE:-\/etc\/ssl\/certs\/ca-certificates\.crt\}/u,
    );
    assert.match(
      compose,
      /\$\{GATEWAY_POSTGRES_CA_FILE_MOUNT:-\/dev\/null\}:\/run\/sdkwork\/api-gateway\/postgres-ca-bundle\.crt:ro/u,
    );
  }
});

test('install bundle supports external (default) and embedded dependency modes', () => {
  // The environment-neutral bundle template ships no database services:
  // external PostgreSQL + Redis is the only posture of the base file.
  const bundle = readFileSync(path.join(appRoot, 'docker-compose.bundle.yml'), 'utf8');
  assert.doesNotMatch(bundle, /pgvector/u);
  assert.doesNotMatch(bundle, /redis:8-alpine/u);
  assert.match(bundle, /GATEWAY_POSTGRES_HOST:-host\.docker\.internal/u);

  // The embedded override adds the built-in PostgreSQL (pgvector, TLS) and
  // Redis pair to the per-environment deps project and repoints the gateway
  // and knowledgebase-rpc at them; instance projects never start their own
  // database copies (profiles: ["deps"]).
  const embedded = readFileSync(
    path.join(appRoot, 'docker-compose.bundle.embedded.yml'),
    'utf8',
  );
  assert.match(embedded, /pgvector\/pgvector:pg18/u);
  assert.match(embedded, /redis:8-alpine/u);
  assert.match(embedded, /ssl=on/u);
  // The embedded default connection string must honor GATEWAY_POSTGRES_SSL_MODE
  // (P0-12 production fail-closed requires sslmode=require/verify-full pools);
  // the literal "disable" default keeps dev/test/demo postures unchanged.
  assert.match(embedded, /sslmode=\$\{GATEWAY_POSTGRES_SSL_MODE:-disable\}/u);
  assert.match(embedded, /profiles: \["deps"\]/u);
  assert.match(embedded, /SDKWORK_DATABASE_HOST: postgres/u);
  assert.match(embedded, /SDKWORK_CLOUDROUTER_REDIS_HOST: redis/u);
  assert.match(embedded, /SDKWORK_RTC_STATE_REDIS_URL: redis:\/\/redis:6379\/1/u);
  assert.match(embedded, /postgres-tls:\/run\/sdkwork\/postgres-tls:ro/u);
  assert.match(embedded, /POSTGRES_ASSETS_DIR:\?required/u);
  assert.match(
    embedded,
    /name: sdkwork-api-cloud-gateway-\$\{GATEWAY_ENVIRONMENT:\?required\}-postgres-data/u,
  );
  // Embedded PostgreSQL must not inherit Docker's 64 MB default /dev/shm.
  // Parallel query workers map their tuple exchanges onto /dev/shm; a single
  // admin dashboard overview peaks near 32 MB, so the default mount produced
  // "could not resize shared memory segment ...: No space left on device" and
  // answered 500 on /backend/v3/api/system/{dashboard,analytics}/admin/overview.
  // Both postures carry the same escape hatch so an operator can raise it.
  assert.match(embedded, /shm_size: \$\{PG_SHM_SIZE:-1gb\}/u);
  // The repository standalone composition starts the same pgvector service
  // under `--profile embedded`; it must stay in step with the bundle override.
  const repoCompose = readFileSync(path.join(appRoot, 'docker-compose.yml'), 'utf8');
  assert.match(repoCompose, /shm_size: \$\{PG_SHM_SIZE:-1gb\}/u);

  // deploy.sh: external is the default; --embedded is the explicit opt-in and
  // GATEWAY_DEPS_MODE=embedded in the env file is equivalent.
  const deploy = readFileSync(path.join(appRoot, 'bin', 'docker-bundle-deploy.sh'), 'utf8');
  assert.match(deploy, /DEPS_MODE="\$\{DEPS_MODE_FLAG:-\$\(env_key GATEWAY_DEPS_MODE\)\}"/u);
  assert.match(deploy, /DEPS_MODE="\$\{DEPS_MODE:-external\}"/u);
  assert.match(deploy, /--embedded\)\s+DEPS_MODE_FLAG="embedded"/u);
  assert.match(deploy, /docker-compose\.bundle\.embedded\.yml/u);
  assert.match(deploy, /POSTGRES_ASSETS_DIR/u);
  assert.match(deploy, /postgres-data redis-data postgres-tls/u);
  assert.match(deploy, /SDKWORK_DEPLOY_APPLICATION_ID/u);
  assert.match(deploy, /SDKWORK_DEPLOY_APPLICATION_UUID/u);

  // The packager ships prepare-envs.sh alongside deploy.sh: it recreates the
  // per-environment env files with distinct snowflake node ids for co-located
  // fleets (docker-install guide §6).
  const bundlePackager = readFileSync(
    path.join(appRoot, 'scripts', 'docker', 'package-install-bundle.mjs'),
    'utf8',
  );
  assert.match(bundlePackager, /prepare-envs\.sh/u);
  const iamAccountAdapter = readFileSync(
    path.join(appRoot, 'scripts', 'docker', 'ops', 'iam-account'),
    'utf8',
  );
  assert.match(iamAccountAdapter, /BUNDLE_ROOT=.*BASH_SOURCE/u);
  assert.match(iamAccountAdapter, /Server-only deployment adapter/u);
  assert.match(iamAccountAdapter, /GATEWAY_HOST_PORT/u);
  assert.match(iamAccountAdapter, /GATEWAY_POSTGRES_DB/u);
  assert.match(iamAccountAdapter, /ops\/iam-account\.mjs/u);
  assert.match(iamAccountAdapter, /SDKWORK_DEPLOY_APPLICATION_ID/u);
  assert.match(iamAccountAdapter, /list-account-types/u);
  assert.match(iamAccountAdapter, /ENVIRONMENT="production"/u);
  assert.doesNotMatch(iamAccountAdapter, /\b(?:nc|socat|http\.createServer|listen)\b/u);
  const accessTokenAdapter = readFileSync(
    path.join(appRoot, 'scripts', 'docker', 'ops', 'app-access-token'),
    'utf8',
  );
  assert.match(accessTokenAdapter, /BUNDLE_ROOT=.*BASH_SOURCE/u);
  assert.match(accessTokenAdapter, /ops\/app-access-token\.mjs/u);
  assert.match(accessTokenAdapter, /SDKWORK_DEPLOY_APPLICATION_ID/u);
  assert.doesNotMatch(accessTokenAdapter, /\b(?:nc|socat|http\.createServer|listen)\b/u);
  assert.match(bundlePackager, /sdkwork-iam/u);
  assert.match(bundlePackager, /tools.*account-operations.*iam-account/u);
  assert.match(bundlePackager, /scripts.*docker.*ops.*iam-account/u);
  assert.match(bundlePackager, /account-types\.json/u);
  assert.match(bundlePackager, /app-access-token\.mjs/u);

  // The shell packaging wrapper must drive the real chain (server package →
  // container image → registry tag → bundle) so operators never need pnpm.
  const buildWrapper = readFileSync(
    path.join(appRoot, 'bin', 'packaging', 'build-install-bundle.sh'),
    'utf8',
  );
  assert.match(buildWrapper, /package-server\.mjs/u);
  assert.match(buildWrapper, /build-api-cloud-gateway-container\.mjs/u);
  assert.match(buildWrapper, /package-install-bundle\.mjs/u);
  assert.match(buildWrapper, /currentVersion/u);
  const prepareEnvs = readFileSync(
    path.join(appRoot, 'bin', 'docker-bundle-prepare-envs.sh'),
    'utf8',
  );
  assert.match(prepareEnvs, /GATEWAY_IM_ID_NODE_ID/u);
  assert.match(prepareEnvs, /--dev-secrets-for-production/u);

  // release.sh: the release lifecycle wrapper (deploy with health gate +
  // automatic rollback + version ledger). The packager must ship it alongside
  // deploy.sh, and the script must keep its five subcommands and the
  // ledger/rollback invariants (docs/guides/operator/RELEASE_LIFECYCLE.md).
  const releaseScript = readFileSync(
    path.join(appRoot, 'bin', 'docker-bundle-release.sh'),
    'utf8',
  );
  assert.match(bundlePackager, /release\.sh/u);
  for (const lifecycleAction of ['deploy', 'rollback', 'status', 'history', 'verify', 'versions']) {
    assert.match(releaseScript, new RegExp(`\\b${lifecycleAction}\\b`), lifecycleAction);
  }
  assert.match(releaseScript, /probe_fleet/u);
  assert.match(releaseScript, /ledger\.jsonl/u);
  assert.match(releaseScript, /current\.json/u);
  assert.match(releaseScript, /action_rollback_core/u);
  assert.match(releaseScript, /--no-auto-rollback/u);
  // Release-lifecycle hardening: per-environment lock for mutating actions,
  // JSON-escaped ledger fields, bundle sha256 integrity check before docker
  // load, and image-ID-level drift detection.
  assert.match(releaseScript, /acquire_release_lock/u);
  assert.match(releaseScript, /json_escape/u);
  assert.match(releaseScript, /image\.sha256/u);
  assert.match(releaseScript, /FORWARD-ONLY/u);

  // The bin/ family is the only operator surface (MODULE_BIN_SPEC.md). OEM
  // modules override install-bundle resolution to select the exact
  // (domain, version) directory rather than newest-by-mtime, and must drive
  // the canonical container build with the full registry reference; the
  // legacy
  // direct-entrypoint wrappers (pnpm release:*/deploy:apply:standalone:docker*,
  // scripts/docker/remote-deploy.sh) are removed — operators go through
  // bin/docker-deploy.sh. The bundle executors are authored flat in bin/
  // (§2.2); there is no source-tree bundle.
  const moduleWiring = readFileSync(path.join(appRoot, 'bin', 'lib', 'module.sh'), 'utf8');
  assert.match(moduleWiring, /sdkwork_module_install_bundle_dir/u);
  assert.match(moduleWiring, /\$\{base\}\/\$\{domain\}\/sdkwork-api-cloud-gateway-\$\{domain\}-\$\{tag\}\.bundle/u);
  assert.doesNotMatch(moduleWiring, /scripts\/docker\/bundle/u);
  assert.match(
    moduleWiring,
    /(?:build:container|scripts\/build-api-cloud-gateway-container\.mjs)(?:[\s\S]{0,200})--tag "\$\{ref\}"/u,
  );
  assert.match(moduleWiring, /sdkwork_module_health_port/u);
  assert.match(moduleWiring, /sdkwork_module_backup_profile/u);
  assert.match(moduleWiring, /printf 'installer-package'/u);
  assert.match(moduleWiring, /sdkwork_release_container/u);
  const oneCommandRelease = readFileSync(path.join(appRoot, 'bin', 'docker-release.sh'), 'utf8');
  assert.match(oneCommandRelease, /SDKWORK_ENTRY="docker-release"/u);
  for (const envPort of ['3910', '3911', '3912', '3913', '3914']) {
    assert.match(moduleWiring, new RegExp(envPort, 'u'));
  }
  const pkgScripts = JSON.parse(readFileSync(path.join(appRoot, 'package.json'), 'utf8')).scripts;
  for (const removed of [
    'release:deploy:standalone:docker',
    'release:rollback:standalone:docker',
    'release:status:standalone:docker',
    'release:history:standalone:docker',
    'release:verify:standalone:docker',
    'deploy:apply:standalone:docker',
    'deploy:apply:standalone:docker:remote',
    'deploy:apply:standalone',
    'deploy:apply:cloud',
    'install:wsl',
    'deploy:apply',
    'deploy:apply:wsl',
  ]) {
    assert.equal(pkgScripts[removed], undefined, `${removed} must stay removed (bin/ is the only channel)`);
  }

  // The packager ships the override plus the embedded postgres assets.
  const packager = readFileSync(path.join(appRoot, 'scripts', 'docker', 'package-install-bundle.mjs'), 'utf8');
  assert.match(packager, /docker-compose\.bundle\.embedded\.yml/u);
  assert.match(packager, /postgres/, 'packager must ship the embedded postgres assets');
  assert.match(packager, /dependencyModes: \['external', 'embedded'\]/u);
  assert.match(
    packager,
    /recorded\?\.imageTag !== tag/u,
    'immutable bundle reuse must compare the recorded short tag with the requested tag',
  );
});

test('compose passes the cloudrouter web environment through to the container', () => {
  const repo = readFileSync(path.join(appRoot, 'docker-compose.yml'), 'utf8');
  const bundle = readFileSync(path.join(appRoot, 'docker-compose.bundle.yml'), 'utf8');
  const expected = /SDKWORK_CLOUDROUTER_ROUTER_ENVIRONMENT: \$\{GATEWAY_CLOUDROUTER_ROUTER_ENVIRONMENT:-\}/u;
  assert.match(repo, expected);
  assert.match(bundle, expected);
  // Every tracked env example declares its router environment explicitly:
  // unset or unknown values fail closed to the production posture inside
  // cloudrouter's web_security parse_environment. Operator-local `.env` files
  // are gitignored (`.gitignore` keeps only `*.env.example`), so they are
  // validated only when this machine actually has one.
  const envDir = path.join(appRoot, 'docker', 'env');
  for (const name of ['development', 'test', 'staging', 'demo', 'production']) {
    const candidates = [`${name}.env.example`];
    if (existsSync(path.join(envDir, `${name}.env`))) {
      candidates.push(`${name}.env`);
    }
    for (const file of candidates) {
      const contents = readFileSync(path.join(envDir, file), 'utf8');
      assert.match(
        contents,
        new RegExp(`^GATEWAY_CLOUDROUTER_ROUTER_ENVIRONMENT=${name}$`, 'mu'),
        `${file} must declare GATEWAY_CLOUDROUTER_ROUTER_ENVIRONMENT=${name}`,
      );
    }
  }
});

test('shipped compose files bound container logs (DEPLOYMENT_SPEC §6 runtime hardening)', () => {
  // Normative: every service in every compose file shipped for deployment MUST
  // declare bounded json-file log rotation (reference 50m/3) plus a restart
  // policy and a healthcheck. Overlays (docker-compose.embedded.yml,
  // docker-compose.external.yml) merge into the base file and are covered by
  // it. Override files only need explicit logging for services they ADD;
  // services shared with the base file inherit it through compose merge.
  const shipped = [
    { file: 'docker-compose.yml' },
    { file: 'docker-compose.bundle.yml' },
    {
      file: 'docker-compose.bundle.embedded.yml',
      baseFile: 'docker-compose.bundle.yml',
    },
  ];
  for (const { file, baseFile } of shipped) {
    // merge: true expands YAML `<<` anchors (the bundle composition shares
    // logging through the x-gateway-common anchor).
    const compose = parse(readFileSync(path.join(appRoot, file), 'utf8'), { merge: true });
    const baseServices = baseFile
      ? Object.keys(parse(readFileSync(path.join(appRoot, baseFile), 'utf8'), { merge: true }).services ?? {})
      : [];
    const services = Object.keys(compose.services ?? {});
    assert.ok(services.length > 0, `${file} must declare services`);
    for (const [service, definition] of Object.entries(compose.services)) {
      if (baseServices.includes(service)) {
        continue;
      }
      assert.equal(
        definition.logging?.driver,
        'json-file',
        `${file}/${service} must use the json-file log driver`,
      );
      assert.equal(
        definition.logging?.options?.['max-size'],
        '50m',
        `${file}/${service} must cap log size at 50m`,
      );
      assert.equal(
        definition.logging?.options?.['max-file'],
        '3',
        `${file}/${service} must rotate at most 3 log files`,
      );
      assert.ok(definition.restart, `${file}/${service} must declare a restart policy`);
      assert.ok(definition.healthcheck, `${file}/${service} must declare a healthcheck`);
    }
  }
});

test('deployment environment registry is the single source of truth for packaging and deploy scripts', () => {
  // The legacy shell deploy script (deploy-docker-environment.sh) is removed:
  // bin/docker-deploy.sh is the single deploy channel. The per-environment
  // packager must still derive its environment set from
  // scripts/deployment-environments.mjs instead of re-declaring it.
  assert.equal(
    existsSync(path.join(appRoot, 'scripts', 'deploy-docker-environment.sh')),
    false,
    'deploy-docker-environment.sh must stay removed (bin/ is the single deploy channel)',
  );
  // The shell shim (scripts/package-docker-environments.sh) is removed too: it
  // was a second entry surface onto the same Node implementation, which
  // MODULE_BIN_SPEC.md §1 forbids. `pnpm build:container:environments` is the
  // single entry.
  assert.equal(
    existsSync(path.join(appRoot, 'scripts', 'package-docker-environments.sh')),
    false,
    'package-docker-environments.sh must stay removed (single entry surface, §1)',
  );
  assert.equal(
    JSON.parse(readFileSync(path.join(appRoot, 'package.json'), 'utf8')).scripts[
      'build:container:environments'
    ],
    'node scripts/docker/package-environment-bundles.mjs',
    'the mjs packager must stay the single packaging entry surface',
  );

  const packager = readFileSync(
    path.join(appRoot, 'scripts', 'docker', 'package-environment-bundles.mjs'),
    'utf8',
  );
  assert.match(packager, /from '\.\.\/deployment-environments\.mjs'/u);
  // Deliverable bundles must be built from the committed example templates;
  // requiring the operator's local secret .env would leak secrets into a
  // distributable package (SUPPLY_CHAIN_SECURITY_SPEC).
  assert.match(
    packager,
    /docker', 'env', `\$\{environment\}\.env\.example`/u,
    'the per-environment packager must read the committed .env.example templates',
  );
  assert.doesNotMatch(
    packager,
    /requireRepoFile\(path\.join\('docker', 'env', `\$\{environment\}\.env`\)\)/u,
  );

  const unifiedPackager = readFileSync(
    path.join(appRoot, 'scripts', 'docker', 'package-install-bundle.mjs'),
    'utf8',
  );
  assert.match(
    unifiedPackager,
    /from '\.\.\/deployment-environments\.mjs'/u,
    'the unified bundle packager must import the shared environment registry',
  );
});

test('membership token plan catalog is a startup seed in every environment', () => {
  const membershipRoot = path.join(appRoot, '..', 'sdkwork-membership');
  const manifestPath = path.join(membershipRoot, 'database', 'database.manifest.json');
  const seedPath = path.join(membershipRoot, 'database', 'seeds', 'common', '001_catalog.sql');
  assert.ok(existsSync(manifestPath), `missing membership database manifest: ${manifestPath}`);
  assert.ok(existsSync(seedPath), `missing membership token-plan seed: ${seedPath}`);

  const manifest = readFileSync(manifestPath, 'utf8');
  assert.match(
    manifest,
    /"seedOnBoot"\s*:\s*true/u,
    'membership token plans must seed on startup in release and every other environment',
  );

  const seed = readFileSync(seedPath, 'utf8');
  for (const planId of ['plan-free', 'plan-basic', 'plan-standard', 'plan-premium', 'plan-super']) {
    assert.match(seed, new RegExp(`'${planId}'`, 'u'), `missing token plan ${planId}`);
  }
});

test('standalone gateway resolves generations media dispatch through the registry with a local fallback', () => {
  // Regression: the standalone profile composes CloudRouter in-process and the
  // generations provider adapter cannot derive a media gateway base URL. With no
  // explicit override every provider registry boots empty and every image,
  // video, music, voice and sound-effect create answers 50201.
  for (const file of ['docker-compose.yml', 'docker-compose.bundle.yml']) {
    const compose = readFileSync(path.join(appRoot, file), 'utf8');
    assert.match(
      compose,
      /SDKWORK_GENERATIONS_PLATFORM_API_GATEWAY_HTTP_URL: http:\/\/127\.0\.0\.1:\$\{GATEWAY_CONTAINER_PORT:-3900\}/u,
      `${file} must provide the generations registry fallback origin at the container listener`,
    );
    assert.doesNotMatch(
      compose,
      /SDKWORK_GENERATIONS_MEDIA_GATEWAY_BASE_URL:/u,
      `${file} must not bypass the registry with an explicit media gateway base URL`,
    );
    assert.match(
      compose,
      /SDKWORK_DISCOVERY_HTTP_REGISTRY_LOAD_BALANCER: \$\{GATEWAY_DISCOVERY_LOAD_BALANCER:-round_robin\}/u,
      `${file} must default to round-robin across equal-priority registry replicas`,
    );
  }
  const attach = readFileSync(
    path.join(appRoot, 'docker-compose.bundle.attach-override.yml'),
    'utf8',
  );
  assert.match(
    attach,
    /SDKWORK_GENERATIONS_PLATFORM_API_GATEWAY_HTTP_URL: http:\/\/127\.0\.0\.1:8080/u,
    'the 8080 attach override must keep the generations registry fallback on the overridden listener',
  );
  for (const file of [
    ...environments.map((environment) => path.join(appRoot, 'docker', 'env', `${environment}.env.example`)),
    path.join(appRoot, 'docker', '.env.example'),
  ]) {
    assert.equal(
      parseDotEnv(readFileSync(file, 'utf8')).GATEWAY_DISCOVERY_LOAD_BALANCER,
      'round_robin',
      `${path.relative(appRoot, file)} must default registry load balancing to round_robin`,
    );
  }
  const deploy = readFileSync(path.join(appRoot, 'bin', 'docker-bundle-deploy.sh'), 'utf8');
  assert.match(
    deploy,
    /export GATEWAY_PRIVATE_HTTP_URL="http:\/\/\$\{registry_advertise_ip\}:\$\{GATEWAY_INSTANCE_HOST_PORT\}"/u,
    'the deploy script must register each replica at its published host port when GATEWAY_ADVERTISE_IP is set',
  );
});
