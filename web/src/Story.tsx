import { alignSteps, describeEnd, effectOf, keyChanged, repeatedEffects, tableHistories, type Row, type TableHistory } from "./model";
import type { ApiEffect, Snapshot, Step, Story } from "./types";

/** The deliveries side by side, with the same step on the same line. */
export function Timeline({ recorded, story }: { recorded: Step[]; story: Story }) {
  const { deliveries, effects } = story;
  const rows = alignSteps(recorded, deliveries);
  const single = deliveries.length === 1;
  return (
    <section>
      <h3>What happened</h3>
      <table className={single ? "timeline single" : "timeline"} aria-label="Timeline">
        <thead>
          <tr>
            {deliveries.map((_, at) => (
              <th scope="col" key={at}>
                Delivery {at + 1}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {rows.map((row) => (
            <tr key={row.id}>
              {row.cells.map((cell, at) => (
                <td key={at}>{cell ? <StepCard row={row} at={at} effects={effects} /> : <Missing row={row} />}</td>
              ))}
            </tr>
          ))}
        </tbody>
        <tfoot>
          <tr>
            {deliveries.map((delivery, at) => (
              <td key={at} className={delivery.ended.how === "exit" && delivery.ended.code === 0 ? "end good" : "end bad"}>
                Delivery {at + 1} {describeEnd(delivery.ended)}
              </td>
            ))}
          </tr>
        </tfoot>
      </table>
    </section>
  );
}

function Missing({ row }: { row: Row }) {
  const step = row.cells.find((cell) => cell)?.step;
  return <p className="missing">did not happen{step ? "" : " in any delivery"}</p>;
}

function StepCard({ row, at, effects }: { row: Row; at: number; effects: ApiEffect[] }) {
  const cell = row.cells[at];
  if (!cell) return null;
  const { step, position } = cell;
  const effect = effectOf(effects, at + 1, step);
  const fault = step.reply === "killed" || step.reply === "lost";
  return (
    <article className={fault ? `step fault` : "step"}>
      <p className="what">
        <span className="number">{position}</span>
        <span className={`kind ${step.kind}`}>{step.kind === "sql" ? "database" : "API"}</span>
        <code>{step.text}</code>
      </p>
      <dl>
        {step.values.length > 0 && (
          <>
            <dt>{step.kind === "sql" ? "values" : "body"}</dt>
            <dd>
              <code>{step.values.map((value) => value ?? "null").join(", ")}</code>
            </dd>
          </>
        )}
        {step.key !== null && (
          <>
            <dt>key</dt>
            <dd>
              <code>{step.key}</code>
              {keyChanged(row, at) && <span className="tag warn">not the key of the delivery before</span>}
            </dd>
          </>
        )}
        {step.result !== null && (
          <>
            <dt>result</dt>
            <dd className={step.failed ? "failed" : undefined}>
              {step.result}
              {effect && <span className="tag effect">effect {effect.number} on {effect.api}</span>}
              {step.rolled_back && <span className="tag undone">undone: its transaction never committed</span>}
            </dd>
          </>
        )}
      </dl>
      {step.reply === "killed" && <p className="mark">The process was killed here</p>}
      {step.reply === "lost" && <p className="mark">This reply was lost</p>}
      {step.reply === "unfinished" && <p className="mark">Not finished when the delivery ended</p>}
    </article>
  );
}

/** What the APIs did, which no rollback can undo. */
export function Effects({ effects, deliveries }: { effects: ApiEffect[]; deliveries: number }) {
  const repeats = repeatedEffects(effects);
  return (
    <section>
      <h3>What the APIs did</h3>
      {effects.length === 0 ? (
        <p className="hint">No request had an effect.</p>
      ) : (
        <div className="scroll">
          <table className="data" aria-label="Effects on APIs">
            <thead>
              <tr>
                <th scope="col">Effect</th>
                {deliveries > 1 && <th scope="col">Caused by</th>}
                <th scope="col">Request</th>
                <th scope="col">Body</th>
                <th scope="col">Idempotency key</th>
              </tr>
            </thead>
            <tbody>
              {effects.map((effect) => {
                const earlier = repeats.get(effect.number);
                return (
                  <tr key={effect.number} className={earlier === undefined ? undefined : "again"}>
                    <td>{effect.number}</td>
                    {deliveries > 1 && <td>delivery {effect.delivery}</td>}
                    <td>
                      {effect.method} {effect.path}
                      {earlier !== undefined && <span className="tag warn">same request as effect {earlier}</span>}
                    </td>
                    <td>
                      <code>{effect.body}</code>
                    </td>
                    <td>{effect.key === null ? <i>none</i> : <code>{effect.key}</code>}</td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      )}
    </section>
  );
}

export function Database({ states }: { states: Snapshot[] }) {
  const histories = tableHistories(states);
  const changed = histories.filter((history) => history.changed);
  const same = histories.filter((history) => !history.changed);
  return (
    <section>
      <h3>What the database contained</h3>
      {changed.map((history) => (
        <History key={history.name} history={history} />
      ))}
      {changed.length === 0 && <p className="hint">Nothing changed.</p>}
      {same.length > 0 && (
        <details>
          <summary>
            {same.length} {same.length === 1 ? "table" : "tables"} without changes
          </summary>
          {same.map((history) => (
            <History key={history.name} history={{ ...history, states: history.states.slice(0, 1) }} />
          ))}
        </details>
      )}
    </section>
  );
}

function History({ history }: { history: TableHistory }) {
  return (
    <div className="history">
      <h4>{history.name}</h4>
      <div className="states">
        {history.states.map((state, at) => (
          <div key={at} className="scroll">
            <p className="hint">{at === 0 ? "At the start" : `After delivery ${at}`}</p>
            <table className="data">
              <thead>
                <tr>
                  {history.columns.map((name, column) => (
                    <th scope="col" key={column}>
                      {name}
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {state.rows.map((row, index) => (
                  <tr key={index} className={row.changed ? "changed" : undefined}>
                    {row.values.map((value, column) => (
                      <td key={column}>{value ?? <i>null</i>}</td>
                    ))}
                  </tr>
                ))}
                {state.rows.length === 0 && (
                  <tr>
                    <td colSpan={Math.max(1, history.columns.length)} className="none">
                      no rows
                    </td>
                  </tr>
                )}
              </tbody>
            </table>
            {state.cut && <p className="hint">There are more rows.</p>}
          </div>
        ))}
      </div>
    </div>
  );
}
