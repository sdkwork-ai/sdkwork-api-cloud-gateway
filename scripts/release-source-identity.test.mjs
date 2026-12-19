import assert from 'node:assert/strict';
import test from 'node:test';

import { verifyReleaseSourceIdentity } from './release-source-identity.mjs';

test('release source identity refuses malformed recorded evidence', () => {
  const result = verifyReleaseSourceIdentity({
    appRoot: process.cwd(),
    version: '0.0.0',
    identity: null,
  });
  assert.equal(result.ok, false);
  assert.match(result.reason, /missing or malformed/u);
});

test('release source identity refuses an invalid fingerprint', () => {
  const result = verifyReleaseSourceIdentity({
    appRoot: process.cwd(),
    version: '0.0.0',
    identity: {
      schemaVersion: 1,
      version: '0.0.0',
      cargoLockSha256: '0'.repeat(64),
      inputs: [],
      fingerprint: 'f'.repeat(64),
    },
  });
  assert.equal(result.ok, false);
  assert.match(result.reason, /Cargo.lock differs/u);
});
