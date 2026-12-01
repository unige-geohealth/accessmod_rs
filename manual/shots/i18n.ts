import { readFileSync } from "node:fs";

const catalog = JSON.parse(readFileSync(new URL("../../design_system/design-system/src/i18n/catalog.json", import.meta.url), "utf8")) as Record<
  string,
  Record<string, string>
>;

export type Lang = "en" | "fr" | "es";

/** The label of `key` in `lang`; an unknown key is an error. */
export function label(lang: Lang, key: string): string {
  const text = catalog[lang]?.[key];
  if (text === undefined) throw new Error(`no label ${key} (${lang})`);
  return text;
}
