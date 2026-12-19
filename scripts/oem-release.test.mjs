import assert from 'node:assert/strict';
import path from 'node:path';
import test from 'node:test';

import { parseArgs, releaseBundleDirectory } from './oem-release.mjs';

test('OEM release requires an explicit domain and keeps artifacts isolated', () => {
  const options = parseArgs([
    '--environment', 'production',
    '--oem-domain', 'birdcoder.com',
    '--yes',
  ]);
  assert.equal(options.environment, 'production');
  assert.equal(options.oemDomain, 'birdcoder.com');
  assert.equal(
    releaseBundleDirectory({
      oemDomain: options.oemDomain,
      version: '1.2.3',
      outputRoot: '/tmp/releases',
    }),
    path.join(
      '/tmp/releases',
      'birdcoder.com',
      'sdkwork-api-cloud-gateway-birdcoder.com-1.2.3.bundle',
    ),
  );
});

test('OEM release rejects mutable or path-like versions', () => {
  assert.throws(
    () => releaseBundleDirectory({ oemDomain: 'birdcoder.com', version: 'latest' }),
    /invalid immutable release version/u,
  );
  assert.throws(
    () => releaseBundleDirectory({ oemDomain: 'birdcoder.com', version: '../1.2.3' }),
    /invalid immutable release version/u,
  );
});
