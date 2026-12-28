// The JSON report, as crates/explore/src/report.rs writes it.

export type FaultKind = "kill" | "lose-reply";

export interface Fault {
  kind: FaultKind;
  step: string;
}

export interface Step {
  id: string;
  kind: "sql" | "http";
  channel: string;
  text: string;
  values: (string | null)[];
  key: string | null;
  result: string | null;
  failed: boolean;
  reply: "delivered" | "lost" | "killed" | "unfinished";
  rolled_back: boolean;
}

export type Ended =
  | { how: "exit"; code: number }
  | { how: "signal"; number: number }
  | { how: "killed" }
  | { how: "time-limit" };

export interface Delivery {
  steps: Step[];
  ended: Ended;
  output: string;
}

export interface Table {
  name: string;
  columns: string[];
  rows: (string | null)[][];
  cut: boolean;
}

export interface Snapshot {
  tables: Table[];
}

export interface ApiEffect {
  number: number;
  api: string;
  method: string;
  path: string;
  key: string | null;
  body: string;
  delivery: number;
  step: string;
}

export interface Evidence {
  invariant: string;
  rows: Table;
}

/** What the recording and a scenario have in common. */
export interface Story {
  deliveries: Delivery[];
  states: Snapshot[];
  effects: ApiEffect[];
}

export interface Scenario extends Story {
  fault: Fault;
  step_number: number;
  step_text: string;
  verdict: "survived" | "broken" | "untested";
  broken: Evidence[];
  problem: string | null;
  repeated: boolean | null;
  replay: string;
}

export interface Report {
  format: number;
  version: string;
  project: string;
  postgres: string;
  recording: { delivery: Delivery; states: Snapshot[]; effects: ApiEffect[] };
  scenarios: Scenario[];
  seconds: number;
}
