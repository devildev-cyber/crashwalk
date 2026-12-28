import { defineConfig, devices } from "@playwright/test";

// The tests run the real program and open its page. CRASHWALK_BROWSER selects the browser: an installed
// one by its channel ("chrome", the default) or "chromium" for the one that Playwright downloads.
const browser = process.env.CRASHWALK_BROWSER ?? "chrome";

export default defineConfig({
  testDir: "e2e",
  timeout: 60_000,
  workers: 1,
  retries: 0,
  reporter: [["list"]],
  use: {
    ...devices["Desktop Chrome"],
    ...(browser === "chromium" ? {} : { channel: browser }),
    viewport: { width: 1440, height: 1000 },
    trace: "retain-on-failure",
  },
});
