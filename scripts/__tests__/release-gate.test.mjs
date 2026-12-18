// Issue #1263: release gate for security-sensitive contract changes.
//
// These tests exercise scripts/release-gate.sh's control flow (scope check,
// fail-closed base handling, skip accounting) without needing a Rust
// toolchain: every real step is skipped through RELEASE_GATE_SKIP, which the
// gate reports as exit 2 rather than a pass.
//
// Run: node --test scripts/__tests__/release-gate.test.mjs
import { test } from 'node:test';
import assert from 'node:assert/strict';
import {
  readFileSync,
  writeFileSync,
  mkdtempSync,
  rmSync,
  existsSync,
} from 'node:fs';
import { spawnSync } from 'node:child_process';
import os from 'node:os';
import { fileURLToPath } from 'node:url';
import path from 'node:path';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..');
const SCRIPT = path.join(ROOT, 'scripts', 'release-gate.sh');
const STEPS = [
  'fmt',
  'clippy',
  'no-unwrap',
  'test',
  'wasm-build',
  'wasm-size',
  'access-matrix',
  'public-docs',
  'abi-drift',
  'release-manifest',
  'deploy-dry-run',
];

function runGate(env) {
  return spawnSync('bash', [SCRIPT], {
    cwd: ROOT,
    encoding: 'utf8',
    env: { ...process.env, ...env },
  });
}

// Absolute bash so the gate still launches when PATH is replaced by stubs.
const BASH_ABS = process.env.BASH || '/bin/bash';

// Build a temp bin dir of stub executables that shadow the real toolchain the
// gate shells out to. Everything exits 0 except `cargo`, whose behaviour is
// driven by STUB_FAIL so a single step can be forced to fail.
function makeStubBin() {
  const dir = mkdtempSync(path.join(os.tmpdir(), 'release-gate-stub-'));
  const passThrough = '#!/bin/sh\nexit 0\n';
  const cargoStub = [
    '#!/bin/sh',
    'if [ -n "${STUB_FAIL:-}" ] && [ "${1:-}" = "$STUB_FAIL" ]; then',
    "  echo \"stub cargo: forced failure for subcommand '$STUB_FAIL'\" >&2",
    '  exit 1',
    'fi',
    'exit 0',
    '',
  ].join('\n');
  for (const name of ['python3', 'node', 'npx', 'make', 'bash', 'git']) {
    writeFileSync(path.join(dir, name), passThrough, { mode: 0o755 });
  }
  writeFileSync(path.join(dir, 'cargo'), cargoStub, { mode: 0o755 });
  return dir;
}

// Run the gate with the stub dir prepended to PATH. The gate itself is
// launched through an absolute bash path since bare `bash` would hit the stub.
function runGateWithStubs(stubDir, extraEnv = {}) {
  const env = {
    ...process.env,
    PATH: `${stubDir}${path.delimiter}${process.env.PATH ?? ''}`,
    ...extraEnv,
  };
  const hasAbsBash = existsSync(BASH_ABS);
  return spawnSync(hasAbsBash ? BASH_ABS : '/usr/bin/env', hasAbsBash ? [SCRIPT] : ['bash', SCRIPT], {
    cwd: ROOT,
    encoding: 'utf8',
    env,
  });
}

test('every step is declared in the gate script', () => {
  const src = readFileSync(SCRIPT, 'utf8');
  for (const step of STEPS) {
    assert.match(src, new RegExp(`run_step ${step} `), `missing step ${step}`);
  }
});

test('Makefile defines each target once and exposes release-gate', () => {
  const makefile = readFileSync(path.join(ROOT, 'Makefile'), 'utf8').replace(/\r/g, '');
  const targets = [...makefile.matchAll(/^([A-Za-z0-9_-]+):(?!=)/gm)].map((m) => m[1]);
  const dupes = targets.filter((t, i) => targets.indexOf(t) !== i);
  assert.deepEqual(dupes, [], `duplicate Makefile targets: ${dupes.join(', ')}`);
  assert.match(makefile, /^release-gate:.*\n\tbash scripts\/release-gate\.sh$/m);
});

