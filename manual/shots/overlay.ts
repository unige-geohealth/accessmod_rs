// The annotations of the screenshots: one style, four elements, one meaning
// each (manual/STYLE.md, "Annotations"). Drawn in the page as an SVG above
// the interface, in document coordinates, then removed.
import { mkdirSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";
import type { Locator, Page } from "@playwright/test";

/** A numbered control. With `frame`, a rectangle around an area carries the number, on its top left corner (right when the left would hide text). */
export type Mark = Locator | { frame: Locator | readonly Locator[]; corner?: "right" };

export interface Annotations {
  /** What the figure shows: an element, or several (their common box). */
  target: Locator | readonly Locator[];
  /** Numbered 1, 2, … in reading order. */
  marks?: readonly Mark[];
  /** A drag, from an element to another. */
  drag?: { from: Locator; to: Locator };
  /** Everything else is faded. */
  focus?: Locator;
  /** A dialog: nothing of the page behind it. */
  dialog?: boolean;
}

interface Box {
  x: number;
  y: number;
  width: number;
  height: number;
}

/** Absent from the interface; 7:1 with white. manual/ui.lua and theme.scss use the same. */
const COLOUR = "#a3006f";
const RADIUS = 11;
const STROKE = 2;
const FRAME_MARGIN = 4;
/** Room around the target: holds the marks in the margin. */
const MARGIN = 16;
/** Less below: nothing of what follows. */
const BELOW = 6;
/** Wider captures are scaled down to the page (figures.lua): annotations grow as much. */
const PAGE_PX = 850;
const MAX_MARKS = 9;

async function boxOf(page: Page, what: Locator | readonly Locator[]): Promise<Box> {
  const scroll = await page.evaluate(() => ({ x: window.scrollX, y: window.scrollY }));
  const boxes = await Promise.all(
    ("length" in what ? what : [what]).map(async (l) => {
      const box = await l.boundingBox();
      if (box === null || box.width === 0 || box.height === 0) throw new Error(`not on the screen: ${String(l)}`);
      return box;
    }),
  );
  const x = Math.min(...boxes.map((b) => b.x));
  const y = Math.min(...boxes.map((b) => b.y));
  const right = Math.max(...boxes.map((b) => b.x + b.width));
  const bottom = Math.max(...boxes.map((b) => b.y + b.height));
  return { x: x + scroll.x, y: y + scroll.y, width: right - x, height: bottom - y };
}

const inside = (p: { x: number; y: number }, b: Box) => p.x >= b.x && p.x <= b.x + b.width && p.y >= b.y && p.y <= b.y + b.height;

/** Capture `target` with its annotations as `<path>.png`, and what the manual checks as `<path>.json`. */
export async function capture(page: Page, path: string, { target, marks = [], drag, focus, dialog = false }: Annotations) {
  if (marks.length > MAX_MARKS) throw new Error(`${path}: ${marks.length} marks, ${MAX_MARKS} at most; make two figures`);
  // Pointer and focus leave no trace; what loads or moves has settled.
  await page.mouse.move(0, 0);
  await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
  await page.waitForTimeout(400);

  const box = await boxOf(page, target);
  const size = await page.evaluate(() => ({ width: document.documentElement.scrollWidth, height: document.documentElement.scrollHeight }));
  const margin = dialog ? 0 : MARGIN;
  const left = Math.max(0, box.x - margin);
  const top = Math.max(0, box.y - margin);
  const clip: Box = {
    x: left,
    y: top,
    width: Math.min(size.width, box.x + box.width + margin) - left,
    height: Math.min(size.height, box.y + box.height + Math.min(margin, BELOW)) - top,
  };
  const scale = Math.max(1, clip.width / PAGE_PX);
  const radius = RADIUS * scale;
  const stroke = STROKE * scale;
  const svg: string[] = [];

  if (focus !== undefined) {
    const f = await boxOf(page, focus);
    const hole = `M${f.x - 4} ${f.y - 4}h${f.width + 8}v${f.height + 8}h${-(f.width + 8)}z`;
    svg.push(`<path fill="#fff" fill-opacity="0.6" fill-rule="evenodd" d="M${clip.x} ${clip.y}h${clip.width}v${clip.height}h${-clip.width}z${hole}"/>`);
  }

  const discs: { x: number; y: number }[] = [];
  for (const [i, mark] of marks.entries()) {
    const framed = "frame" in mark;
    const b = await boxOf(page, framed ? mark.frame : mark);
    let at: { x: number; y: number };
    if (framed) {
      const m = FRAME_MARGIN * scale;
      // A frame never leaves the figure.
      const x = Math.max(clip.x + stroke, b.x - m);
      const y = Math.max(clip.y + stroke, b.y - m);
      const width = Math.min(clip.x + clip.width - stroke, b.x + b.width + m) - x;
      const height = Math.min(clip.y + clip.height - stroke, b.y + b.height + m) - y;
      svg.push(`<rect x="${x}" y="${y}" width="${width}" height="${height}" fill="none" stroke="${COLOUR}" stroke-width="${stroke}"/>`);
      // Outside its corner where there is room: it hides no text either.
      const out = radius * 0.6;
      at = { x: mark.corner === "right" ? Math.min(clip.x + clip.width - radius, x + width + out) : Math.max(clip.x + radius, x - out), y: Math.max(clip.y + radius, y - out) };
    } else {
      // In the left margin, level with the first line: it hides no text.
      at = { x: Math.max(clip.x + radius, b.x - radius - 4 * scale), y: b.y + Math.min(b.height / 2, 10) };
    }
    if (!inside(at, clip)) throw new Error(`${path}: mark ${i + 1} is outside the figure`);
    const close = discs.findIndex((d) => Math.hypot(d.x - at.x, d.y - at.y) < 2 * radius);
    if (close >= 0) throw new Error(`${path}: marks ${close + 1} and ${i + 1} overlap`);
    const last = discs.at(-1);
    if (last !== undefined && at.y < last.y - radius && at.x < last.x + radius) throw new Error(`${path}: mark ${i + 1} is not in reading order`);
    discs.push(at);
  }
  for (const [i, { x, y }] of discs.entries()) {
    svg.push(
      `<circle cx="${x}" cy="${y}" r="${radius}" fill="${COLOUR}" stroke="#fff" stroke-width="${stroke * 0.75}"/>`,
      `<text x="${x}" y="${y}" dy="0.36em" text-anchor="middle" font-family="Source Sans 3 Variable, Source Sans 3, sans-serif" font-weight="700" font-size="${14 * scale}" fill="#fff">${i + 1}</text>`,
    );
  }

  if (drag !== undefined) {
    const [a, b] = [await boxOf(page, drag.from), await boxOf(page, drag.to)];
    const from = { x: a.x + a.width * 0.75, y: a.y + a.height / 2 };
    const to = { x: b.x + b.width * 0.75, y: b.y + b.height / 2 };
    svg.push(
      `<defs><marker id="am-head" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="6" markerHeight="6" orient="auto"><path d="M0 0L10 5L0 10z" fill="${COLOUR}"/></marker></defs>`,
      `<circle cx="${from.x}" cy="${from.y}" r="${5 * scale}" fill="${COLOUR}"/>`,
      `<line x1="${from.x}" y1="${from.y}" x2="${to.x}" y2="${to.y}" stroke="${COLOUR}" stroke-width="${stroke}" marker-end="url(#am-head)"/>`,
    );
  }

  await page.evaluate(
    ({ content, width, height }) => {
      const overlay = document.createElementNS("http://www.w3.org/2000/svg", "svg");
      overlay.id = "am-overlay";
      overlay.setAttribute("style", `position:absolute;left:0;top:0;width:${width}px;height:${height}px;z-index:99999;pointer-events:none`);
      overlay.innerHTML = content;
      document.documentElement.append(overlay);
    },
    { content: svg.join(""), ...size },
  );
  mkdirSync(dirname(path), { recursive: true });
  await page.screenshot({ path: `${path}.png`, clip, fullPage: true, animations: "disabled" });
  await page.evaluate(() => document.getElementById("am-overlay")?.remove());
  writeFileSync(`${path}.json`, `${JSON.stringify({ width: Math.round(clip.width), marks: marks.length })}\n`);
}
