// The site, in manual/dist: every book (site and PDF) under its language, and
// the choice of language.
import { execFileSync } from "node:child_process";
import { cpSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { books, LANGUAGES, manual, prepare } from "./prepare.mjs";

const dist = join(manual, "dist");
prepare();
rmSync(dist, { recursive: true, force: true });
mkdirSync(dist);
const languages = books();
for (const lang of languages) {
  execFileSync("quarto", ["render", join(manual, lang)], { stdio: "inherit" });
  cpSync(join(manual, lang, "_book"), join(dist, lang), { recursive: true });
}
const links = languages.map((l) => `<a lang="${l}" href="${l}/index.html">${LANGUAGES[l]}</a>`).join("\n");
writeFileSync(join(dist, "index.html"), readFileSync(join(manual, "index.html"), "utf8").replace("<!-- languages -->", links));
writeFileSync(join(dist, "languages.json"), JSON.stringify(Object.fromEntries(languages.map((l) => [l, LANGUAGES[l]]))));
console.log(`manual: ${dist} (${languages.join(", ")})`);
