// The latest release of AccessMod (pre-releases included) as src/release.json:
// version, date, and per platform its installers and archive, with sizes.
// Read with `gh` (or GITHUB_TOKEN in CI). The file is committed, so the page
// builds offline with the last one written.
import { execFileSync } from "node:child_process";
import { writeFileSync } from "node:fs";

const REPO = "unige-geohealth/accessmod_rs";
const api = (path) =>
  process.env.GITHUB_TOKEN
    ? fetch(`https://api.github.com/${path}`, { headers: { authorization: `Bearer ${process.env.GITHUB_TOKEN}` } }).then((r) => r.json())
    : Promise.resolve(JSON.parse(execFileSync("gh", ["api", path], { encoding: "utf8" })));

const PLATFORMS = [
  { id: "mac-arm", os: "macOS", name: "macOS, Apple silicon", target: "aarch64-apple-darwin" },
  { id: "mac-intel", os: "macOS", name: "macOS, Intel", target: "x86_64-apple-darwin" },
  { id: "windows", os: "Windows", name: "Windows", target: "x86_64-pc-windows-msvc" },
  { id: "linux-x64", os: "Linux", name: "Linux, x86-64", target: "x86_64-unknown-linux-gnu" },
  { id: "linux-arm", os: "Linux", name: "Linux, ARM64", target: "aarch64-unknown-linux-gnu" },
];
const KINDS = [
  { suffix: ".dmg", label: "Disk image (.dmg)", installer: true },
  { suffix: "-setup.exe", label: "Installer (.exe)", installer: true },
  { suffix: ".deb", label: "Debian, Ubuntu (.deb)", installer: true },
  { suffix: ".AppImage", label: "Other distributions (.AppImage)", installer: true },
  { suffix: ".tar.gz", label: "Command line and server (.tar.gz)", installer: false },
  { suffix: ".zip", label: "Command line and server (.zip)", installer: false },
];

const releases = await api(`repos/${REPO}/releases?per_page=10`);
const release = releases.find((r) => !r.draft);
if (release === undefined) throw new Error(`no release in ${REPO}`);
const assets = new Map(release.assets.map((a) => [a.name, a]));
const platforms = PLATFORMS.map((p) => ({
  ...p,
  files: release.assets
    .filter((a) => a.name.includes(p.target) && !a.name.endsWith(".sha256"))
    .flatMap((a) => {
      const kind = KINDS.find((k) => a.name.endsWith(`${p.target}${k.suffix}`));
      if (kind === undefined) return [];
      const sum = assets.get(`${a.name}.sha256`);
      return [{ name: a.name, label: kind.label, installer: kind.installer, size: a.size, url: a.browser_download_url, sha256: sum?.browser_download_url ?? null }];
    })
    .sort((a, b) => Number(b.installer) - Number(a.installer)),
}));
const out = { version: release.tag_name.replace(/^v/, ""), date: release.published_at.slice(0, 10), prerelease: release.prerelease, url: release.html_url, platforms };
writeFileSync(new URL("../src/release.json", import.meta.url), `${JSON.stringify(out, null, 2)}\n`);
console.log(`release ${out.version}: ${platforms.map((p) => `${p.id} ${p.files.length}`).join(", ")}`);
