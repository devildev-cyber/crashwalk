import { describe, expect, it } from "vitest";
import { alignSteps, effectOf, firstChoice, keyChanged, repeatedEffects, tableHistories, tell } from "./model";
import type { ApiEffect, Delivery, Report, Scenario, Snapshot, Step } from "./types";

function step(id: string, extra: Partial<Step> = {}): Step {
  return {
    id,
    kind: "sql",
    channel: "database 1",
    text: id,
    values: [],
    key: null,
    result: null,
    failed: false,
    reply: "delivered",
    rolled_back: false,
    ...extra,
  };
}

function delivery(ids: string[], code = 0): Delivery {
  return { steps: ids.map((id) => step(id)), ended: { how: "exit", code }, output: "" };
}

function effect(number: number, extra: Partial<ApiEffect> = {}): ApiEffect {
  return { number, api: "bank", method: "POST", path: "/charges", key: null, body: "{}", delivery: 1, step: "a.1", ...extra };
}

describe("alignSteps", () => {
  const recorded = ["a", "b", "c"].map((id) => step(id));

  it("puts the same step on one line and leaves gaps where it did not happen", () => {
    const rows = alignSteps(recorded, [delivery(["a"]), delivery(["a", "b", "c"])]);
    expect(rows.map((row) => row.id)).toEqual(["a", "b", "c"]);
    expect(rows.map((row) => row.cells.map((cell) => cell?.position ?? null))).toEqual([
      [1, 1],
      [null, 2],
      [null, 3],
    ]);
  });

  it("adds steps that only happen while recovering", () => {
    const rows = alignSteps(recorded, [delivery(["a", "b"]), delivery(["x", "a", "y", "z", "c"])]);
    expect(rows.map((row) => row.id)).toEqual(["x", "a", "y", "z", "b", "c"]);
  });

  it("keeps the real position when steps change places", () => {
    const rows = alignSteps(recorded, [delivery(["b", "a", "c"])]);
    expect(rows.map((row) => row.cells[0]?.position)).toEqual([2, 1, 3]);
  });
});

describe("repeatedEffects", () => {
  it("compares the request and not the key", () => {
    const effects = [effect(1, { key: "k1" }), effect(2, { path: "/receipts" }), effect(3, { key: "k2" }), effect(4, { body: "[]" })];
    expect([...repeatedEffects(effects)]).toEqual([[3, 1]]);
  });
});

describe("keyChanged", () => {
  it("is true only when an earlier delivery used another key", () => {
    const row = (...keys: (string | null)[]) => ({
      id: "a",
      cells: keys.map((key) => ({ step: step("a", { key }), position: 1 })),
    });
    expect(keyChanged(row("x", "y"), 1)).toBe(true);
    expect(keyChanged(row("x", "y"), 0)).toBe(false);
    expect(keyChanged(row("x", "x"), 1)).toBe(false);
    expect(keyChanged(row(null, "x"), 1)).toBe(false);
  });
});

describe("tableHistories", () => {
  it("marks rows that are new or different, and puts changed tables first", () => {
    const state = (status: string): Snapshot => ({
      tables: [
        { name: "fixed", columns: ["id"], rows: [["1"]], cut: false },
        { name: "orders", columns: ["id", "status"], rows: [["1", status], ["2", null]], cut: false },
      ],
    });
    const [orders, fixed] = tableHistories([state("pending"), state("pending"), state("paid")]);
    expect(orders?.name).toBe("orders");
    expect(orders?.states.map((s) => s.rows.map((row) => row.changed))).toEqual([
      [false, false],
      [false, false],
      [true, false],
    ]);
    expect(fixed?.changed).toBe(false);
  });

  it("handles a table that appears later", () => {
    const [table] = tableHistories([{ tables: [] }, { tables: [{ name: "new", columns: ["a"], rows: [], cut: false }] }]);
    expect(table?.columns).toEqual(["a"]);
  });
});

function scenario(extra: Partial<Scenario>): Scenario {
  return {
    fault: { kind: "kill", step: "a.1" },
    step_number: 2,
    step_text: "a",
    verdict: "broken",
    broken: [],
    problem: null,
    repeated: true,
    replay: "",
    deliveries: [],
    states: [],
    effects: [],
    ...extra,
  };
}

describe("tell", () => {
  it("explains a kill and a second delivery", () => {
    const killed: Delivery = { ...delivery(["a"]), ended: { how: "killed" } };
    expect(tell(scenario({ deliveries: [killed, delivery(["a"])] }))).toEqual([
      "The process was killed right after step 2 took effect, before it could see the reply.",
      "The job was delivered again. Delivery 2 finished successfully.",
    ]);
  });

  it("says when a job is not delivered again", () => {
    const story = tell(scenario({ fault: { kind: "lose-reply", step: "a.1" }, deliveries: [delivery(["a"])] }));
    expect(story.at(-1)).toBe("It reported success, so the job was not delivered again.");
  });
});

describe("choosing", () => {
  it("starts with a broken scenario and falls back to the recording", () => {
    const survived = scenario({ verdict: "survived" });
    const broken = scenario({ fault: { kind: "lose-reply", step: "b.1" } });
    const report = { scenarios: [survived, broken] } as unknown as Report;
    expect(firstChoice(report)).toBe("lose-reply@b.1");
    expect(firstChoice({ ...report, scenarios: [survived] })).toBe("");
  });

  it("links a step to its effect in the same delivery", () => {
    const effects = [effect(1), effect(2, { delivery: 2 })];
    expect(effectOf(effects, 2, step("a.1"))?.number).toBe(2);
    expect(effectOf(effects, 3, step("a.1"))).toBeUndefined();
  });
});
