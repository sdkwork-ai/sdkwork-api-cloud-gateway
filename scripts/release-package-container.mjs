#!/usr/bin/env node
/**
 * Fast, safe container release packager.
 *
 * Sequence:
 *   1. release preflight (code inputs, DB migrations, contracts, fast tests);
 *   2. build the immutable image through the canonical `bin/docker-image.sh`
 *      entrypoint with the selected OEM and its canonical Cargo cache;
 *   3. package the self-contained Docker install bundle from that image.
 *
 * Deployment remains an explicit `bin/docker-deploy.sh` step so packaging never
 * mutates a remote environment implicitly.
 */

import { spawnSync } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';

import { normalizeOemDomain } from './cargo-build-target.mjs';
import { verifyReleaseSourceIdentity } from './release-source-identity.mjs';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const appRoot = path.resolve(__dirname, '..');
const IMAGE_REPOSITORY = 'registry.sdkwork.com/apps/sdkwork-api-cloud-gateway';

function parseArgs(argv = process.argv.slice(2)) {
  const settings = {
    allowDirty: false,
    allowUnpushed: false,
    dbBaseline: '',
    dryRun: false,
    help: false,
    imageTag: '',
    noCache: false,
    oemDomain: String(process.env.SDKWORK_OEM_DOMAIN ?? '').trim(),
    verbose: false,
    version: '',
  };
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    if (arg === '--') continue;
    switch (arg) {
      case '--oem-domain':
        settings.oemDomain = argv[++index] ?? '';
        break;
      case '--image-tag':
        settings.imageTag = argv[++index] ?? '';
        break;
      case '--version':
        settings.version = argv[++index] ?? '';
        break;
      case '--db-baseline':
        settings.dbBaseline = argv[++index] ?? '';
        break;
      case '--no-cache':
        settings.noCache = true;
        break;
      case '--allow-dirty':
        settings.allowDirty = true;
        break;
      case '--allow-unpushed':
        settings.allowUnpushed = true;
        break;
      case '--verbose':
        settings.verbose = true;
        break;
      case '--dry-run':
        settings.dryRun = true;
        break;
      case '-h':
      case '--help':
        settings.help = true;
        break;
      default:
        throw new Error(`unsupported option: ${arg}`);
    }
  }
  return settings;
}

function printHelp() {
  console.log(`Usage: node scripts/release-package-container.mjs --oem-domain <domain> [options]

Build and package the gateway container install bundle after fast preflight.

Options:
  --oem-domain <domain>  Explicit OEM domain (required for OEM-hosting roots)
  --image-tag <tag>      Immutable image tag (default: release.currentVersion)
  --version <value>      Bundle version (default: release.currentVersion)
  --db-baseline <dir>    Pass through to release-preflight migration diff
  --no-cache             Force a cold Docker layer build
  --allow-dirty          Local check only; release builds require clean inputs
  --allow-unpushed       Local check only; release builds require pushed gateway commits
  --verbose              Show passing gate output
  --dry-run              Print the plan without running it
  -h, --help             Show this help`);
}

function appVersion() {
  const manifest = JSON.parse(
    readFileSync(path.join(appRoot, 'agent.app.config.json'), 'utf8').replace(/^\uFEFF/u, ''),
  );
  const version = manifest?.release?.currentVersion;
  if (typeof version !== 'string' || !version.trim()) {
    throw new Error('agent.app.config.json release.currentVersion is missing');
  }
  return version.trim();
}

function assertImageVersion(value, label) {
  const text = String(value ?? '').trim();
  if (!/^[0-9A-Za-z][0-9A-Za-z._+-]*$/u.test(text)) {
    throw new Error(`invalid ${label}: '${value}'`);
  }
  if (/^latest$/iu.test(text)) {
    throw new Error(`${label} must be an immutable release version, not 'latest'`);
  }
  return text;
}

function imageExists(ref) {
  return spawnSync('docker', ['image', 'inspect', ref], {
    stdio: 'ignore',
    windowsHide: true,
  }).status === 0;
}

export function assertImmutableReleaseIdentity({ imageTag, imageExists: exists, reusable = false }) {
  const tag = assertImageVersion(imageTag, 'image tag');
  if (exists && !reusable) {
    throw new Error(
      `immutable image tag already exists: ${IMAGE_REPOSITORY}:${tag}; `
      + 'bump agent.app.config.json release.currentVersion to a new tag before packaging',
    );
  }
  return tag;
}

