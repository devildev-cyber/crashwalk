// Feasibility probe: break an unmodified worker at every step it takes outside its own process.
//
// The worker reaches PostgreSQL and a fake payment provider through this program. Each request it sends
// is one step. For every step there are two runs on a fresh database: in one the worker is killed after
// the step took effect, in the other the reply is lost and the worker keeps running. Then the job is
// delivered again without faults, and the outcome is checked.
//
// Run:  PG_BIN=/path/to/postgres/bin node probe.mjs [worker ...]
import { execFileSync, spawn } from 'node:child_process';
import { mkdtempSync, readdirSync, rmSync } from 'node:fs';
import http from 'node:http';
import net from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import pg from 'pg';

const here = import.meta.dirname;
const bin = (name) => (process.env.PG_BIN ? join(process.env.PG_BIN, name) : name);
const listen = (server) => new Promise((done) => server.listen(0, '127.0.0.1', () => done(server.address().port)));

const SCHEMA = `
  CREATE TABLE orders (id int PRIMARY KEY, status text NOT NULL, total int NOT NULL);
  CREATE TABLE outbox (order_id int PRIMARY KEY, sent boolean NOT NULL DEFAULT false);
  INSERT INTO orders VALUES (1, 'pending', 4200);`;

/** Read PostgreSQL messages from a stream. The first client message has no type byte. */
function messageReader(onMessage, startup) {
  let buffer = Buffer.alloc(0);
  return (chunk) => {
    buffer = Buffer.concat([buffer, chunk]);
    for (;;) {
      const head = startup ? 0 : 1;
      if (buffer.length < head + 4) return;
      const size = head + buffer.readInt32BE(head);
      if (buffer.length < size) return;
      const type = startup ? 'startup' : String.fromCharCode(buffer[0]);
      startup = false;
      onMessage(type, buffer.subarray(0, size));
      buffer = buffer.subarray(size);
    }
  };
}

function sqlOf(type, message) {
  if (type === 'Q') return message.subarray(5, -1).toString();
  const start = message.indexOf(0, 5) + 1; // Parse: skip the statement name
  return message.subarray(start, message.indexOf(0, start)).toString();
}

/** Run the job once, with at most one fault. */
async function attempt(worker, database, socketDir, provider, fault) {
  const steps = [];
  let child;
  const hits = (text) => {
    steps.push(text);
    return fault && steps.length - 1 === fault.step ? fault.kind : null;
  };

  const dbProxy = net.createServer((client) => {
    const server = net.connect(join(socketDir, '.s.PGSQL.5432'));
    let text = '';
    let action = null;
    let blocked = false;
    client.on('data', messageReader((type, message) => {
      if (type === 'Q' || type === 'P') text = sqlOf(type, message);
      if (type === 'Q' || type === 'S') action = hits(text);
      server.write(message);
    }, true));
    server.on('data', messageReader((type, message) => {
      if (action) blocked = true; // PostgreSQL did the work, but the worker never hears about it
      if (!blocked) client.write(message);
      if (blocked && type === 'Z') {
        if (action === 'kill') child.kill('SIGKILL');
        client.destroy();
        server.destroy();
      }
    }, false));
    client.on('close', () => server.destroy());
    server.on('close', () => client.destroy());
    client.on('error', () => {});
    server.on('error', () => {});
  });

  const api = http.createServer((request, response) => {
    let body = '';
    request.on('data', (part) => { body += part; });
    request.on('end', () => {
      const action = hits(`POST ${request.url}`);
      const key = request.headers['idempotency-key'];
      if (!key || !provider.some((e) => e.key === key)) provider.push({ url: request.url, key });
      if (action === 'kill') child.kill('SIGKILL');
      if (action) request.socket.destroy();
      else response.end('{}');
    });
  });

  const [dbPort, apiPort] = await Promise.all([listen(dbProxy), listen(api)]);
  const runtime = worker.endsWith('.py') ? process.env.PYTHON ?? 'python3' : process.execPath;
  child = spawn(runtime, [join(here, 'workers', worker)], {
    stdio: 'ignore',
    env: {
      PATH: process.env.PATH, ORDER_ID: '1',
      DATABASE_URL: `postgres://postgres@127.0.0.1:${dbPort}/${database}?sslmode=disable`,
      PROVIDER_URL: `http://127.0.0.1:${apiPort}`,
    },
  });
  const timer = setTimeout(() => child.kill('SIGKILL'), 10_000);
  const code = await new Promise((done) => child.on('exit', (exit, signal) => done(signal ?? exit)));
  clearTimeout(timer);
  api.closeAllConnections();
  dbProxy.close();
  api.close();
  return { steps, code };
}

