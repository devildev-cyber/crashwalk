# Semantics

## Terms

- **Step:** one request the service sends outside its own process, such as a SQL statement or an HTTP call.
- **Fault:** something that goes wrong at one step.
- **Delivery:** one attempt to run the job. After a fault the job is delivered again.
- **Scenario:** a fresh world, a list of faults, and the deliveries that follow.
- **Invariant:** something that must be true at the end, such as "each order is charged exactly once".

## Faults

| Fault | What happens | Real cause |
|---|---|---|
| Kill | The step takes effect, then the process gets `SIGKILL` | Deploy, out of memory, lost machine |
| Lost reply | The step takes effect, the connection drops, the process lives | Network failure, timeout |
| Duplicate | The same job is delivered twice | Queues and webhooks that promise "at least once" |
| Pause | The process freezes, another worker takes over, then the first one wakes up | Long GC pause, suspended machine |

The prototype implements the first two.

## Why killing after each step is enough

Between two steps, only the process's own memory changes, and a kill erases that. Dying just before step 5
therefore leaves the same world as dying just after step 4. The only extra case is dying before step 1, which
is the same as a late delivery.

This argument fails when the service changes something Crashwalk cannot see, such as a local file or a
connection that bypasses the proxy. Crashwalk must detect and report what it can of this.

## What a pass means

A pass means: for this job, this starting data and these faults, every listed step was tested and every
invariant held. It is not proof that the service is correct for other inputs.

## Rules

1. **Record the steps first.** A run without faults lists the steps. If it breaks an invariant, stop there.
2. **Check that the fault fired.** Otherwise a changed step order would look like a pass.
3. **Open transactions roll back when the process dies.** PostgreSQL may take a moment to notice. Wait until the
   old session is gone before the next delivery, and test the overlap separately.
4. **A lost reply to `COMMIT` is its own case.** The work is saved but the service believes it failed.
5. **Failing loudly is acceptable, staying stuck is not.** After the last delivery, unfinished work is a failure.
6. **Group failures by cause.** Eight failures with one missing key are one bug, shown once with its steps.

## Open decisions

- **How to identify a step when requests run in parallel.** Position changes between runs. Alternatives are the
  request's content plus how often it has occurred, or forcing one order.
- **How strict the fake API is.** Real providers reject a reused key with a different body, and keys expire.
- **Who retries.** Crashwalk can deliver the job again itself, or start the service and let its own recovery run.
