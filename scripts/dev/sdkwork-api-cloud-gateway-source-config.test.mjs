import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import {
  assertCloudPublicProfile,
  assertRemoteCloudDevelopmentProfile,
  resolveGatewaySourceProfile,
} from './sdkwork-api-cloud-gateway-source-config.mjs';

const appRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..');
const canonicalProfile = readFileSync(
  path.join(appRoot, 'etc', 'topology', 'standalone.production.env'),
  'utf8',
);
const selectedOemDomain = /^SDKWORK_OEM_DOMAIN=(.+)$/mu.exec(canonicalProfile)?.[1]?.trim() ?? '';

test('standalone development resolves the tracked PostgreSQL gateway profile', () => {
  const profile = resolveGatewaySourceProfile({
    appRoot,
    deploymentProfile: 'standalone',
    environment: 'development',
  });

  assert.equal(profile.profileId, 'standalone.development');
  assert.equal(profile.env.SDKWORK_DATABASE_ENGINE, 'postgresql');
  assert.equal(profile.runtimeConfig, 'etc/sdkwork-api-cloud-gateway.development.toml');
  assert.ok(profile.runtimeConfigPath.endsWith('sdkwork-api-cloud-gateway.development.toml'));
  assert.ok(!profile.runtimeConfig.includes('.example'));
});

test('cloud development selects only an explicit remote gateway', () => {
  const profile = resolveGatewaySourceProfile({
    appRoot,
    deploymentProfile: 'cloud',
    environment: 'development',
  });

  assert.doesNotThrow(() => assertRemoteCloudDevelopmentProfile(profile));
  assert.equal(profile.runtimeConfig, undefined);
  assert.ok(selectedOemDomain, 'canonical profile must declare SDKWORK_OEM_DOMAIN');
  assert.equal(
    profile.env.SDKWORK_API_CLOUD_GATEWAY_PUBLIC_HTTP_URL,
    `https://api-dev.${selectedOemDomain}`,
  );
});

test('source configuration declares the complete deployment profile matrix', () => {
  for (const deploymentProfile of ['standalone', 'cloud']) {
    for (const environment of ['development', 'test', 'staging', 'demo', 'production']) {
      const profile = resolveGatewaySourceProfile({ appRoot, deploymentProfile, environment });
      assert.equal(profile.profileId, `${deploymentProfile}.${environment}`);
      // Registered public base-domain family (ENVIRONMENT_SPEC §5.1.0.1):
      // api[-<suffix>].<base-domain> for all 17 registered base domains
      // (sdkwork / aidaxuesheng / birdcoder / dtupay / noaper / skubc /
      // zowalk / offer86 / 86offer + .cn variants); production serves the
      // same family including api.aidaxuesheng.com.
      const familySize = 17;
      const expectedSize = familySize;
      assert.equal(profile.environmentConfig.publicHosts.length, expectedSize);
      if (environment === 'production') {
        assert.ok(
          profile.environmentConfig.publicHosts.includes('api.aidaxuesheng.com'),
          'production must serve the api.aidaxuesheng.com campaign host',
        );
      }
      assert.doesNotThrow(() => assertCloudPublicProfile(profile));
    }
  }
});
