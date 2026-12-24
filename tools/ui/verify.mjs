// Headless checks for the figure gallery (tools/ui/make_gallery.sh) and the SVGs in it.
//
// Usage: node tools/ui/verify.mjs --root <gallery dir> [--shots <dir>] [--json <summary.json>]
//
// Gates, light and dark:
//   - pages: 0 axe-core violations, 0px horizontal overflow, 0 console errors or CSP violations,
//     0 non-local requests, bundled font loaded, controls >= 44x44 px when shown, at 1440x900,
//     1170x800, 1024x768, 1920x1080 and 390x844;
//   - Lighthouse performance >= 0.95, accessibility = 1, best-practices = 1 (mobile, desktop);
//   - every SVG: embedded font loaded, every frame label keeps >= 8% of its frame free as rendered
//     (getComputedTextLength), every other text ends inside the drawing.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const args = process.argv.slice(2);
let root = null;
let shotsDir = null;
let jsonOut = null;
for (let i = 0; i < args.length; i++) {
  const a = args[i];
  if (a === "--root") root = path.resolve(args[++i]);
  else if (a === "--shots") shotsDir = path.resolve(args[++i]);
  else if (a === "--json") jsonOut = path.resolve(args[++i]);
  else throw new Error(`unknown argument ${a}`);
}
assert.ok(root, "--root required");
if (shotsDir) fs.mkdirSync(shotsDir, { recursive: true });
const AXE_SRC = fs.readFileSync(path.join(HERE, "node_modules", "axe-core", "axe.min.js"), "utf8");
const VIEWPORTS = [[1440, 900], [1170, 800], [1024, 768], [1920, 1080], [390, 844]];
const THEMES = ["light", "dark"];
const FAMILY = "FD Mono";
const CHROME = [process.env.CHROME_BIN, "/opt/google/chrome/chrome", "/usr/bin/google-chrome"].filter(Boolean).find((c) => fs.existsSync(c));
assert.ok(CHROME, "Chrome not found; set CHROME_BIN");

const MIME = { ".html": "text/html; charset=utf-8", ".css": "text/css", ".svg": "image/svg+xml" };
const server = http.createServer((req, res) => {
  const name = path.basename(new URL(req.url, "http://localhost").pathname);
  const file = path.join(root, name);
  if (!name || !fs.existsSync(file) || !MIME[path.extname(name)]) {
    res.writeHead(name === "favicon.ico" ? 204 : 404);
    res.end();
    return;
  }
  res.writeHead(200, { "Content-Type": MIME[path.extname(name)], "X-Content-Type-Options": "nosniff", "Cache-Control": "no-store" });
  res.end(fs.readFileSync(file));
});
await new Promise((r) => server.listen(0, "localhost", r));
const BASE = `http://localhost:${server.address().port}`;

async function cdp(wsUrl) {
  const ws = new WebSocket(wsUrl);
  await new Promise((res, rej) => { ws.onopen = res; ws.onerror = rej; });
  let id = 0;
  const pending = new Map();
  const listeners = new Map();
  ws.onmessage = (ev) => {
    const m = JSON.parse(ev.data);
    if (m.id && pending.has(m.id)) {
      const { res, rej } = pending.get(m.id);
      pending.delete(m.id);
      m.error ? rej(new Error(m.error.message)) : res(m.result);
    } else if (m.method && listeners.has(m.method)) for (const fn of listeners.get(m.method)) fn(m.params);
  };
  return {
    send: (method, params = {}) => new Promise((res, rej) => { const mid = ++id; pending.set(mid, { res, rej }); ws.send(JSON.stringify({ id: mid, method, params })); }),
    on: (method, fn) => { if (!listeners.has(method)) listeners.set(method, []); listeners.get(method).push(fn); },
    close: () => ws.close(),
  };
}

