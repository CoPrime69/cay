import { defineConfig } from "@playwright/test";

// One worker: each test file starts its own browser with the extension.
export default defineConfig({
  testDir: "test",
  workers: 1,
  timeout: 30_000,
  forbidOnly: true,
  reporter: "list",
});
