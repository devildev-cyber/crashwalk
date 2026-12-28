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

The prototype found that 8 of 18 faults charge the customer twice:

```text
kill after step 2  POST /charges
    charged 2 times
```

The retry makes a new key, so the payment provider sees a new charge. With a key built from the order number,
all 18 faults are survived.

## Principles

1. **Real process, real database.** The service is killed with `SIGKILL`. PostgreSQL is not simulated.
2. **Every step, not random ones.** The report says which steps were tested. It never says "probably fine".
3. **Every failure replays.** A failure comes with one command that shows it again.
4. **A fault that never fired is an error, not a pass.**

## Status

Design stage. `experiments/` holds a working prototype with four Node.js workers and one Python worker. It
needs Node.js, PostgreSQL, and Python with `psycopg`:

```sh
cd experiments && npm install
PG_BIN=/path/to/postgres/bin PYTHON=python3 node probe.mjs
```

- [docs/semantics.md](docs/semantics.md): steps, faults and what a result means
- [docs/architecture.md](docs/architecture.md): components and technology
- [docs/roadmap.md](docs/roadmap.md): the order of work
