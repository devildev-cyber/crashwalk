# Architecture

```text
             crashwalk run
                  |
   explorer: which scenarios to run, which to skip
                  |
   supervisor: fresh world, start, kill, pause, deliver again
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
| `crashwalk-proxy` | Understands the PostgreSQL protocol and HTTP well enough to find steps and apply faults. |
| `crashwalk-supervisor` | Process groups, signals, time limits, cleanup. |
| `crashwalk-world` | A fresh database per scenario, copied from a template, and fake APIs with state. |
| `crashwalk-explore` | Generates scenarios, skips equivalent ones, runs them in parallel, shrinks failures. |
| `crashwalk-cli` | `run`, `replay`, `serve`. Text, JSON and JUnit output. |
| `web/` | React and TypeScript. A timeline of each delivery, showing the step where things went wrong. |
| `samples/` | Small services with known bugs, and careful versions that must pass. |

A project describes its job in `crashwalk.toml`: how to start the service, how to deliver the job, the
starting data, and the invariants as SQL queries that must return no rows.

## Why Rust and TypeScript

- The proxy handles binary protocols, many connections and exact timing between a reply and a kill.
- One binary can be added to any project, whatever its language.
- A timeline of processes, database and API calls is much easier to read as a picture.

## Testing

- **Known bugs:** each broken sample must fail at an exact list of steps, and the careful one nowhere.
- **Protocol:** the proxy without faults must be invisible. Compare results with a direct connection.
- **Skipping:** run everything without skipping and compare. Skipping must never hide a failure.

## Known technical risks

- **Encrypted connections.** Some drivers first ask whether the server supports TLS or GSS encryption. The
  prototype turns TLS off in the connection string. The real proxy must answer that question.
- **HTTPS APIs.** The service must allow its API address to be changed. Services with a fixed address need
  another way in.
- **Number of scenarios.** The prototype ran 18 faults in about 3 seconds. Two faults in a row on the same
  service is up to 324 scenarios, or about a minute. Three needs skipping to be practical (see M2).
