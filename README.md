# Crashwalk

Crashwalk finds out what happens when your backend dies halfway through a job. It runs your real service,
stops it at **every** point where it touched the outside world, delivers the job again, and checks the result.

It finds bugs like these before your customers do:

- a customer is charged twice because the process died before saving the payment;
- an order stays in `charging` forever;
- the payment is saved but the receipt is never sent.

Your code does not change and needs no library. Crashwalk sits between the service and its database and APIs,
so the service can be written in any language.

## Example

This worker looks safe. It sends an idempotency key and saves its work in one transaction:

```js
await post('/charges', { orderId, amount }, randomUUID());
await db.query('BEGIN');
await db.query("UPDATE orders SET status = 'paid' WHERE id = $1", [orderId]);
await db.query('INSERT INTO outbox (order_id) VALUES ($1)', [orderId]);
await db.query('COMMIT');
```

Crashwalk finds that 8 of 18 faults charge the customer twice. This is the first of them:

```text
BROKEN  kill after step 2  POST /charges
    not true: each order is charged exactly once  [order=1 charges=2]
    replay: crashwalk replay -c samples/checkout/fresh-key.toml kill@8be54f5a.1
```

The timeline shows why. The second delivery sent a new key, so the provider saw a new charge:

![Both deliveries side by side: the first is killed after POST /charges, the second sends the same charge with another key](docs/screenshots/timeline.png)

With a key built from the order number, all 18 faults are survived.

## Quick start

On Linux x86-64, this installs Rust, Node.js, PostgreSQL and a Python environment into `.tools` inside this
folder. It changes nothing else on the machine, and every download is checked against a pinned hash.

```sh
scripts/install-tools.sh
source scripts/env.sh
npm ci --prefix web && npm run build --prefix web
npm ci --prefix samples
cargo build --release
export PATH="$PWD/target/release:$PATH"

crashwalk run -c samples/checkout/fresh-key.toml --json report.json
crashwalk serve report.json
```

The last command prints the address of the timeline. The page is part of the program, so build it first.

## Commands

| Command | What it does |
|---|---|
| `crashwalk run` | Records the job, then tests a kill and a lost reply at every step. |
| `crashwalk replay FAULT` | Runs one fault again. Every failure prints its replay command. |
| `crashwalk serve REPORT` | Shows a saved report in the browser, on this machine only. |

`run` and `replay` read `crashwalk.toml`, or the file given with `-c`. `--json FILE` saves the full report and
`--junit FILE` saves results for a CI system; `-` means standard output. `--lanes N` sets how many scenarios run
at the same time.

| Exit code | Meaning |
|---|---|
| 0 | Every fault was survived. |
| 1 | At least one fault broke an invariant. |
| 2 | Something could not be tested, or the project file is wrong. |
| 128 + signal | Interrupted. Everything Crashwalk started has been stopped. |

## The project file

```toml
name = "checkout"

[service]
command = ["node", "worker.mjs"]     # runs one job, then ends with code 0 if it succeeded

[service.env]                        # the whole environment, apart from PATH and LANG
DATABASE_URL = "${database.url}"
PROVIDER_URL = "${api.provider.url}"
ORDER_ID = "1"

[database]
setup = ["schema.sql"]               # tables and starting data

[[api]]
name = "provider"

[[api.route]]
method = "POST"
path = "/charges"
response = '{"id": "ch_{{effect}}"}'

[[invariant]]
name = "each order is charged exactly once"
sql = """
SELECT o.id, count(e.number) AS charges
FROM orders o
LEFT JOIN crashwalk.api_effects e ON e.path = '/charges' AND (e.body->>'orderId')::int = o.id
GROUP BY o.id HAVING count(e.number) <> 1"""
```

An invariant is a query that returns the rows that are wrong, so it must return none. The table
`crashwalk.api_effects` lists what the service made the APIs do: `number`, `api`, `method`, `path`, `key`, `body`
(JSON), `raw_body` (text) and `delivery`.

