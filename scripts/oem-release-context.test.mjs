import assert from 'node:assert/strict';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import {
  OEM_ENVIRONMENTS,
  resolveOemReleaseContext,
  verifyOemArtifactFiles,
  verifyOemBuildContext,
  writeOemArtifactFiles,
} from './oem-release-context.mjs';

const appRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const canonicalProfile = readFileSync(
  path.join(appRoot, 'etc', 'topology', 'standalone.production.env'),
  'utf8',
);
const canonicalDomain = /^SDKWORK_OEM_DOMAIN=(.+)$/mu.exec(canonicalProfile)?.[1]?.trim() ?? '';
const canonicalKey = /^SDKWORK_OEM=(.+)$/mu.exec(canonicalProfile)?.[1]?.trim() ?? '';

test('birdcoder release context carries the complete four-domain OEM family', () => {
  const context = resolveOemReleaseContext({ appRoot, oemDomain: 'birdcoder.com' });
  assert.equal(context.key, 'birdcoder');
  assert.equal(context.domain, 'birdcoder.com');
  assert.equal(context.primaryDomain, 'birdcoder.com');
  assert.match(context.bindingSha256, /^[a-f0-9]{64}$/u);
  assert.deepEqual(context.environments.production.publicHosts, [
    'api.birdcoder.com',
    'api.sdkwork.com',
    'api.birdcoder.cn',
    'api.sdkwork.cn',
  ]);
});

test('OEM release context refuses an unknown or foreign domain', () => {
  assert.throws(
    () => resolveOemReleaseContext({ appRoot, oemDomain: 'unknown.example' }),
    /must resolve to exactly one catalog binding/u,
  );
});

test('OEM build context verification is read-only and succeeds for the selected binding', () => {
  assert.ok(canonicalDomain, 'canonical topology must declare SDKWORK_OEM_DOMAIN');
  assert.doesNotThrow(() => verifyOemBuildContext({ appRoot, oemDomain: canonicalDomain }));
});

test('OEM artifact files round-trip all lifecycle profiles', () => {
  const outDir = mkdtempSync(path.join(tmpdir(), 'sdkwork-oem-release-'));
  try {
    assert.ok(canonicalDomain, 'canonical topology must declare SDKWORK_OEM_DOMAIN');
    const context = resolveOemReleaseContext({ appRoot, oemDomain: canonicalDomain });
    const written = writeOemArtifactFiles({ appRoot, context, outDir });
    assert.equal(written.key, canonicalKey);
    const verified = verifyOemArtifactFiles({ appRoot, outDir, oemDomain: canonicalDomain });
    assert.equal(verified.bindingSha256, context.bindingSha256);
    assert.equal(existsSync(path.join(outDir, 'oem', 'manifest.json')), true);
    for (const environment of OEM_ENVIRONMENTS) {
      const envPath = path.join(outDir, 'oem', `${environment}.env`);
      assert.equal(existsSync(envPath), true);
      const contents = readFileSync(envPath, 'utf8');
      assert.match(contents, new RegExp(`^SDKWORK_OEM=${canonicalKey}$`, 'mu'));
      assert.match(contents, new RegExp(`^SDKWORK_OEM_DOMAIN=${canonicalDomain.replaceAll('.', '\\.')}$`, 'mu'));
      assert.doesNotMatch(contents, /^SDKWORK_OEM_DATABASE_PROFILE_REF=/mu);
    }
  } finally {
    rmSync(outDir, { recursive: true, force: true });
  }
});