const userData = fs.mkdtempSync(path.join(os.tmpdir(), "fds-ui-"));
const proc = spawn(CHROME, ["--headless=new", "--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage", "--hide-scrollbars", "--remote-debugging-port=0", `--user-data-dir=${userData}`, "about:blank"], { stdio: ["ignore", "pipe", "pipe"] });
const wsUrl = await new Promise((resolve, reject) => {
  let buf = "";
  const t = setTimeout(() => reject(new Error(`Chrome start timeout: ${buf}`)), 30000);
  proc.stderr.on("data", (d) => { buf += d.toString(); const m = buf.match(/DevTools listening on (ws:\/\/\S+)/); if (m) { clearTimeout(t); resolve(m[1]); } });
});
const browser = await cdp(wsUrl);
const { targetId } = await browser.send("Target.createTarget", { url: "about:blank" });
const page = await cdp(wsUrl.replace(/\/devtools\/browser\/.*/, `/devtools/page/${targetId}`));
const evalJson = async (expression) => {
  const r = await page.send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
  if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description || r.exceptionDetails.text);
  return r.result.value;
};
let consoleErrors = [];
let externalRequests = [];
page.on("Runtime.consoleAPICalled", (p) => { if (p.type === "error" || p.type === "warning") consoleErrors.push(p.args?.map((a) => a.value).join(" ")); });
page.on("Runtime.exceptionThrown", (p) => consoleErrors.push(p.exceptionDetails?.text));
page.on("Log.entryAdded", (p) => { if (p.entry.level === "error" || p.entry.level === "warning") consoleErrors.push(`${p.entry.source}: ${p.entry.text}`); });
page.on("Network.requestWillBeSent", (p) => { const u = p.request.url; if (!u.startsWith(BASE) && !u.startsWith("data:") && u !== "about:blank") externalRequests.push(u); });
for (const d of ["Page", "Runtime", "Network", "Log"]) await page.send(`${d}.enable`);

async function load(url, w, h) {
  consoleErrors = [];
  externalRequests = [];
  await page.send("Emulation.setDeviceMetricsOverride", { width: w, height: h, deviceScaleFactor: 1, mobile: w <= 480 });
  const loaded = new Promise((r) => page.on("Page.loadEventFired", r));
  await page.send("Page.navigate", { url });
  await loaded;
  await evalJson("document.fonts.ready.then(() => true)");
  await new Promise((r) => setTimeout(r, 100));
}
async function shot(name) {
  if (!shotsDir) return;
  const s = await page.send("Page.captureScreenshot", { format: "png", captureBeyondViewport: true });
  fs.writeFileSync(path.join(shotsDir, name), Buffer.from(s.data, "base64"));
}

const summary = { chrome: CHROME, pages: [], svgs: [], lighthouse: [] };
const METRICS = `(() => {
  const vis = (el) => { const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0 && getComputedStyle(el).visibility !== "hidden"; };
  const controls = Array.from(document.querySelectorAll("button, a[href], summary, select, input")).filter((el) => vis(el) && el.getBoundingClientRect().left >= 0);
  const undersized = controls.map((el) => { const r = el.getBoundingClientRect(); return { text: el.textContent.trim().slice(0, 30), w: Math.round(r.width), h: Math.round(r.height) }; }).filter((c) => c.w < 44 || c.h < 44);
  const families = Array.from(new Set(Array.from(document.fonts).filter((f) => f.status === "loaded").map((f) => f.family.replace(/^["']|["']$/g, ""))));
  const imgs = Array.from(document.images).map((i) => ({ src: i.getAttribute("src"), ok: i.complete && i.naturalWidth > 0 }));
  return { overflowPx: Math.max(0, document.documentElement.scrollWidth - window.innerWidth), theme: document.documentElement.getAttribute("data-theme"), controls: controls.length, undersized, families, imgs };
})()`;

for (const theme of THEMES) {
  const url = `${BASE}/index-${theme}.html`;
  for (const [w, h] of VIEWPORTS) {
    await load(url, w, h);
    const m = await evalJson(METRICS);
    await evalJson(`(() => { ${AXE_SRC}; return true; })()`);
    const axe = await evalJson(`axe.run(document, { resultTypes: ["violations"] }).then((r) => r.violations.map((v) => ({ id: v.id, nodes: v.nodes.length })))`);
    // focus the skip link: it must appear at >= 44 px
    const skip = await evalJson(`(() => { const a = document.querySelector(".skip"); a.focus(); const r = a.getBoundingClientRect(); return { w: r.width, h: r.height, left: r.left }; })()`);
    const tag = `index-${theme} ${w}x${h}`;
    assert.equal(m.theme, theme, tag);
    assert.equal(m.overflowPx, 0, `${tag}: overflow ${m.overflowPx}px`);
    assert.deepEqual(axe, [], `${tag}: axe ${JSON.stringify(axe)}`);
    assert.deepEqual(m.undersized, [], `${tag}: controls under 44px`);
    assert.ok(skip.h >= 44 && skip.w >= 44 && skip.left >= 0, `${tag}: focused skip link ${JSON.stringify(skip)}`);
    assert.ok(m.imgs.length === 3 && m.imgs.every((i) => i.ok), `${tag}: images ${JSON.stringify(m.imgs)}`);
    assert.ok(m.families.includes(FAMILY), `${tag}: font not loaded ${m.families}`);
    assert.deepEqual(consoleErrors, [], `${tag}: console ${JSON.stringify(consoleErrors)}`);
    assert.deepEqual(externalRequests, [], `${tag}: external ${JSON.stringify(externalRequests)}`);
    if ((w === 1440 && h === 900) || (w === 390 && h === 844)) await shot(`index-${theme}-${w}x${h}.png`);
    summary.pages.push({ page: `index-${theme}.html`, viewport: `${w}x${h}`, overflowPx: 0, axeViolations: 0, consoleErrors: 0, externalRequests: 0, skipLink: `${Math.round(skip.w)}x${Math.round(skip.h)}` });
  }
}

