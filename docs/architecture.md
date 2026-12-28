# Architecture

```text
             crashwalk run
                  |
   explorer: record the steps, run every fault, judge the results
                  |
   supervisor: start, kill, time limits, deliver again, clean up
                  |
            your service  (unmodified, any language)
              /        \
   PostgreSQL proxy    HTTP proxy and fake APIs
          |                   |
     PostgreSQL         recorded effects
              \        /
        invariants, then report and timeline
```

## Components

| Part | Job |
|---|---|
| `crates/proxy` | Understands the PostgreSQL protocol and HTTP well enough to find steps and apply faults. Contains the fake APIs. |
| `crates/supervisor` | Process groups, signals, time limits, the folder of a run, and cleanup after killed runs. |
| `crates/world` | A private PostgreSQL server, a fresh database per scenario, and the invariants. |
| `crates/explore` | Reads the project file, records the job, runs the scenarios in parallel and writes the report. |
| `crates/cli` | `run`, `replay`, `serve`. Text, JSON and JUnit output. Contains the built page. |
| `web/` | React and TypeScript. A timeline of each delivery, showing the step where things went wrong. |
| `samples/` | Small services with known bugs, and a careful version that must pass. |
| `experiments/` | The prototype. It is not part of the product. |

## The life of a run

1. A folder `crashwalk-<user id>/run-<id>` in the temporary folder holds everything. Its lock file tells a running
   Crashwalk from one that was killed.
2. PostgreSQL starts in that folder and listens only on a Unix socket there. The setup files run once in a template
   database, and each scenario gets a copy.
3. For each delivery, the PostgreSQL proxy and each fake API open a new port on the loopback address. The service
   starts in its own process group with only the environment from the project file.
4. Every request passes the **gate**, which counts it, holds the reply at the chosen step, and asks for the kill.
5. When the service has ended, Crashwalk waits until PostgreSQL has closed its sessions, then delivers again or
   checks the invariants.
6. At the end, and on Ctrl-C, SIGTERM and SIGHUP, the processes stop and the folder goes. After a SIGKILL nothing can
   clean up, so the next run does. It stops only processes that carry the id of the dead run in their environment or
   work inside its folder.

## What passes the proxy

- The proxy forwards bytes unchanged. It reads the simple and the extended protocol, including pipelines, and does
  not need to understand values.
- **Encryption requests** (TLS and GSS) are declined, as a server without encryption does. Drivers then go on without
  it, unless they are told to insist.
- **Cancel requests** are forwarded, with the key that the server gave.
- **`COPY`** passes in both directions. Replication connections and the old function-call message are refused with
  an error that names them, and the scenario counts as not tested.
- **HTTPS** cannot be read, so a request for a tunnel is refused with a message that says which address to use.

## Why Rust and TypeScript

- The proxy handles binary protocols, many connections and exact timing between a reply and a kill.
- One binary can be added to any project, whatever its language.
- A timeline of processes, database and API calls is much easier to read as a picture.

## Testing

- **Known bugs:** each broken sample must fail at an exact list of steps, and the careful one nowhere.
- **Protocol:** the proxy without faults must be invisible. Compare results with a direct connection. Split the
  messages at every byte.
- **Cleanup:** end the program in every way there is, and look for processes and folders that stayed.
- **The page:** a real browser opens the real report of a sample.
- **Skipping** (from M2): run everything without skipping and compare. Skipping must never hide a failure.

## Rules for the code

- The service under test is never modified and never loads our code. Samples are ordinary programs without hints for
  the tool.
- Every scenario starts from a fresh database and fresh APIs.
- A scenario that is skipped needs a reason, and the report shows it.
- Match protocol and fault enums completely, without a `_` arm, so that a new kind cannot be forgotten.
- A finding must be true. If the program is not sure, it reports "not tested" and says why.
- When a sample gives an unexpected result, find the reason. The expected lists change only if the sample changes.
- When a rule in [semantics.md](semantics.md) turns out to be wrong, change the document first and write down why.
- `unwrap`, `expect` and `panic!` are not allowed outside tests, and neither is `unsafe`.
- Everything that starts a process must be able to stop it, also after an error.
- Step ids and the report format are read by saved commands and files. A change to either needs a new `format`
  number or a new kind of id.
- The types in `web/src/types.ts` are written by hand after `crates/explore/src/report.rs`. Change both together;
  the browser test uses a real report.
- Run `scripts/check.sh` before every commit.

## Known technical risks

- **HTTPS APIs.** The service must allow its API address to be changed. Services with a fixed address need
  another way in.
- **Number of scenarios.** The prototype ran 18 faults in about 3 seconds. Two faults in a row on the same
  service is up to 324 scenarios, or about a minute. Three needs skipping to be practical (see M2).
