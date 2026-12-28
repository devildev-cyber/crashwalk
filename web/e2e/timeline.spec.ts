import { execFile, spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import http from "node:http";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { expect, test } from "@playwright/test";

// The real program explores a sample and serves the page. Nothing here is mocked.
const root = resolve(import.meta.dirname, "../..");
const program = process.env.CRASHWALK ?? join(root, "target/debug/crashwalk");
let folder = "";
const servers: ChildProcess[] = [];

function explore(sample: string): Promise<{ code: number; report: string }> {
  const report = join(folder, `${sample}.json`);
  return new Promise((done, fail) => {
    const args = ["run", "-c", `samples/checkout/${sample}.toml`, "--lanes", "1", "--json", report];
    execFile(program, args, { cwd: root }, (error, _out, err) => {
      const code = error ? error.code : 0;
      if (typeof code === "number" && code < 2) done({ code, report });
      else fail(new Error(err));
    });
  });
}

function serve(report: string): Promise<string> {
  const server = spawn(program, ["serve", report], { stdio: ["ignore", "pipe", "inherit"] });
  servers.push(server);
  return new Promise((done, fail) => {
    server.stdout.on("data", (text: Buffer) => {
      const address = /http:\/\/[\d.:]+\//.exec(text.toString());
      if (address) done(address[0]);
    });
    server.on("exit", () => fail(new Error("the server ended")));
  });
}

let broken = "";
let careful = "";

test.beforeAll(async () => {
  test.setTimeout(120_000);
  folder = mkdtempSync(join(tmpdir(), "cwe2e-"));
  const first = await explore("fresh-key");
  const second = await explore("careful");
  expect([first.code, second.code]).toEqual([1, 0]);
  broken = await serve(first.report);
  careful = await serve(second.report);
});

test.afterAll(() => {
  for (const server of servers) server.kill("SIGINT");
  rmSync(folder, { recursive: true, force: true });
});

// A page that breaks its own security policy or throws says so on the console.
test.beforeEach(({ page }) => {
  page.on("console", (message) => {
    if (message.type() === "error") throw new Error(message.text());
  });
  page.on("pageerror", (error) => {
    throw error;
  });
});

test("the double charge can be understood from the page alone", async ({ page }) => {
  await page.goto(broken);
  await expect(page.getByText("8 of 18 faults break this job")).toBeVisible();
  // It opens at the first finding.
  await expect(page.getByRole("heading", { name: "Killed after step 2: POST /charges" })).toBeVisible();
  const outcome = page.getByRole("region", { name: "Outcome" });
  await expect(outcome).toContainText("Not true: each order is charged exactly once");
  await expect(outcome.getByRole("row").nth(1)).toHaveText("12");

  const timeline = page.getByRole("table", { name: "Timeline" });
  const line = timeline.getByRole("row").filter({ hasText: "POST /charges" });
  const [first, second] = [line.getByRole("cell").nth(0), line.getByRole("cell").nth(1)];
  await expect(first).toContainText("effect 1 on provider");
  await expect(first).toContainText("The process was killed here");
  await expect(second).toContainText("effect 2 on provider");
  await expect(second).toContainText("not the key of the delivery before");
  await expect(timeline.getByText("did not happen")).toHaveCount(7);

  const effects = page.getByRole("table", { name: "Effects on APIs" });
  await expect(effects.getByRole("row").nth(2)).toContainText("same request as effect 1");
  const keys = await effects.getByRole("row").filter({ hasText: "/charges" }).locator("td:last-child").allTextContents();
  expect(new Set(keys).size).toBe(2);

  if (process.env.SCREENSHOT) await page.screenshot({ path: process.env.SCREENSHOT, fullPage: true });
});

test("work that never committed is marked", async ({ page }) => {
  await page.goto(broken);
  await page.getByRole("link", { name: "Kill at step 5: broken" }).click();
  await expect(page.getByRole("heading", { level: 2, name: /^Killed after step 5/ })).toBeVisible();
  await expect(page.getByText("undone: its transaction never committed")).toHaveCount(3);
  await expect(page.getByRole("link", { name: "Kill at step 5: broken" })).toHaveAttribute("aria-current", "true");
  // The address leads back to the same finding.
  await page.reload();
  await expect(page.getByRole("heading", { level: 2, name: /^Killed after step 5/ })).toBeVisible();
});

test("a survived fault and the job without faults can be seen too", async ({ page }) => {
  await page.goto(broken);
  await page.getByRole("link", { name: "Lost reply at step 6: survived" }).click();
  await expect(page.getByRole("region", { name: "Outcome" })).toContainText("Every invariant held at the end.");
  await expect(page.getByText("This reply was lost")).toBeVisible();
  await page.getByRole("link", { name: "The job without faults" }).click();
  await expect(page.getByRole("heading", { level: 2, name: "The job without faults" })).toBeVisible();
  await expect(page.getByText("did not happen")).toHaveCount(0);
});

test("a careful service opens with the job itself", async ({ page }) => {
  await page.goto(careful);
  await expect(page.getByText("18 of 18 faults survived")).toBeVisible();
  await expect(page.getByRole("heading", { level: 2, name: "The job without faults" })).toBeVisible();
});

test("a small window has no sideways scrolling", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 800 });
  await page.goto(broken);
  await expect(page.getByRole("table", { name: "Timeline" })).toBeVisible();
  const [content, window] = await page.evaluate(() => [document.documentElement.scrollWidth, innerWidth]);
  expect(content).toBeLessThanOrEqual(window ?? 0);
});

test("other host names and methods are refused", async ({ request }) => {
  const port = new URL(broken).port;
  const status = (host: string, method: string) =>
    new Promise<number | undefined>((done, fail) => {
      const headers = { host };
      http.request({ port, host: "127.0.0.1", path: "/report.json", method, headers }, (r) => done(r.resume().statusCode)).on("error", fail).end();
    });
  expect(await status(`example.com:${port}`, "GET")).toBe(403);
  expect(await status(`127.0.0.1:${port}`, "POST")).toBe(405);
  expect(await status(`localhost:${port}`, "GET")).toBe(200);
  expect((await request.get(`${broken}nothing`)).status()).toBe(404);
});
