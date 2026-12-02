// The map of the home page: Belize on a white sheet, its graticule and
// contour lines, then the travel time spreading from the health facilities.
// Grids come from public/belize (scripts/belize.sh): 16-bit values in the red
// and green bytes of a PNG.
import { contours } from "d3-contour";

interface Meta {
  width: number;
  height: number;
  cell_m: number;
  travel_time_unit_s: number;
  unreached: number;
  elevation: { scale: number; offset: number };
  facilities: [number, number][];
  graticule: { label: string; line: [number, number][] }[];
  ferries: [number, number][][];
}

type Ring = [number, number][];
type MultiPolygon = { coordinates: Ring[][] };

/** Last travel time shown, hours; farther stays white. */
const END_H = 6;
/** Bands of the fill, minutes, and their colours (light to dark: far to near). */
const BANDS = [30, 60, 120, 240, 360];
const COLOURS = ["#1f4e6b", "#32769e", "#6a9ec0", "#a9c8dc", "#dce9f2"];
const SPREAD_MS = 11000;
const FACILITIES_MS = 900;
const SVG = "http://www.w3.org/2000/svg";

async function grid(url: string, size: number): Promise<Uint16Array> {
  const blob = await (await fetch(url)).blob();
  const bitmap = await createImageBitmap(blob, { colorSpaceConversion: "none", premultiplyAlpha: "none" });
  const canvas = new OffscreenCanvas(bitmap.width, bitmap.height);
  const context = canvas.getContext("2d", { willReadFrequently: true });
  if (context === null) throw new Error("no 2D canvas");
  context.drawImage(bitmap, 0, 0);
  const rgba = context.getImageData(0, 0, bitmap.width, bitmap.height).data;
  const values = new Uint16Array(size);
  for (let i = 0; i < size; i++) values[i] = ((rgba[i * 4] ?? 0) << 8) | (rgba[i * 4 + 1] ?? 0);
  return values;
}

const element = <K extends keyof SVGElementTagNameMap>(name: K, attributes: Record<string, string | number>) => {
  const e = document.createElementNS(SVG, name);
  for (const [k, v] of Object.entries(attributes)) e.setAttribute(k, String(v));
  return e;
};

/** Area of a ring, in cells. */
const areaOf = (ring: Ring) => Math.abs(ring.reduce((a, [x, y], i) => { const [u, v] = ring[(i + 1) % ring.length] ?? [x, y]; return a + x * v - u * y; }, 0)) / 2;

/** SVG path of polygons in grid coordinates; rings smaller than `least` cells are left out (specks). */
function pathOf(shape: MultiPolygon, least = 0): string {
  let d = "";
  for (const polygon of shape.coordinates) {
    for (const ring of polygon) {
      if (least > 0 && areaOf(ring) < least) continue;
      ring.forEach(([x, y], i) => {
        d += `${i === 0 ? "M" : "L"}${x.toFixed(1)} ${y.toFixed(1)}`;
      });
      d += "Z";
    }
  }
  return d;
}

const hours = (minutes: number) => `${String(Math.floor(minutes / 60)).padStart(2, "0")}:${String(Math.floor(minutes % 60)).padStart(2, "0")}`;

