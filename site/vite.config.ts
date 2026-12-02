import { existsSync, readFileSync, statSync } from "node:fs";
import { extname, join, normalize } from "node:path";
import { defineConfig, type Plugin } from "vite";

const TYPES: Record<string, string> = {
  ".html": "text/html",
  ".css": "text/css",
  ".js": "text/javascript",
  ".json": "application/json",
  ".png": "image/png",
  ".pdf": "application/pdf",
  ".woff2": "font/woff2",
  ".woff": "font/woff",
};

/** In development, /manual/ is the manual as last built (`npm run manual:build`), as on the site. */
function manual(): Plugin {
  const root = new URL("../manual/dist/", import.meta.url).pathname;
  return {
    name: "accessmod-manual",
    configureServer(server) {
      server.middlewares.use("/manual", (req, res, next) => {
        const path = normalize(join(root, decodeURIComponent((req.url ?? "/").split("?")[0] ?? "/")));
        if (!path.startsWith(root)) return next();
        const file = existsSync(path) && statSync(path).isDirectory() ? join(path, "index.html") : path;
        if (!existsSync(file)) return next();
        res.setHeader("content-type", TYPES[extname(file)] ?? "application/octet-stream");
        res.end(readFileSync(file));
      });
    },
  };
}

// Relative paths: the same build serves under github.io/accessmod_rs/ and at
// the root of a domain.
export default defineConfig({ base: "./", server: { port: 5190 }, plugins: [manual()] });
