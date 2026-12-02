// Pack the grids of belize.sh into PNG (16-bit values in the red and green
// bytes: decoded exactly with a canvas) and the rest into belize.json.
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { deflateSync } from "node:zlib";

const [tmp, out] = process.argv.slice(2);
const W = (498000 - 211500) / 500;
const H = (2095500 - 1707500) / 500;
const X0 = 211500;
const Y0 = 2095500;
const UNIT_S = 30;
const NONE = 65535;

function crc32(buf) {
  let c = ~0;
  for (const b of buf) {
    c ^= b;
    for (let k = 0; k < 8; k++) c = (c >>> 1) ^ (0xedb88320 & -(c & 1));
  }
  return ~c >>> 0;
}
function chunk(type, data) {
  const head = Buffer.alloc(8);
  head.writeUInt32BE(data.length, 0);
  head.write(type, 4, "ascii");
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(Buffer.concat([head.subarray(4), data])), 0);
  return Buffer.concat([head, data, crc]);
}
/** RGB PNG of 16-bit values: red the high byte, green the low one. */
function png(values) {
  const rows = Buffer.alloc(H * (1 + W * 3));
  for (let y = 0; y < H; y++) {
    rows[y * (1 + W * 3)] = 0;
    for (let x = 0; x < W; x++) {
      const v = values[y * W + x];
      const at = y * (1 + W * 3) + 1 + x * 3;
      rows[at] = v >> 8;
      rows[at + 1] = v & 255;
    }
  }
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(W, 0);
  ihdr.writeUInt32BE(H, 4);
  ihdr.set([8, 2, 0, 0, 0], 8);
  return Buffer.concat([
    Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
    chunk("IHDR", ihdr),
    chunk("IDAT", deflateSync(rows, { level: 9 })),
    chunk("IEND", Buffer.alloc(0)),
  ]);
}
const grid = (name) => {
  const b = readFileSync(join(tmp, name));
  const f = new Float32Array(b.buffer, b.byteOffset, W * H);
  if (b.length !== W * H * 4) throw new Error(`${name}: ${b.length} bytes, ${W * H * 4} expected`);
  return f;
};

const tt = grid("tt.f32");
const country = readFileSync(join(tmp, "country.u8"));
for (let i = 0; i < W * H; i++) if (country[i] === 0) tt[i] = -1;
writeFileSync(join(out, "travel-time.png"), png(Uint16Array.from(tt, (s) => (s >= 0 ? Math.min(NONE - 1, Math.round(s / UNIT_S)) : NONE))));
const dem = grid("dem.f32");
// Metres × 4 + 400: sea and depressions stay positive; NoData is 0.
writeFileSync(join(out, "elevation.png"), png(Uint16Array.from(dem, (m) => (m > -9000 ? Math.round((m + 100) * 4) : 0))));

const cell = (x, y) => [Math.round(((x - X0) / 500) * 10) / 10, Math.round(((Y0 - y) / 500) * 10) / 10];
const counts = JSON.parse(readFileSync(join(tmp, "graticule.counts"), "utf8"));
const points = readFileSync(join(tmp, "graticule.utm"), "utf8").trim().split("\n").map((l) => l.split(/\s+/).map(Number));
const graticule = [];
let at = 0;
let n = 0;
for (const length of counts) {
  const line = points.slice(at, at + length).map(([x, y]) => cell(x, y));
  at += length;
  const isLon = n++ < 8;
  graticule.push({ label: isLon ? `${Math.abs(-90 + (n - 1) * 0.5)}°W` : `${15.5 + (n - 9) * 0.5}°N`, line });
}
const [header, ...rows] = readFileSync(join(tmp, "facilities.csv"), "utf8").trim().split("\n");
const cols = header.split(",");
const facilities = rows.map((r) => {
  const v = r.split(",");
  return cell(Number(v[cols.indexOf("X")]), Number(v[cols.indexOf("Y")]));
});
const ferries = JSON.parse(readFileSync(join(tmp, "ferries.geojson"), "utf8")).features.map((f) => f.geometry.coordinates.map(([x, y]) => cell(x, y)));
writeFileSync(
  join(out, "belize.json"),
  `${JSON.stringify({ width: W, height: H, cell_m: 500, travel_time_unit_s: UNIT_S, unreached: NONE, elevation: { scale: 4, offset: 100 }, facilities, graticule, ferries })}\n`,
);
