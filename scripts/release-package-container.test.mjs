import assert from 'node:assert/strict';
import test from 'node:test';

import { assertImmutableReleaseIdentity } from './release-package-container.mjs';

test('release packaging accepts a new immutable image tag', () => {
  assert.equal(
    assertImmutableReleaseIdentity({ imageTag: '0.1.242', imageExists: false }),
    '0.1.242',
  );
});

test('release packaging refuses to overwrite an existing image tag', () => {
  assert.throws(
    () => assertImmutableReleaseIdentity({ imageTag: '0.1.242', imageExists: true }),
    /immutable image tag already exists/u,
  );
});

test('release packaging accepts an existing tag only with verified source identity', () => {
  assert.equal(
    assertImmutableReleaseIdentity({
      imageTag: '0.1.242',
      imageExists: true,
      reusable: true,
    }),
    '0.1.242',
  );
});

test('release packaging refuses latest or non-tag identity values', () => {
  assert.throws(
    () => assertImmutableReleaseIdentity({ imageTag: 'latest', imageExists: false }),
    /not 'latest'/u,
  );
  assert.throws(
    () => assertImmutableReleaseIdentity({ imageTag: '../0.1.242', imageExists: false }),
    /invalid image tag/u,
  );
});
