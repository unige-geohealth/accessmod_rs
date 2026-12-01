// What every screenshot script shares: the page in the language of the
// project, controls found by the key of their label, never by its text.
import { test as base, type Locator, type Page } from "@playwright/test";
import { type Lang, label } from "./i18n";
import { type Annotations, capture } from "./overlay";

export interface Manual {
  page: Page;
  /** The text of a label, in the language of the capture. */
  t: (key: string) => string;
  /** The label `key` where the interface shows it. */
  text: (key: string) => Locator;
  /** A form field: its label and its control. */
  field: (key: string) => Locator;
  button: (key: string) => Locator;
  /** A card of the left column, by its title. */
  card: (title: string) => Locator;
  left: Locator;
  right: Locator;
  choose: (key: string, option: string | RegExp) => Promise<void>;
  shot: (name: string, annotations: Annotations) => Promise<void>;
}

export const test = base.extend<{ lang: Lang; m: Manual }>({
  lang: ["en", { option: true }],
  m: async ({ page, lang }, use) => {
    await page.addInitScript((l) => localStorage.setItem("am.lang", l), lang);
    const t = (key: string) => label(lang, key);
    const text = (key: string) => page.locator(`[data-amt-id="${key}"]`).first();
    const field = (key: string) => page.locator(`label:has([data-amt-id="${key}"])`).first().locator("xpath=..");
    const columns = page.locator("main .grid-cols-12").first();
    await use({
      page,
      t,
      text,
      field,
      button: (key) => page.getByRole("button", { name: t(key), exact: true }).first(),
      card: (title) => page.locator(`section:has([data-amt-id="${title}"])`).first(),
      left: columns.locator("> div").first(),
      right: columns.locator("> div").nth(1),
      choose: async (key, option) => {
        await page.getByLabel(t(key).trim(), { exact: true }).click();
        await page.getByRole("option", { name: option }).click();
      },
      shot: (name, annotations) => capture(page, new URL(`../${lang}/img/${name}`, import.meta.url).pathname, annotations),
    });
  },
});

export { expect } from "@playwright/test";
