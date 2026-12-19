#!/usr/bin/env node

/**
 * Execute the canonical one-command OEM container release.
 *
 * The public operator entrypoint is `bin/docker-release.sh`; this module is
 * its repository-owned implementation. Phases are deliberately explicit and
 * ordered:
 *
 *   1. resolve the explicit OEM binding and immutable version;
 *   2. run fast tests/schema/database preflight before any image build;
 *   3. build/reuse the immutable OEM-neutral image;
 *   4. build/reuse the domain-isolated, freshly staged install bundle;
 *   5. verify the bundle readback;
 *   6. deploy through the canonical `bin/docker-deploy.sh` entrypoint.
 *
 * Repeating the command for an already-built immutable image/bundle reuses the
 * verified artifacts. A changed source tree under the same version is refused
 * instead of overwriting a published identity.
 */

import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, readFileSync, statSync } from 'node:fs';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';

import { normalizeOemDomain } from './cargo-build-target.mjs';
import {
  resolveOemReleaseContext,
  verifyOemArtifactFiles,
} from './oem-release-context.mjs';

const appRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const IMAGE_REPOSITORY = 'registry.sdkwork.com/apps/sdkwork-api-cloud-gateway';
const ENVIRONMENTS = new Set(['development', 'test', 'staging', 'demo', 'production']);

function trim(value) {
  return String(value ?? '').trim();
}

function assertVersion(value) {
  const text = trim(value);
  if (!/^[0-9A-Za-z][0-9A-Za-z._+-]*$/u.test(text) || /^latest$/iu.test(text)) {
    throw new Error(`invalid immutable release version: '${value}'`);
  }
  return text;
}

function currentVersion() {
  const manifest = JSON.parse(
    readFileSync(path.join(appRoot, 'agent.app.config.json'), 'utf8').replace(/^\uFEFF/u, ''),
  );
  return assertVersion(manifest?.release?.currentVersion);
}

export function parseArgs(argv = process.argv.slice(2)) {
  const options = {
    buildContainer: '',
    deps: '',
    dryRun: false,
    environment: '',
    help: false,
    oemDomain: '',
    replicas: '1',
    version: '',
  };
  for (let index = 0; index < argv.length; index += 1) {
    const token = argv[index];
    if (token === '--') continue;
    const value = () => {
      const next = argv[++index];
      if (!next || next.startsWith('-')) {
        throw new Error(`${token} requires a value`);
      }
      return next;
    };
    switch (token) {
      case '--environment': options.environment = value(); break;
      case '--oem-domain': options.oemDomain = value(); break;
      case '--version':
      case '--image-tag': options.version = value(); break;
      case '--build-container': options.buildContainer = value(); break;
      case '--replicas': options.replicas = value(); break;
      case '--deps': options.deps = value(); break;
      case '--dry-run': options.dryRun = true; break;
      case '--yes': break;
      case '-h':
      case '--help': options.help = true; break;
      default: throw new Error(`unsupported option: ${token}`);
    }
  }
  return options;
}

export function releaseBundleDirectory({ oemDomain, version, outputRoot = path.join(appRoot, 'dist', 'docker-install') } = {}) {
  const domain = normalizeOemDomain(oemDomain);
  assertVersion(version);
  return path.join(
    outputRoot,
    domain,
    `sdkwork-api-cloud-gateway-${domain}-${version}.bundle`,
  );
}

function printHelp() {
  console.log(`Usage: bin/docker-release.sh --environment <env> --oem-domain <domain> [options]

Options:
  --oem-domain <domain>      Explicit OEM deployment domain (required)
  --version <version>        Immutable version (default: release.currentVersion)
  --build-container <image>  Run the canonical image build in a pinned toolchain image
  --replicas <N>             Gateway instances (default: 1)
  --deps external|embedded   Dependency mode
  --yes                      Required for production mutations
  --dry-run                  Print the complete phase plan without executing it`);
}

function run(command, args, env = process.env) {
  const result = spawnSync(command, args, {
    cwd: appRoot,
    env,
    stdio: 'inherit',
    windowsHide: true,
  });
  if (result.error) throw result.error;
  if (result.status !== 0) {
    throw new Error(`${command} ${args.join(' ')} exited ${result.status}`);
  }
}

function sha256File(filePath) {
  const hash = createHash('sha256');
  hash.update(readFileSync(filePath));
  return hash.digest('hex');
}