function existingImageAssessment({ ref, version }) {
  if (!imageExists(ref)) {
    return { exists: false, reusable: false, detail: 'new tag' };
  }
  const manifestPath = path.join(appRoot, 'dist', 'container-image.json');
  if (!existsSync(manifestPath)) {
    return {
      exists: true,
      reusable: false,
      detail: 'existing tag has no verified source identity',
    };
  }
  let manifest;
  try {
    manifest = JSON.parse(readFileSync(manifestPath, 'utf8').replace(/^\uFEFF/u, ''));
  } catch {
    return { exists: true, reusable: false, detail: 'existing image manifest is unreadable' };
  }
  const idResult = spawnSync('docker', ['image', 'inspect', '--format', '{{.Id}}', ref], {
    encoding: 'utf8',
    windowsHide: true,
  });
  const imageId = idResult.status === 0 ? idResult.stdout.trim() : '';
  const source = verifyReleaseSourceIdentity({
    appRoot,
    version,
    identity: manifest?.sourceIdentity,
  });
  const reusable = manifest?.imageTag === ref
    && manifest?.imageId === imageId
    && manifest?.oem === null
    && source.ok;
  return {
    exists: true,
    reusable,
    detail: reusable
      ? `verified reusable image ${imageId}`
      : `BLOCKED (${source.ok ? 'image/source record changed' : source.reason})`,
  };
}

function bundleDirectory({ version, oemDomain }) {
  const stem = 'sdkwork-api-cloud-gateway';
  if (!oemDomain) {
    return path.join(appRoot, 'dist', 'docker-install', `${stem}-install-${version}.bundle`);
  }
  return path.join(
    appRoot,
    'dist',
    'docker-install',
    oemDomain,
    `${stem}-${oemDomain}-${version}.bundle`,
  );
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

function main(argv = process.argv.slice(2)) {
  const settings = parseArgs(argv);
  if (settings.help) {
    printHelp();
    return 0;
  }
  const catalogPath = path.join(appRoot, 'etc', 'oem', 'oem.catalog.json');
  if (!settings.oemDomain && existsSync(catalogPath)) {
    throw new Error('OEM hosting is enabled; pass --oem-domain <domain> (for example birdcoder.com)');
  }
  const oemDomain = settings.oemDomain ? normalizeOemDomain(settings.oemDomain) : '';
  const version = assertImageVersion(settings.version || appVersion(), 'version');
  const imageTag = assertImageVersion(settings.imageTag || version, 'image tag');
  const ref = `${IMAGE_REPOSITORY}:${imageTag}`;
  const bundleDir = bundleDirectory({ version, oemDomain });
  const preflightArgs = [path.join(appRoot, 'scripts', 'release-preflight.mjs')];
  if (oemDomain) preflightArgs.push('--oem-domain', oemDomain);
  if (settings.dbBaseline) preflightArgs.push('--db-baseline', settings.dbBaseline);
  if (settings.allowDirty) preflightArgs.push('--allow-dirty');
  if (settings.allowUnpushed) preflightArgs.push('--allow-unpushed');
  if (settings.verbose) preflightArgs.push('--verbose');
  const imageArgs = [
    path.join(appRoot, 'bin', 'docker-image.sh'),
    'build',
    '--image-tag',
    imageTag,
    ...(oemDomain ? ['--oem-domain', oemDomain] : []),
  ];
  const packageArgs = [
    path.join(appRoot, 'scripts', 'docker', 'package-install-bundle.mjs'),
    '--skip-image-build',
    '--version',
    version,
    '--tag',
    imageTag,
    ...(oemDomain ? ['--oem-domain', oemDomain] : []),
  ];

  console.log(`[release-package] OEM domain : ${oemDomain || '<none>'}`);
  console.log(`[release-package] version    : ${version}`);
  console.log(`[release-package] image      : ${ref}`);
  console.log(`[release-package] bundle     : ${bundleDir}`);
  if (settings.dryRun) {
    const existing = existingImageAssessment({ ref, version });
    console.log(`[release-package] immutability: ${existing.detail}`);
    console.log('[release-package] dry-run: preflight -> bin/docker-image.sh build -> install bundle');
    console.log(`[release-package] preflight : node ${preflightArgs.map((value) => JSON.stringify(value)).join(' ')}`);
    console.log(`[release-package] image cmd : ${imageArgs.map((value) => JSON.stringify(value)).join(' ')}`);
    console.log(`[release-package] bundle cmd: node ${packageArgs.map((value) => JSON.stringify(value)).join(' ')}`);
    return 0;
  }

  run(process.execPath, preflightArgs);
  const buildEnv = {
    ...process.env,
    ...(oemDomain ? { SDKWORK_OEM_DOMAIN: oemDomain } : {}),
    ...(settings.noCache ? { SDKWORK_DOCKER_NO_CACHE: '1' } : {}),
  };
  run(imageArgs[0], imageArgs.slice(1), buildEnv);
  run(process.execPath, packageArgs, buildEnv);
  if (!existsSync(bundleDir)) {
    throw new Error(`packager reported success but bundle is missing: ${bundleDir}`);
  }
  console.log(`[release-package] ready: ${bundleDir}`);
  console.log(
    `[release-package] next: bin/docker-deploy.sh upgrade --environment <env> --oem-domain ${oemDomain || '<domain>'} --image-tag ${imageTag} --yes`,
  );
  return 0;
}

if (process.argv[1] && path.resolve(process.argv[1]) === __filename) {
  try {
    process.exitCode = main();
  } catch (error) {
    console.error(`[release-package] ${error instanceof Error ? error.message : String(error)}`);
    process.exitCode = 1;
  }
}

export { parseArgs };
