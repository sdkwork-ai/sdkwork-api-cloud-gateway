import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';

function gitHead(repoRoot) {
  const result = spawnSync('git', ['-C', repoRoot, 'rev-parse', 'HEAD'], {
    encoding: 'utf8',
    windowsHide: true,
  });
  if (result.error || result.status !== 0) {
    throw new Error(`cannot resolve git HEAD for release input ${repoRoot}`);
  }
  return result.stdout.trim();
}

function sha256File(filePath) {
  return createHash('sha256').update(readFileSync(filePath)).digest('hex');
}

function siblingGitRoots(appRoot, metadata) {
  const workspaceParent = path.dirname(path.resolve(appRoot));
  const gatewayName = path.basename(path.resolve(appRoot));
  const roots = new Set();
  for (const pkg of metadata?.packages ?? []) {
    if (pkg.source !== null || typeof pkg.manifest_path !== 'string') continue;
    const manifest = path.resolve(pkg.manifest_path);
    if (!manifest.startsWith(`${workspaceParent}${path.sep}`)) continue;
    const first = path.relative(workspaceParent, manifest).split(path.sep)[0];
    if (!first || first === gatewayName) continue;
    const candidate = path.join(workspaceParent, first);
    if (existsSync(path.join(candidate, '.git'))) roots.add(candidate);
  }
  for (const sibling of ['sdkwork-models', 'sdkwork-skills', 'sdkwork-specs']) {
    const candidate = path.join(workspaceParent, sibling);
    if (existsSync(path.join(candidate, '.git'))) roots.add(candidate);
  }
  return [...roots].sort();
}

/**
 * Describe every source checkout that can change a container image while
 * keeping the gateway's own commit unchanged (for example sibling Rust
 * workspaces and the models/skills catalogs).
 *
 * @param {{ appRoot: string, version: string, metadata?: object }} options
 */
export function createReleaseSourceIdentity({ appRoot, version, metadata }) {
  const root = path.resolve(appRoot);
  const workspaceParent = path.dirname(root);
  const lockPath = path.join(root, 'Cargo.lock');
  if (!existsSync(lockPath)) {
    throw new Error(`Cargo.lock is missing: ${lockPath}`);
  }
  const inputs = [
    {
      name: path.basename(root),
      head: gitHead(root),
    },
    ...siblingGitRoots(root, metadata).map((repoRoot) => ({
      name: path.relative(workspaceParent, repoRoot).replaceAll('\\', '/'),
      head: gitHead(repoRoot),
    })),
  ].sort((left, right) => left.name.localeCompare(right.name));
  const identity = {
    schemaVersion: 1,
    version: String(version ?? ''),
    cargoLockSha256: sha256File(lockPath),
    inputs,
  };
  return {
    ...identity,
    fingerprint: createHash('sha256').update(JSON.stringify(identity)).digest('hex'),
  };
}

/**
 * Verify that a recorded immutable image still represents the current source
 * inputs. This permits an idempotent package/release retry without overwriting
 * a tag that was produced from different code.
 *
 * @param {{ appRoot: string, version: string, identity: object }} options
 */
export function verifyReleaseSourceIdentity({ appRoot, version, identity }) {
  const root = path.resolve(appRoot);
  const workspaceParent = path.dirname(root);
  if (
    identity?.schemaVersion !== 1
    || identity.version !== String(version ?? '')
    || !/^[a-f0-9]{64}$/u.test(String(identity.fingerprint ?? ''))
    || !Array.isArray(identity.inputs)
  ) {
    return { ok: false, reason: 'recorded source identity is missing or malformed' };
  }
  const actualLock = sha256File(path.join(root, 'Cargo.lock'));
  if (actualLock !== identity.cargoLockSha256) {
    return { ok: false, reason: 'Cargo.lock differs from the immutable image source identity' };
  }
  for (const input of identity.inputs) {
    const repoRoot = input.name === path.basename(root)
      ? root
      : path.resolve(workspaceParent, input.name);
    const actualHead = gitHead(repoRoot);
    if (actualHead !== input.head) {
      return {
        ok: false,
        reason: `${input.name} HEAD changed (${input.head.slice(0, 12)} -> ${actualHead.slice(0, 12)})`,
      };
    }
  }
  const canonical = {
    schemaVersion: identity.schemaVersion,
    version: identity.version,
    cargoLockSha256: identity.cargoLockSha256,
    inputs: identity.inputs,
  };
  const actualFingerprint = createHash('sha256')
    .update(JSON.stringify(canonical))
    .digest('hex');
  if (actualFingerprint !== identity.fingerprint) {
    return { ok: false, reason: 'recorded source identity fingerprint is invalid' };
  }
  return { ok: true, reason: '' };
}
