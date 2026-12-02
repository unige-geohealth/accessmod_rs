import "@fontsource-variable/geist";
import "@fontsource-variable/geist-mono";
import "./style.css";
import { mountMap } from "./map";
import release from "./release.json";

type Platform = (typeof release.platforms)[number];

const byId = (id: string) => document.getElementById(id);

/** The visitor's platform, as far as the browser tells it. */
async function detect(): Promise<string | null> {
  const nav = navigator as Navigator & {
    userAgentData?: { platform: string; getHighEntropyValues(h: string[]): Promise<{ architecture?: string }> };
  };
  const ua = navigator.userAgent;
  const platform = nav.userAgentData?.platform ?? ua;
  const arch = nav.userAgentData ? (await nav.userAgentData.getHighEntropyValues(["architecture"]).catch(() => ({ architecture: undefined }))).architecture : undefined;
  if (/mac/i.test(platform)) return arch === "x86" ? "mac-intel" : "mac-arm";
  if (/win/i.test(platform)) return "windows";
  if (/android|iphone|ipad/i.test(ua)) return null;
  if (/linux/i.test(platform)) return arch === "arm" || /aarch64|arm64/i.test(ua) ? "linux-arm" : "linux-x64";
  return null;
}

const megabytes = (bytes: number) => `${(bytes / 1e6).toFixed(0)} MB`;

function platformBlock(p: Platform, yours: boolean): HTMLElement {
  const block = document.createElement("div");
  block.className = yours ? "platform yours" : "platform";
  block.id = `get-${p.id}`;
  const title = document.createElement("h3");
  title.textContent = p.name;
  const list = document.createElement("ul");
  list.className = "files";
  for (const f of p.files) {
    const item = document.createElement("li");
    if (f.installer) item.className = "installer";
    const link = document.createElement("a");
    link.href = f.url;
    link.textContent = f.label;
    const size = document.createElement("span");
    size.className = "size";
    size.textContent = megabytes(f.size);
    item.append(link, size);
    if (f.sha256 !== null) {
      const sum = document.createElement("a");
      sum.className = "sum";
      sum.href = f.sha256;
      sum.textContent = "SHA-256";
      item.append(sum);
    }
    list.append(item);
  }
  block.append(title, list);
  return block;
}

async function downloads() {
  const line = byId("release-line");
  if (line) {
    line.innerHTML = "";
    const link = document.createElement("a");
    link.href = release.url;
    link.textContent = `${release.prerelease ? "Preview" : "Version"} ${release.version}`;
    line.append(link, `, published on ${new Date(release.date).toLocaleDateString("en-GB", { day: "numeric", month: "long", year: "numeric" })}.`);
  }
  const yours = await detect();
  const ordered = [...release.platforms].sort((a, b) => Number(b.id === yours) - Number(a.id === yours));
  byId("platforms")?.replaceChildren(...ordered.map((p) => platformBlock(p, p.id === yours)));
  const hero = byId("hero-download");
  if (hero && release.prerelease) hero.textContent = "Download the preview";
  const mine = release.platforms.find((p) => p.id === yours);
  if (hero instanceof HTMLAnchorElement && mine !== undefined) {
    hero.textContent = release.prerelease ? `Download the preview for ${mine.os}` : `Download for ${mine.os}`;
    hero.href = `#get-${mine.id}`;
  }
  const version = byId("hero-version");
  if (version) version.textContent = `${release.prerelease ? "Preview" : "Version"} ${release.version}, free and open source. Windows, macOS and Linux.`;
}

void downloads();

/** The headline names one service after another, typed, and ends on the general case. */
function typeServices(word: HTMLElement) {
  const box = word.parentElement ?? word;
  const words = ["clinic", "school", "water point", "market", "service"];
  // Its widest form, held: the lines of the headline never move.
  const widest = Math.max(
    ...words.map((w) => {
      word.textContent = w;
      return box.getBoundingClientRect().width;
    }),
  );
  box.style.minWidth = `${Math.ceil(widest)}px`;
  word.textContent = words[0] ?? "";
  const pause = (ms: number) => new Promise((done) => setTimeout(done, ms));
  return async () => {
    box.classList.add("typing");
    for (const next of words.slice(1)) {
      await pause(1400);
      for (let n = (word.textContent ?? "").length; n >= 0; n--) {
        word.textContent = (word.textContent ?? "").slice(0, n);
        await pause(45);
      }
      for (let n = 1; n <= next.length; n++) {
        word.textContent = next.slice(0, n);
        await pause(85);
      }
    }
    box.classList.remove("typing");
  };
}
const frame = document.querySelector<HTMLElement>("#map .map-frame");
const replay = byId("replay");
const word = byId("word");
if (word) {
  if (window.matchMedia("(prefers-reduced-motion: reduce)").matches) word.textContent = "service";
  else {
    // Fonts first: the width held is the one of the final type.
    void document.fonts.ready.then(() => {
      const type = typeServices(word);
      // After the map, so that one thing moves at a time; at once when the map is out of sight (a phone).
      let started = false;
      const start = () => {
        if (!started) void type();
        started = true;
      };
      frame?.addEventListener("played", start, { once: true });
      if (frame && frame.getBoundingClientRect().top > window.innerHeight * 0.6) setTimeout(start, 1500);
    });
  }
}
if (frame && replay instanceof HTMLButtonElement) void mountMap(frame, replay);
