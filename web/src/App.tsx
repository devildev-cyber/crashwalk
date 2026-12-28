import { useEffect, useState } from "react";
import { faultId, findScenario, firstChoice, tell } from "./model";
import { Database, Effects, Timeline } from "./Story";
import type { Evidence, FaultKind, Report, Scenario, Step } from "./types";

export function App() {
  const [report, setReport] = useState<Report | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    const stop = new AbortController();
    fetch("/report.json", { signal: stop.signal })
      .then(async (response) => {
        if (!response.ok) throw new Error(`the server answered ${response.status}`);
        setReport((await response.json()) as Report);
      })
      .catch((reason: unknown) => {
        if (!stop.signal.aborted) setError(reason instanceof Error ? reason.message : String(reason));
      });
    return () => stop.abort();
  }, []);

  if (error) return <p className="message">The report could not be loaded: {error}</p>;
  if (!report) return <p className="message">Loading…</p>;
  return <Page report={report} />;
}

/** The chosen fault is part of the address, so a finding can be linked to. */
function useChoice(report: Report): string {
  const read = () => decodeURIComponent(window.location.hash.slice(1));
  const [choice, setChoice] = useState(read);
  useEffect(() => {
    const update = () => setChoice(read());
    window.addEventListener("hashchange", update);
    return () => window.removeEventListener("hashchange", update);
  }, []);
  if (choice === "recording" || findScenario(report, choice)) return choice;
  return firstChoice(report) || "recording";
}

function Page({ report }: { report: Report }) {
  const choice = useChoice(report);
  const scenario = findScenario(report, choice);
  const broken = report.scenarios.filter((s) => s.verdict === "broken").length;
  const untested = report.scenarios.filter((s) => s.verdict === "untested").length;
  const total = report.scenarios.length;
  return (
    <>
      <header>
        <h1>{report.project}</h1>
        <p className={broken > 0 ? "sum bad" : untested > 0 ? "sum unsure" : "sum good"}>
          {broken > 0 ? `${broken} of ${total} faults break this job` : `${total - untested} of ${total} faults survived`}
          {untested > 0 && `, ${untested} could not be tested`}
        </p>
        <p className="about">
          Crashwalk {report.version} with PostgreSQL {report.postgres}
        </p>
      </header>
      <div className="page">
        <Overview report={report} choice={choice} />
        <main>{scenario ? <Finding report={report} scenario={scenario} /> : <WithoutFaults report={report} />}</main>
      </div>
    </>
  );
}

const KINDS: { kind: FaultKind; title: string }[] = [
  { kind: "kill", title: "Kill" },
  { kind: "lose-reply", title: "Lost reply" },
];

const VERDICTS = {
  survived: { sign: "✓", word: "survived" },
  broken: { sign: "✕", word: "broken" },
  untested: { sign: "?", word: "not tested" },
};

