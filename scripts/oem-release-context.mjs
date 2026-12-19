/**
 * Resolve and materialize the gateway's selected OEM release context.
 *
 * The release artifact is environment-neutral, so it carries one generated
 * OEM env file per lifecycle under `oem/<environment>.env` plus an
 * `oem/manifest.json`. The files are derived from the canonical materialized
 * topology profiles selected by an explicit OEM domain; they are never copied
 * from a sibling brand or built from the catalog default.
 */

import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import {
  existsSync,
  mkdirSync,
  readFileSync,
  writeFileSync,
} from 'node:fs';
import path from 'node:path';
import process from 'node:process';

import { normalizeOemDomain } from './cargo-build-target.mjs';

export const OEM_ENVIRONMENTS = Object.freeze([
  'development',
  'test',
  'staging',
  'demo',
  'production',
]);

function readJson(filePath) {
  return JSON.parse(readFileSync(filePath, 'utf8').replace(/^\uFEFF/u, ''));
}

function sha256Bytes(bytes) {
  return createHash('sha256').update(bytes).digest('hex');
}

function canonicalize(value) {
  if (Array.isArray(value)) {
    return value.map((entry) => canonicalize(entry));
  }
  if (value && typeof value === 'object') {
    const sorted = {};
    for (const key of Object.keys(value).sort()) {
      sorted[key] = canonicalize(value[key]);
    }
    return sorted;
  }
  return value;
}

export function canonicalOemBindingText(binding) {
  return `${JSON.stringify(canonicalize(binding), null, 2)}\n`;
}

export function oemBindingSha256(binding) {
  return sha256Bytes(Buffer.from(canonicalOemBindingText(binding), 'utf8'));
}

function readTopologyProfile(appRoot, environment) {
  const profileId = `standalone.${environment}`;
  const profilePath = path.join(appRoot, 'etc', 'topology', `${profileId}.env`);
  if (!existsSync(profilePath)) {
    throw new Error(`materialized OEM topology profile is missing: ${profilePath}`);
  }
  const lines = readFileSync(profilePath, 'utf8')
    .replace(/\r\n/gu, '\n')
    .split('\n')
    .filter((line) => {
      const key = line.split('=', 1)[0];
      // The binding still carries this non-secret reference for operator
      // bookkeeping, but the process environment is forbidden from carrying
      // non-workspace `_DATABASE_` keys; the workspace database contract is
      // authoritative at runtime.
      if (key === 'SDKWORK_OEM_DATABASE_PROFILE_REF') {
        return false;
      }
      return key === 'SDKWORK_OEM'
        || key.startsWith('SDKWORK_OEM_')
        || key.startsWith('SDKWORK_DEPLOY_APPLICATION_ID');
    });
  const values = new Map();
  for (const line of lines) {
    const separator = line.indexOf('=');
    if (separator > 0) {
      values.set(line.slice(0, separator), line.slice(separator + 1));
    }
  }
  return { profileId, profilePath, lines, values };
}

function applicationBaseUrl(environmentEntry) {
  const configured = String(environmentEntry.applicationBaseUrl ?? '').trim();
  if (configured) {
    return configured;
  }
  const firstHost = String(environmentEntry.publicHosts?.[0] ?? '').trim();
  if (!firstHost) {
    throw new Error('OEM environment must declare applicationBaseUrl or publicHosts');
  }
  return `https://${firstHost}`;
}

/**
 * Resolve the selected, release-enabled OEM binding and verify its
 * domain-named surface-config manifest belongs to the same binding digest.
 */
