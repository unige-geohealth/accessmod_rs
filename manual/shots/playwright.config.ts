import { defineConfig } from "@playwright/test";
import { server } from "../../web/e2e/server";
import type { Lang } from "./i18n";

// Screenshots of the manual: the demo project on a real server, once per
// language, one after the other. Needs the built client (`npm run build`).
const { baseURL, webServer } = server("manual", 5197);

export default defineConfig<{ lang: Lang }>({
  testDir: ".",
  outputDir: "../test-results",
  timeout: 180_000,
  workers: 1,
  fullyParallel: false,
  use: { baseURL, viewport: { width: 1440, height: 1000 }, deviceScaleFactor: 2, colorScheme: "light", timezoneId: "UTC" },
  projects: (["en", "fr", "es"] as const).map((lang) => ({ name: lang, use: { lang, locale: lang } })),
  webServer,
});