function Overview({ report, choice }: { report: Report; choice: string }) {
  const steps = report.recording.delivery.steps;
  return (
    <nav aria-label="Faults">
      <h2>Every step, broken twice</h2>
      <p className="hint">These are all the steps the job takes outside its own process. Choose a fault to see what followed.</p>
      <table className="faults">
        <thead>
          <tr>
            <th scope="col">Step</th>
            {KINDS.map(({ kind, title }) => (
              <th scope="col" key={kind}>
                {title}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {steps.map((step, at) => (
            <tr key={step.id}>
              <th scope="row">
                <span className="number">{at + 1}</span>
                <StepName step={step} />
              </th>
              {KINDS.map(({ kind, title }) => {
                const id = faultId({ kind, step: step.id });
                const found = findScenario(report, id);
                if (!found) return <td key={kind} />;
                const { sign, word } = VERDICTS[found.verdict];
                return (
                  <td key={kind}>
                    <a
                      href={`#${id}`}
                      className={`verdict ${found.verdict}`}
                      aria-current={id === choice ? "true" : undefined}
                      aria-label={`${title} at step ${at + 1}: ${word}`}
                      title={`${title} at step ${at + 1}: ${word}`}
                    >
                      {sign}
                    </a>
                  </td>
                );
              })}
            </tr>
          ))}
        </tbody>
      </table>
      <a href="#recording" className="plain" aria-current={choice === "recording" ? "true" : undefined}>
        The job without faults
      </a>
    </nav>
  );
}

function StepName({ step }: { step: Step }) {
  return (
    <code className="name" title={step.text}>
      {step.text}
    </code>
  );
}

function Finding({ report, scenario }: { report: Report; scenario: Scenario }) {
  const kill = scenario.fault.kind === "kill";
  return (
    <>
      <h2>
        {kill ? "Killed after" : "Lost reply of"} step {scenario.step_number}: <code>{shorten(scenario.step_text)}</code>
      </h2>
      <p className="story">{tell(scenario).join(" ")}</p>
      <Outcome scenario={scenario} />
      <Timeline recorded={report.recording.delivery.steps} story={scenario} />
      <Effects effects={scenario.effects} deliveries={scenario.deliveries.length} />
      <Database states={scenario.states} />
      <Outputs scenario={scenario} />
    </>
  );
}

function Outcome({ scenario }: { scenario: Scenario }) {
  if (scenario.verdict === "survived") {
    return (
      <section className="outcome good" aria-label="Outcome">
        <h3>Survived</h3>
        <p>Every invariant held at the end.</p>
        <Replay command={scenario.replay} />
      </section>
    );
  }
  if (scenario.verdict === "untested") {
    return (
      <section className="outcome unsure" aria-label="Outcome">
        <h3>Not tested</h3>
        <p className="reason">{scenario.problem}</p>
        <Replay command={scenario.replay} />
      </section>
    );
  }
  return (
    <section className="outcome bad" aria-label="Outcome">
      <h3>Broken</h3>
      {scenario.broken.map((evidence) => (
        <Broken key={evidence.invariant} evidence={evidence} />
      ))}
      {scenario.repeated === false && (
        <p>A second run did not end the same way, so timing plays a part in this result.</p>
      )}
      <Replay command={scenario.replay} />
    </section>
  );
}

function Broken({ evidence }: { evidence: Evidence }) {
  const { columns, rows, cut } = evidence.rows;
  return (
    <div className="finding">
      <p>
        Not true: <strong>{evidence.invariant}</strong>
      </p>
      <table className="data">
        <thead>
          <tr>
            {columns.map((name, at) => (
              <th scope="col" key={at}>
                {name}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {rows.map((row, at) => (
            <tr key={at}>
              {row.map((value, column) => (
                <td key={column}>{value ?? <i>null</i>}</td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
      {cut && <p className="hint">There are more rows.</p>}
    </div>
  );
}

function Replay({ command }: { command: string }) {
  const [copied, setCopied] = useState(false);
  const copy = () => {
    navigator.clipboard.writeText(command).then(
      () => setCopied(true),
      () => setCopied(false),
    );
  };
  return (
    <p className="replay">
      <span>See it again:</span> <code>{command}</code>
      <button type="button" onClick={copy}>
        {copied ? "Copied" : "Copy"}
      </button>
    </p>
  );
}

function WithoutFaults({ report }: { report: Report }) {
  const { delivery, states, effects } = report.recording;
  const story = { deliveries: [delivery], states, effects };
  return (
    <>
      <h2>The job without faults</h2>
      <p className="story">This is what the job does when nothing goes wrong. Every invariant held.</p>
      <Timeline recorded={delivery.steps} story={story} />
      <Effects effects={effects} deliveries={1} />
      <Database states={states} />
    </>
  );
}

function Outputs({ scenario }: { scenario: Scenario }) {
  const printed = scenario.deliveries.map((delivery, at) => ({ at, text: delivery.output })).filter(({ text }) => text.trim());
  if (printed.length === 0) return null;
  return (
    <section>
      <h3>What the service printed</h3>
      {printed.map(({ at, text }) => (
        <details key={at}>
          <summary>Delivery {at + 1}</summary>
          <pre>{text}</pre>
        </details>
      ))}
    </section>
  );
}

function shorten(text: string): string {
  const line = text.replace(/\s+/g, " ").trim();
  return line.length > 90 ? `${line.slice(0, 90)}…` : line;
}