export function resolveOemReleaseContext({ appRoot, oemDomain }) {
  const root = path.resolve(appRoot);
  const catalogPath = path.join(root, 'etc', 'oem', 'oem.catalog.json');
  if (!existsSync(catalogPath)) {
    if (String(oemDomain ?? '').trim()) {
      throw new Error(`OEM domain '${oemDomain}' was supplied but ${catalogPath} is absent`);
    }
    return null;
  }
  const domain = normalizeOemDomain(oemDomain);
  const catalog = readJson(catalogPath);
  if (catalog?.kind !== 'sdkwork.oem.catalog' || catalog?.schemaVersion !== 1) {
    throw new Error(`unsupported OEM catalog format: ${catalogPath}`);
  }
  const matches = [];
  for (const [key, entry] of Object.entries(catalog.oems ?? {})) {
    const relative = String(entry?.binding ?? '').trim();
    const bindingPath = path.resolve(root, 'etc', 'oem', relative);
    const oemRoot = path.resolve(root, 'etc', 'oem');
    if (!relative || !bindingPath.startsWith(`${oemRoot}${path.sep}`) || !existsSync(bindingPath)) {
      throw new Error(`OEM catalog binding is invalid for '${key}': ${relative}`);
    }
    const binding = readJson(bindingPath);
    if (String(binding?.brand?.primaryDomain ?? '').trim().toLowerCase() === domain) {
      matches.push({ key, binding, bindingPath });
    }
  }
  if (matches.length !== 1) {
    throw new Error(
      `OEM domain '${domain}' must resolve to exactly one catalog binding (matched ${matches.length})`,
    );
  }
  const [{ key, binding, bindingPath }] = matches;
  if (binding?.kind !== 'sdkwork.oem.binding' || binding?.schemaVersion !== 1) {
    throw new Error(`unsupported OEM binding format: ${bindingPath}`);
  }
  if (binding?.key !== key) {
    throw new Error(`OEM binding key '${binding?.key}' does not match catalog key '${key}'`);
  }
  if (binding?.release?.enabled === false) {
    throw new Error(`OEM binding '${key}' (${domain}) is staged and cannot be released`);
  }
  const bindingSha256 = oemBindingSha256(binding);
  const surfaceConfigFile = path.posix.join(
    'etc',
    'oem',
    key,
    'config',
    domain,
    `${domain}.manifest.json`,
  );
  const surfaceConfigPath = path.join(root, ...surfaceConfigFile.split('/'));
  if (!existsSync(surfaceConfigPath)) {
    throw new Error(
      `OEM surface-config manifest is missing for ${domain}; run oem-build-context.mjs --oem-domain ${domain}`,
    );
  }
  const surfaceManifestBytes = readFileSync(surfaceConfigPath);
  const surfaceManifest = JSON.parse(surfaceManifestBytes.toString('utf8').replace(/^\uFEFF/u, ''));
  if (
    surfaceManifest?.oem?.key !== key
    || surfaceManifest?.oem?.domain !== domain
    || surfaceManifest?.oem?.bindingSha256 !== bindingSha256
  ) {
    throw new Error(
      `OEM surface-config manifest does not belong to ${key}/${domain}; run oem-build-context.mjs --oem-domain ${domain}`,
    );
  }

  const environments = {};
  for (const environment of OEM_ENVIRONMENTS) {
    const entry = binding?.environments?.[environment];
    if (!entry || typeof entry !== 'object') {
      throw new Error(`OEM binding '${key}' is missing environment '${environment}'`);
    }
    const publicHosts = Array.isArray(entry.publicHosts)
      ? entry.publicHosts.map((host) => String(host).trim()).filter(Boolean)
      : [];
    if (publicHosts.length === 0) {
      throw new Error(`OEM binding '${key}' environment '${environment}' declares no publicHosts`);
    }
    environments[environment] = {
      profileId: `standalone.${environment}`,
      publicHosts,
      apiBaseUrl: String(entry.apiBaseUrl ?? '').trim(),
      applicationBaseUrl: applicationBaseUrl(entry),
      deployBaseUrl: String(entry.deployBaseUrl ?? '').trim(),
      iamBaseUrl: String(entry.iamBaseUrl ?? '').trim(),
      tenantId: String(entry.tenantId ?? '').trim(),
      organizationId: String(entry.organizationId ?? '').trim(),
    };
  }

  return {
    schemaVersion: 1,
    key,
    domain,
    primaryDomain: String(binding.brand.primaryDomain).trim().toLowerCase(),
    brandName: String(binding.brand.displayName ?? '').trim(),
    vendorName: String(binding.brand.vendorName ?? '').trim(),
    bindingPath: path.relative(root, bindingPath).replaceAll('\\', '/'),
    bindingSha256,
    surfaceId: 'sdkwork-api-cloud-gateway',
    runtimeTarget: 'container',
    surfaceConfigFile,
    surfaceConfigSha256: sha256Bytes(surfaceManifestBytes),
    environments,
  };
}

