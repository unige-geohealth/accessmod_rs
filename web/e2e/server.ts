// An `accessmod serve` on a fresh data directory, for Playwright: the
// end-to-end tests and the screenshots of the manual. The server takes
// uploads only (no local paths), as a country server does.

// ACCESSMOD_E2E_BIN: a packaged binary (scripts/package.sh), which serves the
// client it ships; by default the workspace build and web/dist.
const bin = process.env.ACCESSMOD_E2E_BIN;

export function server(name: string, port: number) {
  const data = `${process.env.TMPDIR ?? "/tmp"}/accessmod-${name}-${process.pid}`;
  const serve = `serve --data ${data} --port ${port} --no-local-paths`;
  const command = bin ? `"${bin}" ${serve}` : `cargo run -q -p accessmod-cli -- ${serve} --web-dir web/dist`;
  const baseURL = `http://127.0.0.1:${port}`;
  return {
    baseURL,
    webServer: {
      // The Project Creator finds its sources in the cache: no network (e2e/fixtures/sources).
      command: `rm -rf ${data} && mkdir -p ${data}/cache && cp -R web/e2e/fixtures/sources ${data}/cache/sources && ${command}`,
      cwd: new URL("../..", import.meta.url).pathname,
      url: `${baseURL}/api/health`,
      timeout: 300_000,
      reuseExistingServer: false,
      // A dummy key: the online basemaps are offered; their requests are answered by the tests.
      env: { MAPTILER_API_KEY: "e2e" },
    },
  };
}