function verifyInstallBundle({ bundleDir, oemDomain, version, imageTag }) {
  const manifestPath = path.join(bundleDir, 'manifest.json');
  if (!existsSync(manifestPath)) {
    throw new Error(`install bundle manifest is missing: ${manifestPath}`);
  }
  const manifest = JSON.parse(readFileSync(manifestPath, 'utf8').replace(/^\uFEFF/u, ''));
  if (
    manifest?.application !== 'sdkwork-api-cloud-gateway'
    || manifest?.version !== version
    || manifest?.imageTag !== imageTag
    || manifest?.oem?.domain !== oemDomain
  ) {
    throw new Error(`install bundle identity does not match ${oemDomain}/${version}`);
  }
  const imagePath = path.join(bundleDir, 'image.tar.gz');
  const checksumPath = path.join(bundleDir, 'image.sha256');
  if (!existsSync(imagePath) || !existsSync(checksumPath)) {
    throw new Error(`install bundle image payload or checksum is missing: ${bundleDir}`);
  }
  const recordedChecksum = readFileSync(checksumPath, 'utf8').trim().split(/\s+/u)[0];
  const actualChecksum = sha256File(imagePath);
  if (recordedChecksum !== actualChecksum || manifest.imageSha256 !== actualChecksum) {
    throw new Error(`install bundle image checksum mismatch: ${bundleDir}`);
  }
  if (!Number.isSafeInteger(manifest.imageBytes) || statSync(imagePath).size !== manifest.imageBytes) {
    throw new Error(`install bundle image size mismatch: ${bundleDir}`);
  }
  verifyOemArtifactFiles({ appRoot, outDir: bundleDir, oemDomain });
  return manifest;
}

function main(argv = process.argv.slice(2)) {
  const options = parseArgs(argv);
  if (options.help) {
    printHelp();
    return 0;
  }
  if (!ENVIRONMENTS.has(options.environment)) {
    throw new Error(`--environment must be one of ${[...ENVIRONMENTS].join('|')}`);
  }
  if (!trim(options.oemDomain)) {
    throw new Error('OEM releases require an explicit --oem-domain <domain>');
  }
  const domain = normalizeOemDomain(options.oemDomain);
  const context = resolveOemReleaseContext({ appRoot, oemDomain: domain });
  if (!context) {
    throw new Error(`OEM release context could not resolve ${domain}`);
  }
  const configuredVersion = currentVersion();
  const version = assertVersion(options.version || configuredVersion);
  if (version !== configuredVersion) {
    throw new Error(
      `release version ${version} differs from agent.app.config.json release.currentVersion `
      + `${configuredVersion}; bump, commit, and push the version before running the one-command release`,
    );
  }
  const bundleDir = releaseBundleDirectory({ oemDomain: domain, version });
  const imageRef = `${IMAGE_REPOSITORY}:${version}`;
  const targetHost = options.environment === 'production'
    ? `api.${domain}`
    : {
        development: `api-dev.${domain}`,
        test: `api-test.${domain}`,
        staging: `api-staging.${domain}`,
        demo: `api-demo.${domain}`,
      }[options.environment];

  console.log('[oem-release] release plan');
  console.log(`  OEM       : ${context.key}/${context.domain}`);
  console.log(`  binding   : ${context.bindingSha256}`);
  console.log(`  version   : ${version}`);
  console.log(`  image     : ${imageRef} (OEM-neutral immutable image)`);
  console.log(`  bundle    : ${bundleDir}`);
  console.log(`  target    : ${targetHost}`);
  console.log(`  phases    : preflight -> image -> package -> verify -> backup -> deploy -> health`);

  if (options.dryRun) {
    console.log('[oem-release] dry-run: no build, backup, transfer, or remote mutation executed');
    return 0;
  }

  const env = {
    ...process.env,
    SDKWORK_OEM_DOMAIN: domain,
  };

  console.log('[oem-release] phase 1/6: fast unit, schema, migration and release preflight');
  run(process.execPath, [
    path.join(appRoot, 'scripts', 'release-preflight.mjs'),
    '--oem-domain',
    domain,
    ...(options.buildContainer ? ['--build-container', options.buildContainer] : []),
  ], env);

  console.log('[oem-release] phase 2/6: immutable image build or verified reuse');
  run(
    path.join(appRoot, 'bin', 'docker-image.sh'),
    [
      'build',
      '--image-tag', version,
      '--oem-domain', domain,
      ...(options.buildContainer ? ['--build-container', options.buildContainer] : []),
    ],
    env,
  );

  console.log('[oem-release] phase 3/6: fresh OEM-isolated install bundle');
  run(process.execPath, [
    path.join(appRoot, 'scripts', 'docker', 'package-install-bundle.mjs'),
    '--skip-image-build',
    '--version', version,
    '--tag', version,
    '--oem-domain', domain,
  ], env);

  console.log('[oem-release] phase 4/6: artifact readback and checksum verification');
  verifyInstallBundle({
    bundleDir,
    oemDomain: domain,
    version,
    imageTag: version,
  });

  console.log('[oem-release] phase 5/6: deploy (pre-change installer-package backup + verified bundle sync)');
  const deployArgs = [
    path.join(appRoot, 'bin', 'docker-deploy.sh'),
    'upgrade',
    '--environment', options.environment,
    '--oem-domain', domain,
    '--image-tag', version,
    '--replicas', options.replicas,
    ...(options.deps ? ['--deps', options.deps] : []),
    '--skip-if-current',
    ...(options.environment === 'production' ? ['--yes'] : []),
  ];
  run('bash', deployArgs, env);

  console.log('[oem-release] phase 6/6: post-deploy health and readiness gates passed');
  console.log(`[oem-release] released ${context.key}/${domain} ${version} to ${options.environment}`);
  return 0;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    process.exitCode = main();
  } catch (error) {
    console.error(`[oem-release] ${error instanceof Error ? error.message : String(error)}`);
    process.exitCode = 1;
  }
}
