// Builds the GitHub README demo GIF by driving the real gui.html in headless
// Chrome: feeds it a realistic tray snapshot, then performs real interactions
// (DPI drag, theme-toggle wave, Snap Tap, lighting change) while screenshotting
// every ~50 ms, and encodes the frames into an animated GIF.
//
// Run:  node make-demo.mjs        (from tools/gif)
import puppeteer from "puppeteer-core";
import pngjsPkg from "pngjs";
import gifencPkg from "gifenc";
const { PNG } = pngjsPkg;
const { GIFEncoder, quantize, applyPalette } = gifencPkg;
import { setTimeout as sleep } from "timers/promises";
import { writeFileSync } from "node:fs";

const CHROME = "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe";
const HTML =
  "file:///C:/Users/blaze/Documents/Strata/Workspace/razer-tray/src/gui.html";
const W = 780;
const H = 500;

const SNAP = {
  battery: "Mouse 87% · Keyboard 64%",
  mouse_name: "Viper V3 Pro",
  kb_name: "Huntsman V3 Pro TKL",
  dpi: 1550,
  dpi_max: 30000,
  poll: 1000,
  poll_rates: [125, 500, 1000, 2000, 4000, 8000],
  spk_name: "Speakers (Mako X)",
  status: "settings applied on startup",
  dark: true,
  back: "vol-down",
  forward: "vol-up",
  snap: false,
  keep: true,
  startup: true,
  rgb_mode: "rgb-wave",
  rgb_color: "#00ff66",
  brightness: 80,
  eq_presets: [
    ["flat", "Flat"],
    ["bass", "Bass boost"],
    ["voice", "Voice"],
  ],
  eq: "flat",
  eq_ready: true,
};

const browser = await puppeteer.launch({
  executablePath: CHROME,
  headless: true,
  args: ["--no-sandbox", "--hide-scrollbars", "--force-device-scale-factor=1"],
});
const page = await browser.newPage();
await page.setViewport({ width: W, height: H, deviceScaleFactor: 1 });
await page.goto(HTML, { waitUntil: "load" });
await page.evaluate((s) => window.applySnapshot(s), SNAP);
await sleep(400);

const frames = [];
let last = process.hrtime.bigint();
async function snap() {
  const buf = await page.screenshot({ type: "png" });
  frames.push({ buf, t: process.hrtime.bigint() });
}
// Screenshot as fast as the browser allows for the given real-time window.
async function captureFor(ms, gap = 45) {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    await snap();
    await sleep(gap);
  }
}

// 1. settle on the populated UI
await captureFor(700, 90);

// 2. drag the DPI slider
{
  const bb = await (await page.$("#dpi")).boundingBox();
  const y = bb.y + bb.height / 2;
  await page.mouse.move(bb.x + bb.width * 0.05, y);
  await page.mouse.down();
  for (let i = 1; i <= 14; i++) {
    await page.mouse.move(bb.x + bb.width * (0.05 + (0.45 * i) / 14), y);
    await snap();
    await sleep(35);
  }
  await page.mouse.up();
  await captureFor(500, 90);
}

// 3. theme toggle → water-wave reveal to light mode
await page.click("#dark");
await captureFor(1700, 45);
await captureFor(700, 120); // hold in light mode

// 4. toggle back → wave to dark mode
await page.click("#dark");
await captureFor(1700, 45);
await captureFor(500, 120);

// 5. Snap Tap on
await page.click("#snap");
await captureFor(600, 90);

// 6. lighting: switch effect + brightness drag
await page.select("#rgb", "rgb-spectrum");
await captureFor(500, 90);
{
  const bb = await (await page.$("#bright")).boundingBox();
  const y = bb.y + bb.height / 2;
  await page.mouse.move(bb.x + bb.width * 0.8, y);
  await page.mouse.down();
  for (let i = 1; i <= 8; i++) {
    await page.mouse.move(bb.x + bb.width * (0.8 - (0.35 * i) / 8), y);
    await snap();
    await sleep(35);
  }
  await page.mouse.up();
}
await captureFor(700, 120);

// static hero frame for the README top
writeFileSync("gui.png", frames[2].buf);

// encode
const enc = GIFEncoder();
let prev = frames[0].t;
for (const f of frames) {
  const png = PNG.sync.read(Buffer.from(f.buf));
  let delay = Math.round(Number(f.t - prev) / 1e6);
  delay = Math.max(40, Math.min(140, delay));
  prev = f.t;
  const palette = quantize(png.data, 256);
  const index = applyPalette(png.data, palette);
  enc.writeFrame(index, W, H, { palette, delay });
}
enc.finish();
writeFileSync("demo.gif", enc.bytes());
console.log(
  `frames=${frames.length} demo.gif=${(enc.bytes().length / 1e6).toFixed(2)}MB gui.png=${(frames[2].buf.length / 1e3).toFixed(0)}KB`,
);
await browser.close();