export async function mountMap(frame: HTMLElement, replay: HTMLButtonElement) {
  const base = new URL("belize/", document.baseURI);
  const meta = (await (await fetch(new URL("belize.json", base))).json()) as Meta;
  const { width: W, height: H } = meta;
  const size = W * H;
  const [travel, elevation] = await Promise.all([
    grid(new URL("travel-time.png", base).href, size),
    grid(new URL("elevation.png", base).href, size),
  ]);
  const unit = meta.travel_time_unit_s / 60;
  // Minutes per cell; unreached cells are far beyond the end.
  const minutes = new Float32Array(size);
  for (let i = 0; i < size; i++) minutes[i] = travel[i] === meta.unreached ? 1e9 : (travel[i] ?? 0) * unit;

  // The sheet: graticule, contour lines, outline of the region.
  const svg = element("svg", { viewBox: `0 0 ${W} ${H}`, "aria-hidden": "true", overflow: "hidden" });
  const under = element("g", {});
  const over = element("g", {});
  svg.append(under);
  const canvas = document.createElement("canvas");
  canvas.width = W;
  canvas.height = H;
  canvas.setAttribute("aria-hidden", "true");
  const top = element("svg", { viewBox: `0 0 ${W} ${H}`, "aria-hidden": "true", overflow: "hidden" });
  top.append(over);
  frame.append(svg, canvas, top);

  for (const { label, line } of meta.graticule) {
    under.append(element("polyline", { points: line.map((p) => p.join(",")).join(" "), fill: "none", stroke: "#d5dade", "stroke-width": 0.6, "vector-effect": "non-scaling-stroke" }));
    // Meridians are labelled at the bottom edge, parallels at the left one.
    const meridian = label.endsWith("W");
    const inside = line.filter(([x, y]) => x >= 0 && x <= W && y >= 0 && y <= H);
    const at = meridian ? inside.reduce((a, b) => (b[1] > a[1] ? b : a), inside[0] ?? [0, 0]) : inside.reduce((a, b) => (b[0] < a[0] ? b : a), inside[0] ?? [0, 0]);
    if (inside.length > 0 && (meridian ? at[0] > 20 && at[0] < W - 20 : at[1] > 20 && at[1] < H - 40)) {
      const text = element("text", meridian ? { x: at[0] + 4, y: H - 6 } : { x: 4, y: at[1] - 5 });
      text.setAttribute("class", "label");
      text.textContent = label;
      over.append(text);
    }
  }

  const metres = new Float32Array(size);
  for (let i = 0; i < size; i++) {
    const v = elevation[i] ?? 0;
    metres[i] = v === 0 ? -100 : v / meta.elevation.scale - meta.elevation.offset;
  }
  // One more cell on each side, copied from the edge: lines closing along the
  // border of the grid fall outside the sheet, which hides them.
  const padded = new Array<number>((W + 2) * (H + 2));
  for (let y = 0; y < H + 2; y++) {
    for (let x = 0; x < W + 2; x++) padded[y * (W + 2) + x] = metres[Math.min(H - 1, Math.max(0, y - 1)) * W + Math.min(W - 1, Math.max(0, x - 1))] ?? 0;
  }
  const relief = element("g", { transform: "translate(-1 -1)" });
  under.append(relief);
  // The coast (above 0.5 m), then every 100 m, each 500 m darker.
  const levels = [0.5, ...Array.from({ length: 22 }, (_, i) => (i + 1) * 100)];
  for (const shape of contours().size([W + 2, H + 2]).smooth(true).thresholds(levels)(padded)) {
    const coast = shape.value < 1;
    const major = coast || shape.value % 500 === 0;
    relief.append(
      element("path", {
        d: pathOf(shape as unknown as MultiPolygon, 6),
        fill: "none",
        stroke: "#000",
        // The coast leads; contour lines stay in the background.
        "stroke-opacity": coast ? 0.62 : major ? 0.2 : 0.09,
        "stroke-width": coast ? 0.7 : 0.5,
        "vector-effect": "non-scaling-stroke",
      }),
    );
  }
  const region = Array.from(travel, (v) => (v === meta.unreached ? 0 : 1));
  const [outline] = contours().size([W, H]).smooth(true).thresholds([0.5])(region);
  if (outline) over.append(element("path", { d: pathOf(outline as unknown as MultiPolygon), fill: "none", stroke: "#000", "stroke-width": 1, "vector-effect": "non-scaling-stroke" }));

  // Ferries: dashed, they carry the travel time to the islands.
  for (const line of meta.ferries) {
    over.append(element("polyline", { points: line.map((p) => p.join(",")).join(" "), fill: "none", stroke: "#000", "stroke-opacity": 0.38, "stroke-width": 0.6, "stroke-dasharray": "2 3", "vector-effect": "non-scaling-stroke" }));
  }

  // What moves: the front of the travel time, the facilities, the clock.
  const front = element("path", { fill: "none", stroke: "#1f4e6b", "stroke-width": 1.4, "vector-effect": "non-scaling-stroke" });
  over.append(front);
  const dots = element("g", {});
  for (const [x, y] of meta.facilities) dots.append(element("circle", { cx: x, cy: y, r: 3.2, fill: "#000", stroke: "#fff", "stroke-width": 1, "vector-effect": "non-scaling-stroke", opacity: 0 }));
  over.append(dots);
  const clock = element("text", { x: W - 8, y: 26, "text-anchor": "end" });
  clock.setAttribute("class", "clock");
  over.append(clock);
  const km = 20000 / meta.cell_m;
  const scale = element("g", { transform: `translate(${W - 8 - km} ${H - 22})` });
  scale.append(element("rect", { x: 0, y: 0, width: km, height: 2.5, fill: "#000" }));
  const kmLabel = element("text", { x: km, y: 16, "text-anchor": "end" });
  kmLabel.setAttribute("class", "label");
  kmLabel.textContent = "20 km";
  scale.append(kmLabel);
  over.append(scale);
  const legend = element("g", { transform: `translate(${W - 8} 46)`, opacity: 0 });
  BANDS.forEach((b, i) => {
    const y = i * 17;
    legend.append(element("rect", { x: -12, y, width: 12, height: 12, fill: COLOURS[i] ?? "#000" }));
    const t = element("text", { x: -18, y: y + 10, "text-anchor": "end" });
    t.setAttribute("class", "label");
    t.textContent = `≤ ${b < 60 ? `${b} min` : `${b / 60} h`}`;
    legend.append(t);
  });
  over.append(legend);

  const context = canvas.getContext("2d");
  if (context === null) return;
  const image = context.createImageData(W, H);
  const rgb = COLOURS.map((c) => [1, 3, 5].map((i) => parseInt(c.slice(i, i + 2), 16)));
  const band = new Uint8Array(size);
  for (let i = 0; i < size; i++) {
    const m = minutes[i] ?? 1e9;
    const b = BANDS.findIndex((limit) => m <= limit);
    band[i] = b < 0 ? 255 : b;
  }
  /** Fill every cell reached by `t` minutes. */
  const paint = (t: number) => {
    const data = image.data;
    for (let i = 0; i < size; i++) {
      const b = band[i] ?? 255;
      if (b !== 255 && (minutes[i] ?? 1e9) <= t) {
        const c = rgb[b] ?? [0, 0, 0];
        data[i * 4] = c[0] ?? 0;
        data[i * 4 + 1] = c[1] ?? 0;
        data[i * 4 + 2] = c[2] ?? 0;
        data[i * 4 + 3] = 235;
      } else data[i * 4 + 3] = 0;
    }
    context.putImageData(image, 0, 0);
  };
  // The front on a grid twice coarser: one contour per frame stays cheap.
  const W2 = Math.ceil(W / 2);
  const H2 = Math.ceil(H / 2);
  const coarse = new Float32Array(W2 * H2);
  for (let y = 0; y < H2; y++) {
    for (let x = 0; x < W2; x++) coarse[y * W2 + x] = -Math.min(minutes[2 * y * W + 2 * x] ?? 1e9, 1e6);
  }
  const frontAt = contours().size([W2, H2]).smooth(true);
  const coarseValues = Array.from(coarse);
  const drawFront = (t: number) => {
    // Cells reached by t are those of -minutes ≥ -t.
    const [shape] = frontAt.thresholds([-t])(coarseValues);
    front.setAttribute("d", shape ? pathOf(shape as unknown as MultiPolygon) : "");
    front.setAttribute("transform", "scale(2)");
  };

  const still = window.matchMedia("(prefers-reduced-motion: reduce)");
  let raf = 0;
  const end = END_H * 60;
  const finish = () => {
    paint(end);
    front.setAttribute("d", "");
    clock.textContent = `${hours(end)} h`;
    for (const c of dots.children) c.setAttribute("opacity", "1");
    legend.setAttribute("opacity", "1");
    replay.hidden = still.matches;
  };
  const play = () => {
    cancelAnimationFrame(raf);
    replay.hidden = true;
    legend.setAttribute("opacity", "0");
    paint(-1);
    const start = performance.now();
    let last = -1;
    const step = (now: number) => {
      const elapsed = now - start;
      [...dots.children].forEach((c, i) => c.setAttribute("opacity", elapsed > (i / dots.children.length) * FACILITIES_MS ? "1" : "0"));
      const p = Math.min(1, Math.max(0, (elapsed - FACILITIES_MS) / SPREAD_MS));
      // Slow at first, so the roads show; then the long walks.
      const t = end * p ** 1.6;
      if (p >= 1) return finish();
      if (now - last > 33) {
        last = now;
        paint(t);
        drawFront(Math.max(t, 0.5));
        clock.textContent = `${hours(t)} h`;
      }
      raf = requestAnimationFrame(step);
    };
    raf = requestAnimationFrame(step);
  };
  replay.addEventListener("click", play);
  if (still.matches) return finish();
  // It plays once it is seen.
  const seen = new IntersectionObserver(
    (entries) => {
      if (entries.some((e) => e.isIntersecting)) {
        seen.disconnect();
        play();
      }
    },
    { threshold: 0.35 },
  );
  seen.observe(frame);
  finish();
  replay.hidden = true;
}
