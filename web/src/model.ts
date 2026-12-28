// Everything the page works out from a report. No React here, so that it can be tested alone.

import type { ApiEffect, Delivery, Ended, Fault, Report, Scenario, Snapshot, Step, Table } from "./types";

export function faultId(fault: Fault): string {
  return `${fault.kind}@${fault.step}`;
}

export function findScenario(report: Report, id: string): Scenario | undefined {
  return report.scenarios.find((scenario) => faultId(scenario.fault) === id);
}

/** The first scenario worth looking at. */
export function firstChoice(report: Report): string {
  const chosen =
    report.scenarios.find((s) => s.verdict === "broken") ?? report.scenarios.find((s) => s.verdict === "untested");
  return chosen ? faultId(chosen.fault) : "";
}

/** One line of the timeline: the same step in each delivery, or nothing where it did not happen. */
export interface Row {
  id: string;
  cells: ({ step: Step; position: number } | null)[];
}

/**
 * Put equal steps of several deliveries on one line. The lines follow the recorded order. A step that
 * was not recorded comes after the one that preceded it.
 */
export function alignSteps(recorded: Step[], deliveries: Delivery[]): Row[] {
  const order = recorded.map((step) => step.id);
  for (const delivery of deliveries) {
    let after = -1;
    for (const step of delivery.steps) {
      const known = order.indexOf(step.id);
      if (known >= 0) {
        after = known;
      } else {
        after += 1;
        order.splice(after, 0, step.id);
      }
    }
  }
  return order.map((id) => ({
    id,
    cells: deliveries.map((delivery) => {
      const position = delivery.steps.findIndex((step) => step.id === id);
      const step = delivery.steps[position];
      return step ? { step, position: position + 1 } : null;
    }),
  }));
}

/** For each effect, the number of an earlier effect of the same request, if there is one. */
export function repeatedEffects(effects: ApiEffect[]): Map<number, number> {
  const first = new Map<string, number>();
  const repeats = new Map<number, number>();
  for (const effect of effects) {
    const request = JSON.stringify([effect.api, effect.method, effect.path, effect.body]);
    const earlier = first.get(request);
    if (earlier === undefined) {
      first.set(request, effect.number);
    } else {
      repeats.set(effect.number, earlier);
    }
  }
  return repeats;
}

/** One table over time. `rows[i]` are the rows in state i, each with a mark if it is new or different. */
export interface TableHistory {
  name: string;
  columns: string[];
  states: { rows: { values: (string | null)[]; changed: boolean }[]; cut: boolean }[];
  changed: boolean;
}

export function tableHistories(states: Snapshot[]): TableHistory[] {
  const names = [...new Set(states.flatMap((state) => state.tables.map((table) => table.name)))];
  const empty: Table = { name: "", columns: [], rows: [], cut: false };
  const histories = names.map((name) => {
    const tables = states.map((state) => state.tables.find((table) => table.name === name) ?? empty);
    const known = tables.map((table) => new Set(table.rows.map((row) => JSON.stringify(row))));
    return {
      name,
      columns: tables.find((table) => table.columns.length > 0)?.columns ?? [],
      states: tables.map((table, at) => ({
        cut: table.cut,
        rows: table.rows.map((values) => ({
          values,
          changed: at > 0 && !known[at - 1]?.has(JSON.stringify(values)),
        })),
      })),
      changed: tables.some((table, at) => at > 0 && JSON.stringify(table.rows) !== JSON.stringify(tables[at - 1]?.rows)),
    };
  });
  // Tables that changed come first. The sort keeps the order otherwise.
  return histories.sort((a, b) => Number(b.changed) - Number(a.changed));
}

export function describeEnd(ended: Ended): string {
  switch (ended.how) {
    case "exit":
      return ended.code === 0 ? "finished successfully" : `failed with exit code ${ended.code}`;
    case "signal":
      return `ended by signal ${ended.number}`;
    case "killed":
      return "killed";
    case "time-limit":
      return "still running at the time limit, so it was stopped";
  }
}

/** What happened, in sentences. Only facts: finding the cause is left to the reader. */
export function tell(scenario: Scenario): string[] {
  const step = `step ${scenario.step_number}`;
  const sentences = [
    scenario.fault.kind === "kill"
      ? `The process was killed right after ${step} took effect, before it could see the reply.`
      : `${capital(step)} took effect, but the connection dropped and the reply never arrived.`,
  ];
  const [first, ...later] = scenario.deliveries;
  if (first && first.ended.how !== "killed") {
    sentences.push(`Delivery 1 ${describeEnd(first.ended)}.`);
  }
  if (first && later.length === 0 && first.ended.how === "exit" && first.ended.code === 0) {
    sentences.push("It reported success, so the job was not delivered again.");
  }
  later.forEach((delivery, at) => {
    sentences.push(`The job was delivered again. Delivery ${at + 2} ${describeEnd(delivery.ended)}.`);
  });
  return sentences;
}

function capital(text: string): string {
  return text.charAt(0).toUpperCase() + text.slice(1);
}

/** The effect a step had on an API, if any. */
export function effectOf(effects: ApiEffect[], delivery: number, step: Step): ApiEffect | undefined {
  return effects.find((effect) => effect.delivery === delivery && effect.step === step.id);
}

/** Whether a step used a different key in an earlier delivery. */
export function keyChanged(row: Row, delivery: number): boolean {
  const key = row.cells[delivery]?.step.key ?? null;
  return key !== null && row.cells.slice(0, delivery).some((cell) => cell?.step.key && cell.step.key !== key);
}
