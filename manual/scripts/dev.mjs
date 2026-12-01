// Live preview of one book: `npm run dev:doc [-- <lang> [quarto preview options]]`,
// e.g. `npm run dev:doc -- en --host 0.0.0.0 --port 4300` to show it on the local network.
import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { join } from "node:path";
import { books, manual, prepare } from "./prepare.mjs";

const [first = "en", ...rest] = process.argv.slice(2);
const lang = first.startsWith("-") ? "en" : first;
const options = first.startsWith("-") ? [first, ...rest] : rest;
if (!books().includes(lang)) throw new Error(`no book in ${lang}: ${books().join(", ")}`);
prepare();
if (!existsSync(join(manual, lang, "img"))) console.warn("No screenshots yet: npm run manual:shots");
const { status } = spawnSync("quarto", ["preview", join(manual, lang), "--to", "html", ...options], { stdio: "inherit" });
process.exit(status ?? 1);
