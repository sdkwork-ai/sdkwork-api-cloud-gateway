import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import process from 'node:process';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import {
  bumpPackageJsonText,
  bumpSemver,
  bumpWorkflowVersionText,
  expectedPackageAssets,
  normalizePackageVersion,
  renderReleaseNotes,
  resolveOemBindingByDomain,
} from './workflow_release_packages.mjs';

const appRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

test('normalizePackageVersion strips tag and OEM prefixes to clean SemVer', () => {
  assert.equal(normalizePackageVersion('0.1.253'), '0.1.253');
  assert.equal(normalizePackageVersion('v0.1.253'), '0.1.253');
  assert.equal(normalizePackageVersion('refs/tags/v0.1.253'), '0.1.253');
  assert.equal(normalizePackageVersion('birdcoder-v0.1.253'), '0.1.253');
  assert.equal(normalizePackageVersion('aidaxuesheng-v0.1.253'), '0.1.253');
});

test('bumpSemver advances exactly one component', () => {
  assert.equal(bumpSemver('0.1.252', 'patch'), '0.1.253');
  assert.equal(bumpSemver('birdcoder-v1.2.3', 'minor'), '1.3.0');
  assert.equal(bumpSemver('v1.2.3', 'major'), '2.0.0');
  assert.throws(() => bumpSemver('0.1.2', 'nope'));
});

test('resolveOemBindingByDomain matches primary domain and public hosts', () => {
  const catalog = { oems: { birdcoder: {}, aidaxuesheng: {} } };
  const bindings = [
    { key: 'birdcoder', brand: { primaryDomain: 'birdcoder.com' }, environments: {} },
    {
      key: 'aidaxuesheng',
      brand: { primaryDomain: 'aidaxuesheng.com' },
      environments: { production: { publicHosts: ['api.aidaxuesheng.com'] } },
    },
  ];
  assert.equal(resolveOemBindingByDomain(catalog, bindings, 'birdcoder.com').key, 'birdcoder');
  assert.equal(resolveOemBindingByDomain(catalog, bindings, 'api.aidaxuesheng.com').key, 'aidaxuesheng');
  assert.throws(() => resolveOemBindingByDomain(catalog, bindings, 'example.org'));
});

test('expectedPackageAssets derives the six server tarballs for the repository workflow', () => {
  const workflowConfig = JSON.parse(readFileSync(path.join(appRoot, 'agent.workflow.json'), 'utf8'));
  const expected = expectedPackageAssets(workflowConfig, 'birdcoder-v0.1.253');
  assert.deepEqual([...expected.tarballs].sort(), [
    'sdkwork-api-cloud-gateway-0.1.253-linux-x64-cloud-server.tar.gz',
    'sdkwork-api-cloud-gateway-0.1.253-linux-x64-standalone-server.tar.gz',
    'sdkwork-api-cloud-gateway-0.1.253-macos-arm64-cloud-server.tar.gz',
    'sdkwork-api-cloud-gateway-0.1.253-macos-arm64-standalone-server.tar.gz',
    'sdkwork-api-cloud-gateway-0.1.253-windows-x64-cloud-server.tar.gz',
    'sdkwork-api-cloud-gateway-0.1.253-windows-x64-standalone-server.tar.gz',
  ].sort());
  assert.equal(expected.sidecars.length, expected.tarballs.length * 5);
});

test('renderReleaseNotes contains only the current version', () => {
  const workflowConfig = JSON.parse(readFileSync(path.join(appRoot, 'agent.workflow.json'), 'utf8'));
  const notes = renderReleaseNotes({
    tag: 'birdcoder-v0.1.253',
    version: '0.1.253',
    note: { summary: 'Current only.', highlights: ['fix(ci): toolchain'] },
    workflowConfig: { targets: workflowConfig.targets },
  });
  assert.match(notes, /^# birdcoder-v0\.1\.253\n/);
  assert.match(notes, /Current only\./);
  assert.match(notes, /^- fix\(ci\): toolchain$/m);
  assert.doesNotMatch(notes, /0\.1\.252/);
});

test('version bump text helpers only rewrite version carriers', () => {
  const workflowText = [
    '"defaultVersion": "0.1.87"',
    '"artifactPath": "dist/server/sdkwork-api-cloud-gateway-0.1.253-linux-x64-standalone-server.tar.gz"',
    '"version": "0.1.40"',
  ].join('\n');
  const bumped = bumpWorkflowVersionText(workflowText, '0.1.253', '0.1.254');
  assert.match(bumped, /"defaultVersion": "0\.1\.254"/);
  assert.match(bumped, /gateway-0\.1\.254-linux/);
  assert.match(bumped, /"version": "0\.1\.40"/);
  assert.equal(
    bumpPackageJsonText('{\n  "version": "0.1.253",\n  "name": "x"\n}\n', '0.1.254'),
    '{\n  "version": "0.1.254",\n  "name": "x"\n}\n',
  );
});

test('repository workflow carriers are aligned on the manifest version', () => {
  const manifest = JSON.parse(readFileSync(path.join(appRoot, 'agent.app.config.json'), 'utf8'));
  const workflowConfig = JSON.parse(readFileSync(path.join(appRoot, 'agent.workflow.json'), 'utf8'));
  const pkg = JSON.parse(readFileSync(path.join(appRoot, 'package.json'), 'utf8'));
  const version = normalizePackageVersion(manifest.release.currentVersion);
  assert.equal(workflowConfig.toolchains.pnpm, '12.29.0');
  assert.equal(pkg.packageManager, 'pnpm@12.29.0');
  assert.equal(workflowConfig.release.defaultVersion, version);
  assert.equal(pkg.version, version);
  for (const target of workflowConfig.targets) {
    assert.match(target.artifactPath, new RegExp(`-${version.replaceAll('.', '\\.')}-`));
  }
  assert.equal(process.platform === 'never' ? '' : 'ok', 'ok');
});
