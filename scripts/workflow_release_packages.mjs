#!/usr/bin/env node

/**
 * One-command OEM GitHub workflow packaging and release publication.
 *
 * Canonical invocation (from the repository root, clean tree on `main`):
 *
 *   node scripts/workflow_release_packages.mjs --oem-domain birdcoder.com
 *   node scripts/workflow_release_packages.mjs --oem-domain birdcoder.com --bump patch --bump-commit
 *
 * The script resolves the OEM binding from the explicit registrable domain
 * (OEM_DEPLOYMENT_SPEC: the domain is the only release selector), derives the
 * release tag as `<binding-key>-v<version>` (for example
 * `birdcoder-v0.1.253`), dispatches the `Package Application` workflow with a
 * clean SemVer `package_version`, tracks every platform job to completion,
 * reruns only failed jobs when no code changed, reconciles any missing
 * release assets from earlier successful runs of the same invocation, and
 * publishes the GitHub Release with a current-version-only changelog.
 *
 * Repeating the command after a successful release is a verified no-op: when
 * the release for the resolved version already carries every expected
 * package asset, the script reports it and exits without dispatching.
 */

import { spawnSync } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';

const appRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const WORKFLOW_FILE = 'package.yml';
const SIDECAR_SUFFIXES = ['.sha256', '.sig', '.pub.pem', '.cdx.json', '.intoto.jsonl'];
const DEFAULT_POLL_SECONDS = 30;
const DEFAULT_TIMEOUT_MINUTES = 300;

function log(message) {
  console.log(`[workflow_release_packages] ${message}`);
}

function warn(message) {
  console.warn(`[workflow_release_packages] WARN ${message}`);
}

export function parseArgs(argv = process.argv.slice(2)) {
  const options = {
    autoRerunFailed: true,
    bump: '',
    bumpCommit: false,
    deploymentProfile: 'all',
    dryRun: false,
    fromRun: [],
    help: false,
    maxReruns: 1,
    oemDomain: '',
    onlyPlatform: 'all',
    pollSeconds: DEFAULT_POLL_SECONDS,
    runId: '',
    skipLocalGates: false,
    summary: '',
    timeoutMinutes: DEFAULT_TIMEOUT_MINUTES,
    version: '',
    watch: true,
  };
  for (let index = 0; index < argv.length; index += 1) {
    const token = argv[index];
    if (token === '--') continue;
    const value = () => {
      const next = argv[++index];
      if (!next || next.startsWith('-')) throw new Error(`${token} requires a value`);
      return next;
    };
    switch (token) {
      case '--oem-domain': options.oemDomain = value(); break;
      case '--version': options.version = value(); break;
      case '--bump': options.bump = value(); break;
      case '--bump-commit': options.bumpCommit = true; break;
      case '--summary': options.summary = value(); break;
      case '--run-id': options.runId = value(); break;
      case '--from-run': options.fromRun.push(...value().split(',').map((item) => item.trim()).filter(Boolean)); break;
      case '--only': options.onlyPlatform = value(); break;
      case '--deployment-profile': options.deploymentProfile = value(); break;
      case '--poll-seconds': options.pollSeconds = Number(value()); break;
      case '--timeout-minutes': options.timeoutMinutes = Number(value()); break;
      case '--max-reruns': options.maxReruns = Number(value()); break;
      case '--no-rerun-failed': options.autoRerunFailed = false; break;
      case '--no-watch': options.watch = false; break;
      case '--skip-local-gates': options.skipLocalGates = true; break;
      case '--dry-run': options.dryRun = true; break;
      case '-h':
      case '--help': options.help = true; break;
      default: throw new Error(`unknown argument: ${token}`);
    }
  }
  return options;
}

