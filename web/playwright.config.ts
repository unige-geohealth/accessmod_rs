import { defineConfig } from "@playwright/test";
import { server } from "./e2e/server";

// End-to-end tests against a real `accessmod serve`, serving the built
// front end (`npm run build` first).
// One worker: the spec files share the server and its demo project.
const { baseURL, webServer } = server("e2e", 5198);

export default defineConfig({
  testDir: "e2e",
  timeout: 120_000,
  workers: 1,
  use: { baseURL, viewport: { width: 1440, height: 1000 } },
  webServer,
});
