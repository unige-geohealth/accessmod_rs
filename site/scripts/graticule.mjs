// Lines of the graticule over Belize, every 0.5°, sampled every 0.02°:
// "lon lat" lines for gdaltransform, a blank line between two lines.
const step = 0.02;
const lines = [];
for (let lon = -90; lon <= -86.5; lon += 0.5) {
  const l = [];
  for (let lat = 15; lat <= 19.5 + 1e-9; lat += step) l.push(`${lon} ${lat.toFixed(4)}`);
  lines.push(l);
}
for (let lat = 15.5; lat <= 19; lat += 0.5) {
  const l = [];
  for (let lon = -90; lon <= -86.5 + 1e-9; lon += step) l.push(`${lon.toFixed(4)} ${lat}`);
  lines.push(l);
}
// gdaltransform keeps one point per line: lines are rebuilt from their lengths.
console.error(JSON.stringify(lines.map((l) => l.length)));
console.log(lines.flat().join("\n"));