export function normalizePackageVersion(value) {
  const text = String(value ?? '').trim().replace(/^refs\/tags\//u, '');
  // Accept plain SemVer, v-prefixed tags, and OEM-prefixed tags such as
  // birdcoder-v0.1.253; always return the clean SemVer used in artifacts.
  return text.replace(/^(?:[A-Za-z][A-Za-z0-9]*-)?v(?=\d)/u, '');
}

export function bumpSemver(version, kind) {
  const normalized = normalizePackageVersion(version);
  const match = /^(\d+)\.(\d+)\.(\d+)(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/u.exec(normalized);
  if (!match) throw new Error(`cannot bump non-SemVer version: ${version}`);
  let [major, minor, patch] = [Number(match[1]), Number(match[2]), Number(match[3])];
  if (kind === 'major') { major += 1; minor = 0; patch = 0; }
  else if (kind === 'minor') { minor += 1; patch = 0; }
  else if (kind === 'patch') { patch += 1; }
  else throw new Error(`unsupported bump kind: ${kind} (expected patch|minor|major)`);
  return `${major}.${minor}.${patch}`;
}

export function resolveOemBindingByDomain(catalog, bindings, domain) {
  const wanted = String(domain ?? '').trim().toLowerCase();
  if (!wanted) throw new Error('--oem-domain is required (or set SDKWORK_OEM_DOMAIN)');
  for (const binding of bindings) {
    const primary = String(binding?.brand?.primaryDomain ?? '').toLowerCase();
    const suffix = String(binding?.brand?.domainSuffix ?? '').toLowerCase();
    const hosts = Object.values(binding?.environments ?? {}).flatMap((env) => env?.publicHosts ?? []);
    if (primary === wanted || suffix === wanted || hosts.some((h) => String(h).toLowerCase() === wanted)) {
      return binding;
    }
  }
  const keys = Object.keys(catalog?.oems ?? {});
  throw new Error(`no OEM binding matches domain '${domain}' (catalog keys: ${keys.join(', ')})`);
}

export function expectedPackageAssets(workflowConfig, version) {
  const clean = normalizePackageVersion(version);
  const prefix = workflowConfig?.release?.artifactPrefix ?? 'sdkwork-api-cloud-gateway';
  const tarballs = [];
  for (const target of workflowConfig?.targets ?? []) {
    if (!target?.platform || !target?.architecture || !target?.deploymentProfile) continue;
    if (!(target.formats ?? []).includes('tar.gz')) continue;
    tarballs.push(`${prefix}-${clean}-${target.platform}-${target.architecture}-${target.deploymentProfile}-server.tar.gz`);
  }
  const sidecars = tarballs.flatMap((name) => SIDECAR_SUFFIXES.map((suffix) => `${name}${suffix}`));
  return { tarballs, sidecars, all: [...tarballs, ...sidecars] };
}

export function renderReleaseNotes({ tag, version, note, workflowConfig }) {
  const lines = [`# ${tag}`, ''];
  const summary = String(note?.summary ?? '').trim();
  if (summary) lines.push(summary, '');
  const highlights = (note?.highlights ?? []).map((item) => String(item).trim()).filter(Boolean);
  if (highlights.length > 0) {
    lines.push('## Highlights', '');
    for (const highlight of highlights) lines.push(`- ${highlight}`);
    lines.push('');
  }
  const targets = workflowConfig?.targets ?? [];
  if (targets.length > 0) {
    lines.push('## Packages', '');
    for (const target of targets) {
      lines.push(`- ${target.id} (${target.deploymentProfile}, ${target.profile}, ${target.platform}, ${target.architecture}, ${target.runtimeTarget}, ${(target.formats ?? []).join(', ')})`);
    }
    lines.push('');
  }
  void version;
  return `${lines.join('\n').trimEnd()}\n`;
}

export function bumpWorkflowVersionText(text, oldVersion, newVersion) {
  let result = text.replace(/("defaultVersion"\s*:\s*")[^"]+"/u, `$1${newVersion}"`);
  result = result.replaceAll(`-${oldVersion}-`, `-${newVersion}-`);
  result = result.replaceAll(`-${oldVersion}"`, `-${newVersion}"`);
  return result;
}

export function bumpPackageJsonText(text, newVersion) {
  return text.replace(/("version"\s*:\s*")[^"]+"/u, `$1${newVersion}"`);
}

function readJson(relativePath) {
  return JSON.parse(readFileSync(path.join(appRoot, relativePath), 'utf8').replace(/^\uFEFF/u, ''));
}

function run(command, args, { check = true, cwd = appRoot, capture = false } = {}) {
  const result = spawnSync(command, args, {
    cwd,
    encoding: 'utf8',
    stdio: capture ? 'pipe' : 'inherit',
  });
  if (check && result.status !== 0) {
    throw new Error(`command failed (${result.status}): ${command} ${args.join(' ')}`);
  }
  return result;
}

function captureJson(command, args) {
  const result = run(command, args, { capture: true });
  const text = (result.stdout ?? '').trim();
  return text ? JSON.parse(text) : null;
}

function captureText(command, args) {
  const result = run(command, args, { capture: true });
  return (result.stdout ?? '').trim();
}

function sleep(seconds) {
  return new Promise((resolve) => setTimeout(resolve, seconds * 1000));
}

function loadOemBindings() {
  const catalog = readJson('etc/oem/oem.catalog.json');
  const bindings = Object.entries(catalog.oems ?? {}).map(([key, entry]) => {
    const bindingPath = path.join(appRoot, 'etc/oem', entry.binding);
    const binding = JSON.parse(readFileSync(bindingPath, 'utf8').replace(/^\uFEFF/u, ''));
    return { ...binding, key: binding.key ?? key };
  });
  return { catalog, bindings };
}

function defaultOemDomain() {
  if (process.env.SDKWORK_OEM_DOMAIN?.trim()) return process.env.SDKWORK_OEM_DOMAIN.trim();
  const brandPath = path.join(appRoot, 'etc/brand-domains.json');
  if (existsSync(brandPath)) {
    try {
      const brand = JSON.parse(readFileSync(brandPath, 'utf8').replace(/^\uFEFF/u, ''));
      const primary = brand?.primaryDomain ?? brand?.domains?.[0] ?? '';
      if (String(primary).trim()) return String(primary).trim();
    } catch { /* fall through to catalog primary domains */ }
  }
  const { bindings } = loadOemBindings();
  return String(bindings[0]?.brand?.primaryDomain ?? '');
}

function applyBump({ kind, summary, dryRun }) {
  const manifestRelative = 'agent.app.config.json';
  const workflowRelative = 'agent.workflow.json';
  const packageRelative = 'package.json';
  const manifest = readJson(manifestRelative);
  const oldVersion = normalizePackageVersion(manifest?.release?.currentVersion);
  const newVersion = bumpSemver(oldVersion, kind);
  const workflowText = readFileSync(path.join(appRoot, workflowRelative), 'utf8');
  const packageText = readFileSync(path.join(appRoot, packageRelative), 'utf8');
  const nextManifest = JSON.parse(JSON.stringify(manifest));
  nextManifest.release.currentVersion = newVersion;
  for (const channel of Object.keys(nextManifest.release.latest ?? {})) {
    if (normalizePackageVersion(nextManifest.release.latest[channel]) === oldVersion) {
      nextManifest.release.latest[channel] = newVersion;
    }
  }
  for (const note of nextManifest.release.notes ?? []) note.current = false;
  nextManifest.release.notes.unshift({
    version: newVersion,
    channel: nextManifest.release.defaultChannel ?? 'BETA',
    current: true,
    title: `sdkwork-api-cloud-gateway-v${newVersion}`,
    summary: summary || `OEM GitHub workflow release ${newVersion} built from the refreshed workspace dependency heads.`,
    content: 'PENDING-VERIFICATION',
    highlights: [`release: ${newVersion} package matrix published through the Package Application workflow`],
  });
  const files = {
    [manifestRelative]: `${JSON.stringify(nextManifest, null, 2)}\n`,
    [workflowRelative]: bumpWorkflowVersionText(workflowText, oldVersion, newVersion),
    [packageRelative]: bumpPackageJsonText(packageText, newVersion),
  };
  log(`bump ${kind}: ${oldVersion} -> ${newVersion} (${Object.keys(files).join(', ')})`);
  if (dryRun) return { newVersion, files, applied: false };
  for (const [relative, content] of Object.entries(files)) {
    writeFileSync(path.join(appRoot, relative), content);
  }
  return { newVersion, files, applied: true };
}

function commitAndPushBump(version, files) {
  for (const relative of Object.keys(files)) run('git', ['add', '--', relative]);
  run('git', ['commit', '-m', `chore(release): bump gateway to ${version} for workflow packaging`]);
  run('git', ['push', 'origin', 'HEAD:main']);
  log(`committed and pushed bump to ${version}`);
}

function assertCleanSyncedMain() {
  const branch = captureText('git', ['rev-parse', '--abbrev-ref', 'HEAD']);
  if (branch !== 'main') throw new Error(`refusing to release from branch '${branch}'; checkout main first`);
  const dirty = captureText('git', ['status', '--porcelain']);
  if (dirty) {
    throw new Error(`working tree is not clean; commit or stash before dispatching:\n${dirty}`);
  }
  const fetched = run('git', ['fetch', 'origin', 'main'], { capture: true, check: false });
  if (fetched.status !== 0) warn('git fetch origin main failed; comparing against the last known origin/main');
  const head = captureText('git', ['rev-parse', 'HEAD']);
  const remote = captureText('git', ['rev-parse', 'origin/main']);
  if (head !== remote) {
    throw new Error(`HEAD (${head}) is not origin/main (${remote}); push first, then rerun this script`);
  }
  return head;
}

function runLocalGates() {
  log('running local packaging gates (workflow validate, cargo fmt, gateway API closure)');
  const localWorkflow = path.join(appRoot, '../sdkwork-github-workflow/scripts/agent-workflow.mjs');
  if (existsSync(localWorkflow)) {
    run(process.execPath, [localWorkflow, 'validate', '--config', 'agent.workflow.json']);
  } else {
    run('pnpm', ['workflow:validate']);
  }
  run('cargo', ['fmt', '--', '--check']);
  run(process.execPath, ['scripts/check-gateway-api-closure.mjs', '--root', '.']);
  log('local gates passed');
}

function getRelease(tag) {
  const result = run('gh', ['release', 'view', tag, '--json', 'tagName,name,isDraft,isPrerelease,assets,url'], { capture: true, check: false });
  if (result.status !== 0) return null;
  return JSON.parse((result.stdout ?? '').trim());
}

function missingAssets(expected, release) {
  const present = new Set((release?.assets ?? []).map((asset) => asset.name));
  return {
    tarballs: expected.tarballs.filter((name) => !present.has(name)),
    sidecars: expected.sidecars.filter((name) => !present.has(name)),
  };
}

function dispatchWorkflow({ version, oemDomain, onlyPlatform, deploymentProfile }) {
  log(`dispatching ${WORKFLOW_FILE} (tag=main, package_version=${version}, oem_domain=${oemDomain}, platform=${onlyPlatform})`);
  run('gh', [
    'workflow', 'run', WORKFLOW_FILE, '--ref', 'main',
    '-f', 'tag=main',
    '-f', `package_version=${version}`,
    '-f', `deployment_profile=${deploymentProfile}`,
    '-f', 'runtime_target=server',
    '-f', `platform=${onlyPlatform}`,
    '-f', 'architecture=all',
    '-f', 'profile=server',
    '-f', 'variant=all',
    '-f', 'format=tar.gz',
    '-f', `oem_domain=${oemDomain}`,
    '-f', 'deploy=false',
  ]);
}

function findDispatchedRun(headSha) {
  const runs = captureJson('gh', [
    'run', 'list', '--workflow', WORKFLOW_FILE, '--branch', 'main', '--limit', '10',
    '--json', 'databaseId,headSha,status,conclusion,createdAt,url,event',
  ]) ?? [];
  return runs.find((entry) => entry.headSha === headSha && entry.event === 'workflow_dispatch') ?? null;
}

async function waitForRun(runId, options) {
  const deadline = Date.now() + options.timeoutMinutes * 60_000;
  let lastState = '';
  for (;;) {
    const runInfo = captureJson('gh', ['run', 'view', String(runId), '--json', 'status,conclusion,url,jobs']);
    const jobs = (runInfo.jobs ?? []).map((job) => `${job.name}=${job.status}${job.conclusion ? `/${job.conclusion}` : ''}`).join(' ');
    const state = `${runInfo.status}/${runInfo.conclusion ?? ''} ${jobs}`;
    if (state !== lastState) {
      log(`run ${runId} ${runInfo.status}${runInfo.conclusion ? ` (${runInfo.conclusion})` : ''}: ${jobs}`);
      lastState = state;
    }
    if (runInfo.status === 'completed') return runInfo;
    if (Date.now() > deadline) throw new Error(`timed out after ${options.timeoutMinutes}m waiting for run ${runId} (${runInfo.url})`);
    await sleep(options.pollSeconds);
  }
}

function printFailedLogs(runId) {
  const dir = mkdtempSync(path.join(tmpdir(), 'workflow-release-'));
  const logPath = path.join(dir, `run-${runId}-failed.log`);
  const result = run('gh', ['run', 'view', String(runId), '--log-failed'], { capture: true, check: false });
  const text = `${result.stdout ?? ''}\n${result.stderr ?? ''}`;
  const tail = text.split('\n').slice(-200).join('\n');
  writeFileSync(logPath, text);
  console.error(tail);
  log(`full failed-job log saved to ${logPath}`);
  return logPath;
}

function reconcileMissingAssets({ tag, expected, release, candidateRunIds }) {
  const missing = missingAssets(expected, release);
  if (missing.tarballs.length === 0) return missing;
  const wanted = new Set(missing.tarballs);
  for (const runId of candidateRunIds) {
    if (wanted.size === 0) break;
    log(`reconciling missing assets from successful run ${runId}: ${[...wanted].join(', ')}`);
    const dir = mkdtempSync(path.join(tmpdir(), 'workflow-release-assets-'));
    try {
      run('gh', ['run', 'download', String(runId), '--dir', dir], { capture: true, check: false });
      const found = spawnSync('find', [dir, '-type', 'f'], { encoding: 'utf8' }).stdout ?? '';
      for (const entry of found.split('\n').filter(Boolean)) {
        if (wanted.size === 0) break;
        const base = path.basename(entry);
        const owner = [...wanted].find((name) => base === name || base.startsWith(`${name}.`));
        if (owner) {
          log(`uploading ${base} to release ${tag}`);
          run('gh', ['release', 'upload', tag, entry, '--clobber']);
          if (base === owner) wanted.delete(owner);
        }
      }
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  }
  return missingAssets(expected, getRelease(tag));
}

function finalizeRelease({ tag, version, expected, workflowConfig }) {
  const manifest = readJson('agent.app.config.json');
  const note = (manifest?.release?.notes ?? []).find(
    (entry) => normalizePackageVersion(entry?.version) === normalizePackageVersion(version),
  ) ?? null;
  const notesDir = mkdtempSync(path.join(tmpdir(), 'workflow-release-notes-'));
  try {
    const notesPath = path.join(notesDir, 'release-notes.md');
    writeFileSync(notesPath, renderReleaseNotes({ tag, version, note, workflowConfig }));
    run('gh', ['release', 'edit', tag, '--title', tag, '--notes-file', notesPath, '--draft=false', '--prerelease=false']);
  } finally {
    rmSync(notesDir, { recursive: true, force: true });
  }
  const release = getRelease(tag);
  const missing = missingAssets(expected, release);
  log(`release ${tag}: ${release?.url ?? 'unknown url'}`);
  for (const asset of release?.assets ?? []) {
    log(`  asset ${asset.name} (${asset.size} bytes${asset.digest ? `, ${asset.digest}` : ''})`);
  }
  if (missing.tarballs.length > 0) {
    throw new Error(`release ${tag} is missing expected packages: ${missing.tarballs.join(', ')}`);
  }
  if (missing.sidecars.length > 0) {
    warn(`release ${tag} is missing sidecar evidence: ${missing.sidecars.join(', ')}`);
  }
  return release;
}

async function main() {
  const options = parseArgs();
  if (options.help) {
    console.log([
      'Usage: node scripts/workflow_release_packages.mjs --oem-domain <domain> [options]',
      '',
      'Options:',
      '  --version <semver>        Package version (default: agent.app.config.json release.currentVersion)',
      '  --bump <patch|minor|major>  Bump version carriers, then exit (add --bump-commit to commit+push and continue)',
      '  --summary <text>          Summary for the bumped manifest note',
      '  --run-id <id>             Wrap/track an existing workflow run instead of dispatching',
      '  --from-run <id,id>        Earlier successful runs to reconcile missing assets from',
      '  --only <platform>         Platform filter for dispatch (default all)',
      '  --dry-run                 Print the resolved plan without mutations',
      '  --skip-local-gates        Skip workflow validate / cargo fmt / API closure',
      '  --no-watch                Dispatch and print the run URL without waiting',
      '  --no-rerun-failed         Do not auto-rerun failed jobs when no code changed',
      '  --poll-seconds <n>        Watch poll interval (default 30)',
      '  --timeout-minutes <n>     Watch timeout (default 300)',
    ].join('\n'));
    return 0;
  }
  if (!['patch', 'minor', 'major', ''].includes(options.bump)) {
    throw new Error(`--bump must be patch|minor|major, got '${options.bump}'`);
  }

  const oemDomain = options.oemDomain || defaultOemDomain();
  const { catalog, bindings } = loadOemBindings();
  const binding = resolveOemBindingByDomain(catalog, bindings, oemDomain);
  const bindingKey = binding.key;
  const workflowConfig = readJson('agent.workflow.json');
  const manifest = readJson('agent.app.config.json');

  let version = normalizePackageVersion(options.version || manifest?.release?.currentVersion);
  let bumpFiles = null;
  if (options.bump) {
    const bumped = applyBump({ kind: options.bump, summary: options.summary, dryRun: options.dryRun });
    version = bumped.newVersion;
    bumpFiles = bumped.files;
    if (options.dryRun) {
      console.log(JSON.stringify({ dryRun: true, oemDomain, bindingKey, version, tag: `${bindingKey}-v${version}` }, null, 2));
      return 0;
    }
    if (!options.bumpCommit) {
      log('version bumped in working tree; review, commit and push, then rerun without --bump');
      return 3;
    }
  }

  const tag = `${bindingKey}-v${version}`;
  const expected = expectedPackageAssets(workflowConfig, version);
  const plan = {
    bindingKey, expectedTarballs: expected.tarballs, oemDomain, tag, version,
  };
  if (options.dryRun) {
    console.log(JSON.stringify({ dryRun: true, plan }, null, 2));
    return 0;
  }
  log(`OEM domain=${oemDomain} binding=${bindingKey} version=${version} tag=${tag}`);

  const existing = getRelease(tag);
  if (existing && options.onlyPlatform === 'all' && !options.runId) {
    const missing = missingAssets(expected, existing);
    if (missing.tarballs.length === 0) {
      log(`release ${tag} already exists with every expected package; finalizing notes only (no redispatch)`);
      finalizeRelease({ tag, version, expected, workflowConfig });
      return 0;
    }
    log(`release ${tag} exists but is missing: ${missing.tarballs.join(', ')}; continuing to reconcile`);
  }

  if (bumpFiles && options.bumpCommit) {
    // Bump was requested together with commit: the tree is intentionally
    // dirty with exactly the bump carriers. Commit+push them first, then
    // hold the dispatch to the usual clean-synced-main precondition.
    const dirtyFiles = captureText('git', ['status', '--porcelain'])
      .split('\n').filter(Boolean).map((line) => line.slice(3).trim());
    const allowed = new Set(Object.keys(bumpFiles));
    const unexpected = dirtyFiles.filter((file) => !allowed.has(file));
    if (unexpected.length > 0) {
      throw new Error(`--bump-commit requires a tree dirty only in bump carriers; unexpected: ${unexpected.join(', ')}`);
    }
    commitAndPushBump(version, bumpFiles);
  }

  if (!options.skipLocalGates) runLocalGates();
  assertCleanSyncedMain();

  const runIds = [...options.fromRun];
  let runId = options.runId ? Number(options.runId) : null;
  if (!runId) {
    dispatchWorkflow({ version, oemDomain, onlyPlatform: options.onlyPlatform, deploymentProfile: options.deploymentProfile });
    let dispatched = null;
    for (let attempt = 0; attempt < 12 && !dispatched; attempt += 1) {
      await sleep(Math.min(5 + attempt * 5, 30));
      dispatched = findDispatchedRun(captureText('git', ['rev-parse', 'HEAD']));
    }
    if (!dispatched) throw new Error('workflow dispatched but its run could not be located via gh run list');
    runId = dispatched.databaseId;
    log(`workflow run ${runId}: ${dispatched.url}`);
  }
  runIds.push(runId);
  if (!options.watch) {
    log(`watch the run with: gh run watch ${runId} --exit-status`);
    return 0;
  }

  let reruns = 0;
  for (;;) {
    const outcome = await waitForRun(runId, options);
    if (outcome.conclusion === 'success') break;
    log(`run ${runId} concluded ${outcome.conclusion ?? outcome.status}`);
    printFailedLogs(runId);
    const headNow = captureText('git', ['rev-parse', 'HEAD']);
    const runHead = captureJson('gh', ['run', 'view', String(runId), '--json', 'headSha'])?.headSha;
    if (options.autoRerunFailed && reruns < options.maxReruns && headNow === runHead) {
      reruns += 1;
      log(`no code changed since run ${runId}; rerunning only failed jobs (${reruns}/${options.maxReruns})`);
      run('gh', ['run', 'rerun', String(runId), '--failed']);
      continue;
    }
    if (headNow !== runHead) {
      log('main has moved since this run started; fix forward, commit+push, then rerun this script (it will not redispatch packages already present on the release)');
    }
    return 2;
  }

  let release = getRelease(tag);
  if (!release) {
    // The aggregate publish job creates the release tag from the default
    // branch head; allow propagation, then reconcile if needed.
    for (let attempt = 0; attempt < 6 && !release; attempt += 1) {
      await sleep(10);
      release = getRelease(tag);
    }
  }
  if (!release) throw new Error(`run ${runId} succeeded but release ${tag} was not created`);
  const missing = reconcileMissingAssets({ tag, expected, release, candidateRunIds: runIds });
  if (missing.tarballs.length > 0) {
    warn(`assets still missing after reconciliation: ${missing.tarballs.join(', ')}`);
  }
  finalizeRelease({ tag, version, expected, workflowConfig });
  log(`workflow release complete: ${tag} (run ${runId})`);
  return 0;
}

const invokedDirectly = process.argv[1]
  && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (invokedDirectly) {
  main()
    .then((code) => { process.exitCode = code; })
    .catch((error) => {
      console.error(`[workflow_release_packages] ERROR ${error.message}`);
      process.exitCode = 1;
    });
}
