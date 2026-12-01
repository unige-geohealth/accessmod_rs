// What the books need besides their text, generated: fonts for the PDF and the
// version of AccessMod. Screenshots come from `npm run manual:shots`, or from
// the published site (fetch-shots.mjs).
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import { inflateSync } from "node:zlib";

export const manual = join(import.meta.dirname, "..");
export const LANGUAGES = { en: "English", fr: "Français", es: "Español" };
/** Languages with a book. */
export const books = () => Object.keys(LANGUAGES).filter((l) => existsSync(join(manual, l, "_quarto.yml")));

/** WOFF to TrueType: Typst reads no web font. Tables are zlib streams after a 44-byte header. */
function woffToTtf(woff) {
  const count = woff.readUInt16BE(12);
  const tables = [];
  for (let i = 0; i < count; i++) {
    const at = 44 + i * 20;
    const [offset, compressed, length, checksum] = [4, 8, 12, 16].map((o) => woff.readUInt32BE(at + o));
    const raw = woff.subarray(offset, offset + compressed);
    tables.push({ tag: woff.subarray(at, at + 4), checksum, data: compressed < length ? inflateSync(raw) : raw });
  }
  const header = Buffer.alloc(12 + 16 * count);
  woff.copy(header, 0, 4, 8); // sfnt flavour
  const power = 2 ** Math.floor(Math.log2(count));
  header.writeUInt16BE(count, 4);
  header.writeUInt16BE(power * 16, 6);
  header.writeUInt16BE(Math.log2(power), 8);
  header.writeUInt16BE((count - power) * 16, 10);
  const parts = [header];
  let offset = header.length;
  tables.forEach(({ tag, checksum, data }, i) => {
    const at = 12 + i * 16;
    tag.copy(header, at);
    header.writeUInt32BE(checksum, at + 4);
    header.writeUInt32BE(offset, at + 8);
    header.writeUInt32BE(data.length, at + 12);
    const padded = Buffer.alloc(Math.ceil(data.length / 4) * 4);
    data.copy(padded);
    parts.push(padded);
    offset += padded.length;
  });
  return Buffer.concat(parts);
}

export function prepare() {
  const files = join(dirname(createRequire(import.meta.url).resolve("@fontsource/source-sans-3/package.json")), "files");
  mkdirSync(join(manual, "fonts"), { recursive: true });
  for (const weight of [400, 600, 700]) {
    for (const style of ["normal", "italic"]) {
      const name = `source-sans-3-latin-${weight}-${style}`;
      writeFileSync(join(manual, "fonts", `${name}.ttf`), woffToTtf(readFileSync(join(files, `${name}.woff`))));
    }
  }
  const version = /^version = "(.+)"$/m.exec(readFileSync(join(manual, "../Cargo.toml"), "utf8"))?.[1];
  if (version === undefined) throw new Error("no version in Cargo.toml");
  writeFileSync(join(manual, "_version.yml"), `book:\n  subtitle: "Version ${version}"\n`);
}