export function verifyOemBuildContext({ appRoot, oemDomain }) {
  const root = path.resolve(appRoot);
  const tool = path.resolve(root, '..', 'sdkwork-specs', 'tools', 'oem-build-context.mjs');
  if (!existsSync(tool)) {
    throw new Error(`OEM build-context verifier is missing: ${tool}`);
  }
  const result = spawnSync(
    process.execPath,
    [tool, '--root', root, '--oem-domain', oemDomain, '--check'],
    { cwd: root, encoding: 'utf8', windowsHide: true },
  );
  if (result.error) {
    throw result.error;
  }
  if (result.status !== 0) {
    throw new Error(
      `OEM build context verification failed: ${String(result.stderr || result.stdout).trim()}`,
    );
  }
}

export function renderOemRuntimeEnv({ appRoot, context, environment }) {
  const expected = context.environments?.[environment];
  if (!expected) {
    throw new Error(`OEM release context has no environment '${environment}'`);
  }
  const profile = readTopologyProfile(appRoot, environment);
  const checks = [
    ['SDKWORK_OEM', context.key],
    ['SDKWORK_OEM_DOMAIN', context.domain],
    ['SDKWORK_OEM_PRIMARY_DOMAIN', context.primaryDomain],
    ['SDKWORK_OEM_BINDING_SHA256', context.bindingSha256],
  ];
  for (const [key, value] of checks) {
    if (profile.values.get(key) !== value) {
      throw new Error(
        `materialized profile ${profile.profilePath} does not record ${key}=${value}; `
        + `run oem-build-context.mjs --oem-domain ${context.domain}`,
      );
    }
  }
  return {
    profileId: profile.profileId,
    content: `${profile.lines.join('\n')}\n`,
  };
}

export function artifactOemMetadata(context) {
  return {
    schemaVersion: 1,
    kind: 'sdkwork.oem.release-context',
    key: context.key,
    domain: context.domain,
    primaryDomain: context.primaryDomain,
    brandName: context.brandName,
    vendorName: context.vendorName,
    bindingPath: context.bindingPath,
    bindingSha256: context.bindingSha256,
    surfaceId: context.surfaceId,
    runtimeTarget: context.runtimeTarget,
    surfaceConfigFile: context.surfaceConfigFile,
    surfaceConfigSha256: context.surfaceConfigSha256,
    environments: context.environments,
  };
}

export function writeOemArtifactFiles({ appRoot, context, outDir }) {
  if (!context) {
    return null;
  }
  const oemDir = path.join(outDir, 'oem');
  mkdirSync(oemDir, { recursive: true });
  const metadata = artifactOemMetadata(context);
  writeFileSync(
    path.join(oemDir, 'manifest.json'),
    `${JSON.stringify(metadata, null, 2)}\n`,
    'utf8',
  );
  for (const environment of OEM_ENVIRONMENTS) {
    const runtimeEnv = renderOemRuntimeEnv({ appRoot, context, environment });
    writeFileSync(path.join(oemDir, `${environment}.env`), runtimeEnv.content, 'utf8');
  }
  return metadata;
}

export function verifyOemArtifactFiles({ appRoot, outDir, oemDomain }) {
  const context = resolveOemReleaseContext({ appRoot, oemDomain });
  if (!context) {
    return null;
  }
  const oemDir = path.join(outDir, 'oem');
  const manifestPath = path.join(oemDir, 'manifest.json');
  if (!existsSync(manifestPath)) {
    throw new Error(`OEM release artifact metadata is missing: ${manifestPath}`);
  }
  const recorded = readJson(manifestPath);
  const expected = artifactOemMetadata(context);
  if (JSON.stringify(recorded) !== JSON.stringify(expected)) {
    throw new Error(`OEM release artifact metadata does not match ${context.domain}`);
  }
  for (const environment of OEM_ENVIRONMENTS) {
    const envPath = path.join(oemDir, `${environment}.env`);
    if (!existsSync(envPath)) {
      throw new Error(`OEM release artifact env is missing: ${envPath}`);
    }
    const expectedEnv = renderOemRuntimeEnv({ appRoot, context, environment }).content;
    if (readFileSync(envPath, 'utf8') !== expectedEnv) {
      throw new Error(`OEM release artifact env does not match ${context.domain}: ${envPath}`);
    }
  }
  return expected;
}
