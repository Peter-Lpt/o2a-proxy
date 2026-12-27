// Opt-in visual/interaction regression for the browser dev fixture.
// No native app, client history, account, proxy service or paid inference.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const dist = fileURLToPath(new URL("../dist/", import.meta.url));
const output = process.env.AGENT_UI_OUTPUT
  ? path.resolve(process.env.AGENT_UI_OUTPUT)
  : fs.mkdtempSync(path.join(os.tmpdir(), "o2a-agent-ui-"));
const chromeBin = process.env.CHROME_BIN || (process.platform === "darwin"
  ? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" : "chromium");
const profile = fs.mkdtempSync(path.join(os.tmpdir(), "o2a-chrome-profile-"));
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
fs.mkdirSync(output, { recursive: true });
assert(fs.existsSync(path.join(dist, "index.html")), "Run pnpm build first");

const contentTypes = { ".html": "text/html", ".js": "application/javascript",
  ".css": "text/css", ".svg": "image/svg+xml", ".png": "image/png" };
const server = http.createServer((req, res) => {
  const { pathname } = new URL(req.url, "http://localhost");
  const file = path.resolve(dist, "." + (pathname === "/" ? "/index.html" : pathname));
  if (!file.startsWith(dist) || !fs.existsSync(file) || !fs.statSync(file).isFile()) {
    res.writeHead(404).end();
    return;
  }
  res.setHeader("Content-Type", contentTypes[path.extname(file)] || "application/octet-stream");
  fs.createReadStream(file).pipe(res);
});
await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
const url = "http://127.0.0.1:" + server.address().port;
const chrome = spawn(chromeBin, [
  "--headless=new", "--disable-gpu", "--no-first-run", "--no-default-browser-check",
  "--disable-background-networking", "--disable-extensions", "--disable-sync",
  "--no-proxy-server", "--remote-debugging-port=0", "--user-data-dir=" + profile, "about:blank",
], { stdio: "ignore" });
let spawnError;
chrome.on("error", error => { spawnError = error; });
let ws;
try {
  let port;
  for (let i = 0; i < 100; i++) {
    if (spawnError) throw spawnError;
    try {
      port = fs.readFileSync(path.join(profile, "DevToolsActivePort"), "utf8").split("\n")[0];
      if (port) break;
    } catch { /* wait for the isolated browser */ }
    await sleep(100);
  }
  assert(port, "Chrome debugging port not available; set CHROME_BIN");
  const pages = await (await fetch("http://127.0.0.1:" + port + "/json/list")).json();
  ws = new WebSocket(pages.find(p => p.type === "page").webSocketDebuggerUrl);
  await new Promise((resolve, reject) => { ws.onopen = resolve; ws.onerror = reject; });
  let id = 0;
  const pending = new Map();
  ws.onmessage = event => {
    const message = JSON.parse(event.data);
    const waiter = pending.get(message.id);
    if (!waiter) return;
    pending.delete(message.id);
    clearTimeout(waiter.timer);
    if (message.error) waiter.reject(new Error(JSON.stringify(message.error)));
    else waiter.resolve(message.result);
  };
  function call(method, params = {}) {
    return new Promise((resolve, reject) => {
      const key = ++id;
      const timer = setTimeout(() => { pending.delete(key); reject(new Error("CDP timeout: " + method)); }, 15_000);
      pending.set(key, { resolve, reject, timer });
      ws.send(JSON.stringify({ id: key, method, params }));
    });
  }
  async function evaluate(expression) {
    const response = await call("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: true });
    if (response.exceptionDetails) throw new Error(JSON.stringify(response.exceptionDetails));
    return response.result.value;
  }
  async function until(expression) {
    for (let i = 0; i < 100; i++) {
      if (await evaluate(expression)) return;
      await sleep(80);
    }
    throw new Error("UI timeout: " + expression);
  }
  const click = expression => evaluate(`(() => {
    const el = ${expression}; if (!el) throw new Error("Missing control"); el.click(); return true;
  })()`);
  const select = selector => 'document.querySelector(' + JSON.stringify(selector) + ')';
  const tab = name => click(`[...document.querySelectorAll("nav.tabs .tab")].find(el => el.textContent.trim() === ${JSON.stringify(name)})`);
  const rows = () => evaluate('document.querySelectorAll(".agents article").length');
  const rowSignature = () => evaluate('JSON.stringify([...document.querySelectorAll(".agents .agent-row")].map(el => el.innerText))');
  const totalText = () => evaluate(select(".agents .hero strong") + ".textContent");
  const resize = (width, height) => call("Emulation.setDeviceMetricsOverride", {
    width, height, deviceScaleFactor: 1, mobile: false,
  });
  async function screenshot(name) {
    await sleep(150);
    const shot = await call("Page.captureScreenshot", { format: "png" });
    fs.writeFileSync(path.join(output, name + ".png"), Buffer.from(shot.data, "base64"));
  }
  async function noOverflow() {
    const dimensions = await evaluate(`(() => {
      const el = document.querySelector(".agents");
      return { client: el.clientWidth, scroll: el.scrollWidth, viewport: innerWidth, body: document.body.scrollWidth };
    })()`);
    assert(dimensions.scroll <= dimensions.client + 2, JSON.stringify(dimensions));
    assert(dimensions.body <= dimensions.viewport + 2);
    return dimensions;
  }

  await call("Page.enable");
  await resize(430, 740);
  await call("Page.navigate", { url: url + "/?agentFixture=many&agentProgress=1" });
  await until('document.querySelectorAll("nav.tabs .tab").length === 4');
  await evaluate('localStorage.setItem("o2a-theme","light"); document.documentElement.dataset.theme = "light"');
  const start = performance.now();
  await tab("Agent");
  await until(select(".agents .hero strong") + ' && ' + select(".agents .scan-state") + '?.textContent.includes("暂计")');
  const partialMs = Math.round(performance.now() - start);
  assert.equal(await evaluate('document.querySelectorAll(".agents .agent-search").length'), 0);
  await screenshot("agents-partial-430-light");
  await until('document.querySelectorAll(".agents article").length === 6 && !document.querySelector(".agents .scan-state")');
  const fullMs = Math.round(performance.now() - start);
  assert.equal(await evaluate(select(".agents .heading b small") + ".textContent.trim()"), "45");
  const total = await totalText();
  const firstScreen = await evaluate(`(() => {
    const main = document.querySelector("main").getBoundingClientRect();
    const rows = [...document.querySelectorAll(".agents article")];
    const more = document.querySelector(".agents .more-agents").getBoundingClientRect();
    return { fullVisibleRows: rows.filter(r => r.getBoundingClientRect().bottom <= main.bottom + 1).length,
      moreVisible: more.bottom <= main.bottom + 1 };
  })()`);
  assert.equal(firstScreen.fullVisibleRows, 6);
  assert(firstScreen.moreVisible, JSON.stringify(firstScreen));
  await screenshot("agents-430-light");

  const signature = await rowSignature();
  const usedBar = '[...document.querySelectorAll(".agents .bars button")].find(b => !b.getAttribute("aria-label").includes(" 0 Token"))';
  await evaluate(`(${usedBar}).dispatchEvent(new MouseEvent("mouseenter"))`);
  await until(select(".agents .chart-value") + '.textContent.includes(":")');
  assert.equal(await rowSignature(), signature);
  await click(usedBar);
  await until(select(".agents .pin-label") + " && " + select(".agents .scope") + '.textContent.includes(":")');
  assert.notEqual(await rowSignature(), signature);
  assert.equal(await totalText(), total);
  await screenshot("agents-pinned-430-light");
  await click(select(".agents .pin-label"));
  await until("!" + select(".agents .pin-label"));
  assert.equal(await rowSignature(), signature);

  await click(select(".agents article .agent-row"));
  await until(select(".agents .detail .model"));
  await screenshot("agents-detail-430-light");
  await click(select(".agents .detail .model"));
  await until(select(".agents .model-select .sb-label") + '.textContent.trim() !== "全部模型"');
  assert.notEqual(await totalText(), total);
  await click(select(".agents .reset"));
  await until(select(".agents .hero strong") + ".textContent === " + JSON.stringify(total));
  if (await evaluate("!!" + select(".agents .detail"))) await click(select(".agents article .agent-row"));
  await evaluate('document.querySelector("main").scrollTop = 0');

  await click(select(".agents .list-toggle"));
  await until('document.querySelectorAll(".agents article").length === 45');
  assert.equal(await rows(), 45);
  assert.equal(await totalText(), total);
  await tab("统计");
  const reentry = performance.now();
  await tab("Agent");
  await until('document.querySelectorAll(".agents article").length === 45');
  const reentryMs = Math.round(performance.now() - reentry);
  await click(select(".agents .list-toggle"));
  await until('document.querySelectorAll(".agents article").length === 6');

  await click(select(".agents .tools .icon-btn"));
  await until(select(".agents .scan-state") + '?.textContent.includes("保留上次完整统计")');
  assert.equal(await totalText(), total);
  await until("!" + select(".agents .scan-state"));
  await evaluate('document.documentElement.dataset.theme = "dark"');
  await resize(360, 580);
  await screenshot("agents-360-dark");
  const narrow = await noOverflow();
  await resize(320, 560);
  await screenshot("agents-320-dark");
  const smallest = await noOverflow();

  await resize(430, 740);
  await evaluate('document.documentElement.dataset.theme = "light"; document.querySelector("main").scrollTop = 0');
  await click(select(".agents .period-select .sb-btn"));
  await until(select(".agents .period-select .sb-menu"));
  await click('[...document.querySelectorAll(".agents .period-select .sb-opt")].find(el => el.textContent.includes("近 30 天"))');
  await until(select(".agents .range-label") + '.textContent.includes(" – ")');
  await screenshot("agents-month-430-light");
  await click(select(".agents .reset"));
  await until("!" + select(".agents .reset"));
  await click(select(".agents .date"));
  await until(select(".agents .date") + '.getAttribute("aria-expanded") === "true"');
  await click(select(".agents .date"));
  await until(select(".agents .date") + '.getAttribute("aria-expanded") === "false"');
  await click(select(".agents .settings"));
  await until(select(".agents .preferences .done"));
  await click(select(".agents .preferences .done"));
  await until(select(".agents .hero strong"));

  const result = { fixture: "45 synthetic active sources, delayed last source", partialMs, fullMs, reentryMs,
    firstScreen, narrow, smallest, total, hoverStable: true, pinVerified: true,
    modelFilterVerified: true, expansionVerified: true, refreshRetainsSnapshot: true, calendarAndSourcesVerified: true };
  fs.writeFileSync(path.join(output, "visual-validation.json"), JSON.stringify(result, null, 2));
  console.log(JSON.stringify(result, null, 2));
  console.log("Screenshots:", output);
} finally {
  ws?.close();
  if (chrome.pid && chrome.exitCode === null) {
    chrome.kill();
    await Promise.race([once(chrome, "exit"), sleep(2000)]);
  }
  await new Promise(resolve => server.close(resolve));
  fs.rmSync(profile, { recursive: true, force: true });
}
