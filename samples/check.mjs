// Explore every sample and compare the findings with the known ones, step by step. Then run the
// replay command of every kind of failure and see that it shows the same failure.
//
//   node samples/check.mjs [path to crashwalk]
import { spawn } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';

const root = resolve(import.meta.dirname, '..');
const program = resolve(process.argv[2] ?? join(root, 'target/debug/crashwalk'));
const LANES = 2;

const CHARGED = 'each order is charged exactly once';
const PAID = 'each order ends as paid';
const RECEIPT = 'each order gets exactly one receipt';

// For each sample, the number of steps, and which invariants break after which step. Both faults,
// a kill and a lost reply, must break the same ones.
const EXPECTED = {
  careful: { steps: 9, broken: {} },
  'claim-first': { steps: 4, broken: { 1: [CHARGED, PAID, RECEIPT], 2: [PAID, RECEIPT], 3: [RECEIPT] } },
  'fresh-key': { steps: 9, broken: { 2: [CHARGED], 3: [CHARGED], 4: [CHARGED], 5: [CHARGED] } },
  naive: { steps: 4, broken: { 2: [CHARGED], 3: [RECEIPT] } },
  'python-naive': { steps: 4, broken: { 2: [CHARGED], 3: [RECEIPT] } },
};

const start = (command, args, options) =>
  new Promise((done, fail) => {
    const child = spawn(command, args, { cwd: root, stdio: ['ignore', 'pipe', 'pipe'], ...options });
    let output = '';
    child.stdout.on('data', (text) => (output += text));
    child.stderr.on('data', (text) => (output += text));
    child.on('error', fail);
    child.on('close', (code) => done({ code, output }));
  });

const mistakes = [];
const same = (what, found, wanted) => {
  const [a, b] = [JSON.stringify(found), JSON.stringify(wanted)];
  if (a !== b) mistakes.push(`${what}\n    found:  ${a}\n    wanted: ${b}`);
};

const folder = mkdtempSync(join(tmpdir(), 'cws-'));
for (const [signal, code] of [['SIGINT', 130], ['SIGTERM', 143]]) {
  process.on(signal, () => {
    rmSync(folder, { recursive: true, force: true });
    process.exit(code);
  });
}
try {
  const replays = [];
  for (const [name, { steps, broken }] of Object.entries(EXPECTED)) {
    const file = join(folder, `${name}.json`);
    const args = ['run', '-c', `samples/checkout/${name}.toml`, '--lanes', String(LANES), '--json', file];
    const { code, output } = await start(program, args);
    if (code !== 0 && code !== 1) throw new Error(`${name} ended with ${code}\n${output}`);
    const report = JSON.parse(readFileSync(file, 'utf8'));
    const wanted = [];
    for (let step = 1; step <= steps; step++) {
      for (const kind of ['kill', 'lose-reply']) wanted.push([step, kind, broken[step] ?? []]);
    }
    const found = report.scenarios.map((s) => [s.step_number, s.fault.kind, s.broken.map((b) => b.invariant)]);
    same(`${name}: findings`, found, wanted);
    same(`${name}: exit code`, code, Object.keys(broken).length ? 1 : 0);
    same(`${name}: untested`, report.scenarios.filter((s) => s.verdict === 'untested').map((s) => s.problem), []);
    const failures = report.scenarios.filter((s) => s.verdict === 'broken');
    same(`${name}: failures that did not repeat`, failures.filter((s) => !s.repeated).map((s) => s.replay), []);
    const seen = new Set();
    for (const failure of failures) {
      const invariants = failure.broken.map((b) => b.invariant);
      const sort = `${failure.fault.kind} ${invariants}`;
      if (!seen.has(sort)) replays.push({ command: failure.replay, invariants });
      seen.add(sort);
    }
    console.log(`${name}: ${steps} steps, ${report.scenarios.length} faults, ${failures.length} break it (${report.seconds} s)`);
  }

  const total = replays.length;
  const lane = async () => {
    for (let next = replays.shift(); next; next = replays.shift()) {
      // The command is used exactly as it is printed, through a shell.
      const { code, output } = await start('sh', ['-c', next.command]);
      same(`${next.command}: exit code`, code, 1);
      for (const invariant of next.invariants) {
        if (!output.includes(invariant)) mistakes.push(`${next.command} does not mention '${invariant}':\n${output}`);
      }
    }
  };
  await Promise.all(Array.from({ length: LANES }, lane));
  console.log(`${total} replay commands were run`);
} finally {
  rmSync(folder, { recursive: true, force: true });
}

if (mistakes.length) {
  console.error(`\n${mistakes.join('\n')}`);
  process.exit(1);
}
console.log('Every sample gives the known findings.');
