# Roadmap

## Baseline: a small tool that works (done, version 0.1.0)

**B0. Skeleton.** Cargo workspace, the PostgreSQL and HTTP proxies without faults, cleanup that survives Ctrl-C.
*Done when* the sample services behave the same through the proxies as without them.

**B1. Kill and lost reply.** Record the steps, run every single fault, deliver again, check SQL invariants.
*Done when* the command line gives the same findings as the prototype for all five workers.

**B2. Project file and replay.** `crashwalk.toml`, stateful fake APIs with idempotency keys, a replay command for
every failure.

**B3. Timeline.** A web page showing both deliveries side by side and the step where the outcome was decided.
*Done when* someone who did not write the service can explain the double charge from the page alone.

## Milestones (not started)

**M1. Long-running services.** Test a real server with a queue consumer or a webhook endpoint, not a program that
runs once. Several jobs, a connection pool, background timers.
*Hard part:* knowing which step belongs to which job, and when the service has finished.
*Done when* a sample shop with an API, a worker and an outbox is tested as one system.

**M2. Faults during recovery.** Crash, then crash again while recovering.
*Hard part:* the number of scenarios. Skip those that reach a world already seen, and prove that this is safe.
*Done when* two-fault exploration of the sample shop finishes in under a minute and finds the same failures as
running everything.

**M3. The worker that comes back.** Freeze a worker, let its lock expire, let another worker finish the job, then
wake the first one.
*Hard part:* locks that expire need control over time without changing the service.
*Done when* Crashwalk breaks a lock that has no fencing token and passes one that has.

**M4. Duplicate and reordered events.** "Payment refunded" arrives before "payment completed".
*Hard part:* deciding which orders are realistic, so that reports contain bugs and not noise.

**M5. Causes, not symptoms.** Group failures, shrink each to the fewest steps, and name the pattern: key changes
between attempts, work saved before it was done, message sent outside the transaction.
*Hard part:* a wrong explanation is worse than none, so each one needs a test that confirms it.

**M6. More systems.** Redis, and a second database, so that locks and caches can disagree with PostgreSQL.
*Hard part:* one model of steps and faults that fits all of them.

**M7. Fast enough for every pull request.** Test only the steps affected by a change, and compare with the main
branch.
*Hard part:* deciding what is unaffected without reading the service's code.

**M8. Whole workflows.** Several services that call each other, with a crash in any of them.

M1 comes first because real services keep running. After that the order is open.

## Out of scope

- Failures inside PostgreSQL itself, such as lost disks or replication.
- Load testing.
- Production systems. Crashwalk only runs against local, disposable data.