test('no contract changes against the base ref: gate is not required', () => {
  const r = runGate({ RELEASE_GATE_BASE: 'HEAD', RELEASE_GATE_FORCE: '0' });
  assert.equal(r.status, 0, r.stdout + r.stderr);
  assert.match(r.stdout, /gate not required/);
});

test('unknown base ref fails closed and runs the full gate', () => {
  const r = runGate({
    RELEASE_GATE_BASE: 'refs/heads/definitely-not-a-real-branch-1263',
    RELEASE_GATE_FORCE: '0',
    RELEASE_GATE_SKIP: STEPS.join(' '),
  });
  assert.match(r.stdout, /failing closed/);
  assert.equal(r.status, 2, 'all steps skipped must not report success');
});

test('skipped steps are reported and never count as a pass', () => {
  const r = runGate({ RELEASE_GATE_FORCE: '1', RELEASE_GATE_SKIP: STEPS.join(' ') });
  assert.equal(r.status, 2, r.stdout + r.stderr);
  for (const step of STEPS) {
    assert.match(r.stdout, new RegExp(`\\| ${step} \\| SKIPPED \\|`));
  }
  assert.doesNotMatch(r.stdout, /Release gate PASSED/);
});

test('clean run with a stubbed toolchain reports every step PASS and exits 0', (t) => {
  const bin = makeStubBin();
  t.after(() => rmSync(bin, { recursive: true, force: true }));

  const r = runGateWithStubs(bin, { RELEASE_GATE_FORCE: '1' });
  assert.equal(r.status, 0, r.stdout + r.stderr);
  for (const step of STEPS) {
    assert.match(r.stdout, new RegExp(`\\| ${step} \\| PASS \\|`), `step ${step} not PASS`);
  }
  assert.match(r.stdout, /Release gate PASSED/);
});

test('one required check fails: reported as FAIL, run continues, gate exits 1', (t) => {
  const bin = makeStubBin();
  t.after(() => rmSync(bin, { recursive: true, force: true }));

  const r = runGateWithStubs(bin, { RELEASE_GATE_FORCE: '1', STUB_FAIL: 'fmt' });
  assert.equal(r.status, 1, r.stdout + r.stderr);
  assert.match(r.stdout, /\| fmt \| FAIL \|/);
  // a failing step must not abort the run: other steps still report PASS
  assert.match(r.stdout, /\| clippy \| PASS \|/);
  assert.match(r.stdout, /Release gate FAILED/);
  assert.doesNotMatch(r.stdout, /Release gate PASSED/);
});

test('a required step cannot be silently skipped', (t) => {
  const bin = makeStubBin();
  t.after(() => rmSync(bin, { recursive: true, force: true }));

  const r = runGateWithStubs(bin, { RELEASE_GATE_FORCE: '1', RELEASE_GATE_SKIP: 'test' });
  assert.equal(r.status, 2, r.stdout + r.stderr);
  assert.match(r.stdout, /\| test \| SKIPPED \|/);
  assert.match(r.stdout, /Release gate INCOMPLETE/);
  assert.doesNotMatch(r.stdout, /Release gate PASSED/);
});

test('forced mode overrides the no-change short-circuit', (t) => {
  const bin = makeStubBin();
  t.after(() => rmSync(bin, { recursive: true, force: true }));

  const forced = runGateWithStubs(bin, { RELEASE_GATE_FORCE: '1' });
  assert.equal(forced.status, 0, forced.stdout + forced.stderr);
  assert.doesNotMatch(forced.stdout, /gate not required/);

  // Contrast: with no forced run and the base at HEAD there are no changes.
  const short = runGate({ RELEASE_GATE_BASE: 'HEAD', RELEASE_GATE_FORCE: '0' });
  assert.equal(short.status, 0, short.stdout + short.stderr);
  assert.match(short.stdout, /gate not required/);
});