| Setting | Default | Meaning |
|---|---|---|
| `service.folder` | folder of the project file | Where the service runs |
| `service.time_limit_seconds` | 15 | A delivery that takes longer is stopped and reported |
| `service.retries` | 1 | How often a job that did not succeed is delivered again, 1 to 5 |
| `service.pass` | none | Variables to take over from your own environment |
| `api.key_header` | `Idempotency-Key` | The header that carries the idempotency key |
| `api.route.path` | | May contain parts such as `/charges/{id}` |
| `api.route.status`, `response` | 200, `{}` | The answer. `{{effect}}` becomes the number of the effect |
| `api.route.idempotency` | `optional` | `required` refuses requests without a key, `ignored` gives keys no meaning |
| `api.route.effect` | true, except for `GET` and `HEAD` | Whether a request changes something |

The other places are `${database.host}`, `.port`, `.name` and `.user`. Write `$${` for a plain `${`. Unknown
settings and impossible values are errors, all reported at once.

## Principles

1. **Real process, real database.** The service is killed with `SIGKILL`. PostgreSQL is not simulated.
2. **Every step, not random ones.** The report says which steps were tested. It never says "probably fine".
3. **Every failure replays.** A failure comes with one command that shows it again.
4. **A fault that never fired is an error, not a pass.**

## Known limits

Version 0.1.0 tests jobs that run once and end.

- **One program per job.** Servers, queue consumers and connection pools that stay open are not supported yet.
- **One fault per scenario.** A second crash during recovery is not tested.
- **PostgreSQL and plain HTTP only.** The service must accept an `http://` address for each API and connect to
  PostgreSQL without TLS. Replication connections and the old function-call message are refused by name.
- **Other effects are invisible.** Crashwalk does not see local files, or connections that do not use the addresses
  it gives. It does not notice them either, so a pass says nothing about them.
- **Ambiguous steps are errors.** If the same request is sent on two connections at once, there is no reliable way
  to say which is which, and Crashwalk reports that instead of guessing.
- **Failures are not grouped.** One missing key shows as eight failures.
- **The APIs are simple.** They remember effects and keys, and give one fixed answer per route.
- **Tested on Linux x86-64** with PostgreSQL 14, 16 and 18.

## Development

`scripts/check.sh` runs every check: format, lints, all tests, the samples with their exact expected findings, and
the page in a real browser. `scripts/check.sh rust` runs one part. The browser is Google Chrome; set
`CRASHWALK_BROWSER=chromium` to use the one from `npx playwright install chromium`.

### Building without internet access

`scripts/install-tools.sh` is optional. Without `.tools`, everything is taken from the machine:

- Rust 1.88 or newer with `cargo`; `clippy` and `rustfmt` for the checks. The checks are run with 1.101.0, and
  another version of clippy may have other opinions.
- Node.js 22 with `npm`.
- PostgreSQL 14 or newer. Crashwalk starts its own private server, so it needs the server programs, not a running
  server. Set `PG_BIN` to their folder, for example `export PG_BIN="$(pg_config --bindir)"`. The tests also use
  `psql` from there. PostgreSQL refuses to run as root, so use an ordinary user.
- Python 3 with `psycopg`, only for the Python sample:
  `python3 -m venv .tools/python && .tools/python/bin/pip install --require-hashes -r samples/requirements.txt`

`cargo`, `npm` and `pip` need a registry or a mirror of one, set in their usual configuration. All versions are
locked. Nothing is downloaded when Crashwalk runs.

## Status

Version 0.1.0. The baseline in the roadmap (B0 to B3) works. It gives the same findings for
the samples as the prototype in `experiments/`.

- [docs/semantics.md](docs/semantics.md): steps, faults and what a result means
- [docs/architecture.md](docs/architecture.md): components, technology and rules for the code
- [docs/roadmap.md](docs/roadmap.md): what comes next
