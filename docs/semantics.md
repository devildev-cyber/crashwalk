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

Kill and lost reply are implemented. The other two belong to later milestones.

**What "takes effect" means.** For PostgreSQL, the server has answered the statement and is ready for the next one;
Crashwalk holds the answer back. For an API, the effect is recorded and the response is held back. Only then does
the fault happen. During a kill the connections stay silent until the process is dead, so the service never learns
that something went wrong. For a lost reply the connection is closed instead.

**`COPY FROM STDIN`** has two answers: an invitation to send the data, and the result. The invitation is let
through, because without it the step could never take effect. The fault holds back the result.

## Why killing after each step is enough

Between two steps, only the process's own memory changes, and a kill erases that. Dying just before step 5
therefore leaves the same world as dying just after step 4. The only extra case is dying before step 1, which
is the same as a late delivery.

This holds when requests are sent one after the other. If several are on their way at once, killing after one of
them says nothing certain about the others: they may or may not have taken effect.

This argument fails when the service changes something Crashwalk cannot see, such as a local file or a
connection that bypasses the proxy. Version 0.1.0 does not notice such changes. It only reports a job that takes no
step at all through Crashwalk.

## What a pass means

A pass means: for this job, this starting data and these faults, every listed step was tested and every
invariant held. It is not proof that the service is correct for other inputs.

## Rules

1. **Record the steps first, twice.** A run without faults lists the steps. If it breaks an invariant, stop there. If
   a second run takes different steps, stop too: a step that is not always there cannot be tested reliably.
2. **Check that the fault fired.** Otherwise a changed step order would look like a pass. A fault that did not fire
   makes the scenario "not tested", which is an error.
3. **Open transactions roll back when the process dies.** PostgreSQL may take a moment to notice. Wait until the
   old session is gone before the next delivery. Testing the overlap is separate work (M3).
4. **A lost reply to `COMMIT` is its own case.** The work is saved but the service believes it failed.
5. **Failing loudly is acceptable, staying stuck is not.** After the last delivery, unfinished work is a failure. So
   is a delivery that exceeds the time limit, and a last delivery that does not succeed.
6. **A job that reports success is not delivered again.** A queue would not do so either. Delivering it anyway would
   hide a service that swallows an error and reports success with work left undone.
7. **Break every failure twice.** A failing scenario runs a second time. If it does not fail in the same way, the
   report says so, because its replay command cannot be trusted.
8. **Group failures by cause.** Eight failures with one missing key are one bug, shown once with its steps. This is
   not implemented yet (M5): version 0.1.0 lists all eight.

## Which step is which

A step is identified by **its content and how often that content has occurred** in the delivery, not by its position.

- Requests that run in parallel change places from run to run. With positions, "step 5" could be another request
  the next time, and a replay command would test the wrong thing without saying so.
- For SQL, the content is the statement without literal values, comments and layout. For HTTP, it is the API, the
  method and the route. Parameters, bodies and keys are not part of it, because a value that is new on every attempt,
  such as a random key, must not make a step unrecognizable.
- `kill@8be54f5a.1` is a kill at the first occurrence of the content with the hash `8be54f5a`. A replay command
  keeps working when steps are added before or after. If the step is gone, the replay says so and lists the steps
  that exist now.

**An ambiguous step is an error, never a guess.** Crashwalk stops when it cannot know which occurrence is which:
the same content is on its way on two connections at once, or two occurrences swap their values between runs.

## How the fake APIs treat keys

They are **strict by default**. A known key with the same request gets the first answer again and has no new effect.
A known key with a **different** request is refused with 422, and has no effect.

- Large payment providers do the same. An API that quietly accepts the reuse would hide a real bug.
- **Keys do not expire.** Expiry depends on time, and a result that depends on time cannot be replayed. A retry
  after expiry is a different scenario from a retry after a crash, and needs its own fault.

## Who tries again

**Crashwalk delivers the job again itself.** It starts the same command once more after a fault.

- It is the promise that queues and webhooks make: at least one delivery, and another one after a failure. A job
  must survive it whatever system delivers it.
- It gives every scenario a clear end, so that "still unfinished" can be told from "not finished yet".

Letting a service recover on its own is a separate mode for services that keep running. It belongs to M1.