for (const svg of fs.readdirSync(root).filter((f) => f.endsWith(".svg")).sort()) {
  await load(`${BASE}/${svg}`, 1200, 900);
  const c = await evalJson(`(() => {
    const W = Number(document.documentElement.getAttribute("viewBox").split(" ")[2]);
    let min = 1, labels = 0, others = 0; const tight = [];
    for (const g of document.querySelectorAll("g.f")) {
      const r = g.querySelector("rect"), t = g.querySelector("text");
      if (!r || !t) continue;
      const rx = Number(r.getAttribute("x")), rw = Number(r.getAttribute("width"));
      const end = Number(t.getAttribute("x")) + t.getComputedTextLength();
      const room = (rx + rw - end) / rw; labels++;
      if (room < min) min = room;
      if (room < 0.08) tight.push({ text: t.textContent.slice(0, 40), room });
    }
    for (const t of document.querySelectorAll("text")) {
      if (t.closest("g.f")) continue;
      others++;
      const end = Number(t.getAttribute("x")) + t.getComputedTextLength();
      if (end > W - 24 + 0.5) tight.push({ text: t.textContent.slice(0, 40), end });
    }
    const fontOk = document.fonts.check('11px "FD Mono"') && Array.from(document.fonts).some((f) => f.family.includes("FD Mono") && f.status === "loaded");
    return { labels, others, minHeadroom: Number(min.toFixed(3)), tight, fontOk };
  })()`);
  assert.ok(c.fontOk, `${svg}: embedded font not loaded`);
  assert.deepEqual(c.tight, [], `${svg}: text without headroom ${JSON.stringify(c.tight)}`);
  assert.deepEqual(consoleErrors, [], `${svg}: console ${JSON.stringify(consoleErrors)}`);
  assert.deepEqual(externalRequests, [], `${svg}: external ${JSON.stringify(externalRequests)}`);
  await shot(svg.replace(/\.svg$/, ".png"));
  summary.svgs.push({ svg, ...c });
}
page.close();
browser.close();
proc.kill("SIGTERM");

const { default: lighthouse } = await import("lighthouse");
const chromeLauncher = await import("chrome-launcher");
for (const theme of THEMES) {
  for (const preset of ["mobile", "desktop"]) {
    const chrome = await chromeLauncher.launch({ chromePath: CHROME, chromeFlags: ["--headless=new", "--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage"] });
    try {
      const config = preset === "desktop" ? (await import("lighthouse/core/config/desktop-config.js")).default : undefined;
      const r = await lighthouse(`${BASE}/index-${theme}.html`, { port: chrome.port, output: "json", logLevel: "error", onlyCategories: ["performance", "accessibility", "best-practices"] }, config);
      const cats = r.lhr.categories;
      const s = { page: `index-${theme}.html`, preset, performance: cats.performance.score, accessibility: cats.accessibility.score, bestPractices: cats["best-practices"].score };
      summary.lighthouse.push(s);
      const failing = (cat) => cats[cat].auditRefs.map((a) => r.lhr.audits[a.id]).filter((a) => a.score !== null && a.score < 1 && !["informative", "notApplicable", "manual"].includes(a.scoreDisplayMode)).map((a) => a.id);
      assert.ok(s.performance >= 0.95, `${s.page} ${preset}: performance ${s.performance}`);
      assert.equal(s.accessibility, 1, `${s.page} ${preset}: accessibility ${failing("accessibility")}`);
      assert.equal(s.bestPractices, 1, `${s.page} ${preset}: best-practices ${failing("best-practices")}`);
    } finally {
      await chrome.kill();
    }
  }
}
server.close();
fs.rmSync(userData, { recursive: true, force: true });
summary.ok = true;
const text = JSON.stringify(summary, null, 2);
if (jsonOut) fs.writeFileSync(jsonOut, text + "\n");
console.log(text);
