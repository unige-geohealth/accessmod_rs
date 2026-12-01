// The rules of STYLE.md a script can verify, over every book: labels exist,
// figures match their captures and their items, words of the glossary,
// translations up to date (a warning). Captures are checked when present.
import { createHash } from "node:crypto";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { books, manual } from "./prepare.mjs";

const errors = [];
const warnings = [];
const read = (...path) => readFileSync(join(manual, ...path), "utf8");
const catalog = JSON.parse(read("../design_system/design-system/src/i18n/catalog.json"));
const glossary = JSON.parse(read("glossary.json"));
const pages = (lang) => readdirSync(join(manual, lang)).filter((f) => f.endsWith(".qmd")).sort();
const escape = (s) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

for (const lang of books()) {
  const images = new Set();
  const listed = read(lang, "_quarto.yml");
  for (const page of pages(lang)) {
    const at = `${lang}/${page}`;
    const text = read(lang, page);
    if (!listed.includes(page)) errors.push(`${at}: not in _quarto.yml`);
    if (lang !== "en" && !existsSync(join(manual, "en", page))) errors.push(`${at}: no English page`);
    for (const [, key] of text.matchAll(/\{\{< ui (\S+) >\}\}/g)) {
      if (catalog[lang][key] === undefined) errors.push(`${at}: unknown label ${key}`);
    }
    // Words, outside code, shortcodes and image paths.
    const prose = text.replace(/```[\s\S]*?```|`[^`]*`|\{\{<.*?>\}\}|\]\([^)]*\)|\{#[^}]*\}/g, " ");
    for (const entry of glossary) {
      for (const word of entry[lang].avoid) {
        if (new RegExp(`(?<![\\p{L}-])${escape(word)}(?![\\p{L}-])`, "iu").test(prose)) {
          errors.push(`${at}: "${word}", use "${entry[lang].term}"`);
        }
      }
    }
    // Each figure and the text up to the next one: its items are its marks.
    const parts = text.split(/(?=^!\[)/m);
    for (const part of parts) {
      const marks = [...part.matchAll(/^- \{\{< mark (\d+) >\}\}/gm)].map((m) => Number(m[1]));
      const figure = /^!\[([^\]]*)\]\(img\/([\w-]+)\.png\)\{([^}]*)\}/.exec(part);
      if (figure === null) {
        if (part.startsWith("![")) errors.push(`${at}: a figure is not ![caption](img/name.png){#fig-… fig-alt="…"}: ${part.slice(0, 60)}`);
        if (marks.length > 0) errors.push(`${at}: items ${marks.join(", ")} without a figure`);
        continue;
      }
      const [, caption, name, attributes] = figure;
      images.add(name);
      if (caption.trim() === "" || !/#fig-/.test(attributes) || !/fig-alt="[^"]+"/.test(attributes)) {
        errors.push(`${at}: figure ${name} needs a caption, an identifier and an alternative text`);
      }
      const file = join(manual, lang, "img", `${name}.json`);
      if (!existsSync(file)) {
        (existsSync(join(manual, lang, "img")) ? errors : warnings).push(`${at}: no capture ${name}`);
        continue;
      }
      const expected = Array.from({ length: JSON.parse(readFileSync(file, "utf8")).marks }, (_, i) => i + 1);
      if (marks.join() !== expected.join()) errors.push(`${at}: figure ${name} has marks [${expected}], its items are [${marks}]`);
    }
    if (lang !== "en" && existsSync(join(manual, "en", page))) {
      const hash = createHash("sha256").update(read("en", page)).digest("hex").slice(0, 12);
      if (!text.includes(`source-hash: ${hash}`)) warnings.push(`${at}: the English page changed (source-hash: ${hash})`);
    }
  }
  if (existsSync(join(manual, lang, "img"))) {
    for (const f of readdirSync(join(manual, lang, "img"))) {
      if (f.endsWith(".png") && !images.has(f.slice(0, -4))) warnings.push(`${lang}/img/${f}: in no page`);
    }
  }
}
for (const w of warnings) console.warn(`warning: ${w}`);
for (const e of errors) console.error(`error: ${e}`);
console.log(`manual: ${errors.length} errors, ${warnings.length} warnings (${books().join(", ")})`);
process.exit(errors.length > 0 ? 1 : 0);