let serial = 0;
async function scenario(admin, worker, socketDir, fault) {
  const database = `run_${serial++}`;
  await admin.query(`CREATE DATABASE ${database} TEMPLATE sample STRATEGY file_copy`);
  const provider = [];
  const first = await attempt(worker, database, socketDir, provider, fault);
  // A fault that never fired would look like a pass.
  if (fault && first.steps.length <= fault.step) throw new Error(`${worker}: step ${fault.step} was never reached`);
  if (fault?.kind === 'kill' && first.code !== 'SIGKILL') throw new Error(`${worker}: not killed at ${fault.step}`);
  const second = await attempt(worker, database, socketDir, provider, null);
  const db = new pg.Client({ host: socketDir, user: 'postgres', database });
  await db.connect();
  const { rows: [order] } = await db.query('SELECT status FROM orders WHERE id = 1');
  await db.end();
  await admin.query(`DROP DATABASE ${database} WITH (FORCE)`);
  const count = (url) => provider.filter((e) => e.url === url).length;
  const problems = [];
  if (count('/charges') !== 1) problems.push(`charged ${count('/charges')} times`);
  if (order.status !== 'paid') problems.push(`order stuck as '${order.status}'`);
  if (count('/receipts') !== 1) problems.push(`${count('/receipts')} receipts sent`);
  if (second.code !== 0) problems.push(`the retry failed (${second.code})`);
  return { fault, steps: first.steps, problems };
}

const root = mkdtempSync(join(tmpdir(), 'cw-'));
const data = join(root, 'data');
try {
  execFileSync(bin('initdb'), ['-D', data, '-U', 'postgres', '-A', 'trust', '-N'], { stdio: 'ignore' });
  execFileSync(bin('pg_ctl'), ['-D', data, '-w', '-l', join(root, 'log'), '-o',
    `-c listen_addresses='' -c unix_socket_directories='${root}' -c fsync=off`, 'start'], { stdio: 'ignore' });
  const connect = async (database) => {
    const db = new pg.Client({ host: root, user: 'postgres', database });
    await db.connect();
    return db;
  };
  const admin = new pg.Pool({ host: root, user: 'postgres', database: 'postgres', max: 4 });
  await admin.query('CREATE DATABASE sample');
  const sample = await connect('sample');
  await sample.query(SCHEMA);
  await sample.end();

  const all = readdirSync(join(here, 'workers')).filter((f) => /\.(mjs|py)$/.test(f) && f !== 'common.mjs').sort();
  for (const worker of process.argv.length > 2 ? process.argv.slice(2) : all) {
    const started = performance.now();
    const clean = await scenario(admin, worker, root, null);
    if (clean.problems.length) throw new Error(`${worker} fails without faults: ${clean.problems}`);
    const faults = clean.steps.flatMap((_, step) => ['kill', 'lose reply'].map((kind) => ({ step, kind })));
    const results = [];
    const lane = async () => {
      for (let fault = faults.shift(); fault; fault = faults.shift()) {
        results.push(await scenario(admin, worker, root, fault));
      }
    };
    await Promise.all([lane(), lane(), lane(), lane()]);
    results.sort((a, b) => a.fault.step - b.fault.step || (a.fault.kind < b.fault.kind ? -1 : 1));
    const bad = results.filter((r) => r.problems.length);
    const seconds = ((performance.now() - started) / 1000).toFixed(1);
    console.log(`\n${worker}: ${clean.steps.length} steps, ${results.length} faults, ${bad.length} break it (${seconds}s)`);
    for (const { fault, problems } of bad) {
      console.log(`  ${fault.kind} after step ${fault.step + 1}  ${clean.steps[fault.step]}\n      ${problems.join('; ')}`);
    }
  }
  await admin.end();
} finally {
  try { execFileSync(bin('pg_ctl'), ['-D', data, '-m', 'immediate', 'stop'], { stdio: 'ignore' }); } catch { /* never started */ }
  rmSync(root, { recursive: true, force: true });
}
