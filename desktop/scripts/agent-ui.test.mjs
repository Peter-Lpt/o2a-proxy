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
  // Wait for the fixture configuration and status before switching pages.
  await until('document.querySelector("#headSub .sub-rest")?.textContent.includes("11011")');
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

  const searchText = (selector, text) => evaluate(`(() => {
    const el = ${select(selector)};
    el.value = ${JSON.stringify(text)};
    el.dispatchEvent(new Event("input", { bubbles: true }));
  })()`);
  const pressEscape = selector => evaluate(`!${select(selector)}.dispatchEvent(
    new KeyboardEvent("keydown", {key:"Escape", bubbles:true, cancelable:true}))`);
  await click(select(".agents .search-toggle"));
  await until('document.activeElement === document.querySelector(".rank-search input")');
  await searchText(".rank-search input", "cOdEx");
  await until('document.querySelectorAll(".agents article").length === 1');
  assert.equal(await totalText(), total);
  await searchText(".rank-search input", "no-such-name");
  await until(select(".rankings .empty"));
  assert(await pressEscape(".rank-search input"));
  await until('document.querySelectorAll(".agents article").length === 6');
  await click(select(".agents .sessions"));
  await until(select(".usage-details[open] .stat"));
  await click(select('.usage-details button[aria-label="显示更多会话"]'));
  await until('document.querySelectorAll(".usage-details ol li").length > 4');
  await click(select(".usage-details summary"));
  await until("!" + select(".usage-details[open]"));
  await evaluate('document.querySelector("main").scrollTop = 0');
  await click(select(".agents .periods > button:nth-child(2)"));
  await until('document.querySelectorAll(".agents .bars button").length === 7');
  await click(select(".agents .filters-toggle"));
  await click(select(".agents .agent-select .sb-btn"));
  await click(select('.agents .agent-select .sb-opt[title="Codex"]'));
  await until(select(".agents .agent-select .sb-label") + '.textContent.trim() === "Codex"');
  await click(select(".agents .model-select .sb-btn"));
  await click(select('.agents .model-select .sb-opt[title="gpt-5"]'));
  await screenshot("agents-filters-430-light");
  await click(select(".agents .filters > button"));
  await until('document.querySelectorAll(".agents .trail button").length === 2');
  assert.equal(await rows(), 1);
  await click(select(".agents .reset"));
  assert.equal(await totalText(), total);
  await click(select(".agents .settings"));
  await until(select(".preferences .source-search input"));
  await searchText(".source-search input", "codex");
  assert.equal(await evaluate('document.querySelectorAll(".preferences article").length'), 1);
  assert(await pressEscape(".source-search input"));
  await until(select(".preferences .missing-toggle"));
  await click(select(".preferences .missing-toggle"));
  assert.equal(await evaluate('document.querySelectorAll(".preferences article").length'), 46);
  await click(select(".preferences .preference-tabs button:last-child"));
  const enableQuery = '.preferences input[aria-label="启用 Codex 额度查询"]';
  await click(select(enableQuery));
  assert.equal(await evaluate('document.querySelectorAll(".preferences .limit").length'), 0);
  await click(select(".preferences .query"));
  await until(select(".preferences .limit"));
  await screenshot("agents-quota-430-light");
  await click(select(enableQuery));
  await click(select(".preferences .done"));
  await until(select(".agents .hero strong"));
  assert.equal(await totalText(), total);
  // Switching trend metrics keeps the selected period and all-token headline.
  const barsTotal = () => evaluate(`[...document.querySelectorAll(".agents .bars button")]
    .reduce((sum,b) => sum + Number(b.getAttribute("aria-label").split(" ").at(-2)), 0)`);
  const originalTotal = await barsTotal();
  assert(originalTotal > 0);
  for (const [index, ratio] of [0.4, 0.1, 0.5, 0].entries()) {
    const control = 'document.querySelectorAll(".agents .trend-mode button")[' + (index + 1) + ']';
    await click(control);
    await until(control + '.getAttribute("aria-pressed") === "true"');
    assert(Math.abs(await barsTotal() - originalTotal * ratio) < 0.01);
    assert.equal(await totalText(), total);
  }
  await click(select(".agents .trend-mode button"));
  assert.equal(await barsTotal(), originalTotal);
  await click(select(".agents .comparison"));
  await until(select(".comparison-info") + '?.textContent.includes("本期单日峰值")');
  await screenshot("agents-comparison-430-light");
  await click(select(".agents .comparison"));
  const switchRank = async models => {
    await click(select(".agents .rank-switch button:" + (models ? "last" : "first") + "-child"));
    await until(select(models ? ".agents .model-rank" : ".agents .agent-row:not(.model-rank)"));
  };
  assert.equal(await evaluate(select(".agents .read-ratio b") + ".textContent"), "55.6%");
  assert.equal(await evaluate('document.querySelectorAll(".agents .composition .parts b").length'), 4);
  await switchRank(true);
  await until('document.querySelectorAll(".agents .model-rank").length === 6');
  assert.equal(await evaluate(select(".agents .model-rank .identity b") + ".textContent"), "gpt-5");
  assert.match(await evaluate(select(".agents .model-rank .identity div") + ".textContent"), /2 个 Agent/);
  await screenshot("agents-models-430-light");
  await click(select(".agents .list-toggle"));
  await until('document.querySelectorAll(".agents .model-rank").length === 10');
  await click(select(".agents .model-rank"));
  await until('document.querySelectorAll(".agents article").length === 2');
  assert.notEqual(await totalText(), total);
  await click(select(".agents .reset"));
  await until('document.querySelectorAll(".agents article").length === 6');
  await click(select(".agents .agent-row"));
  await click(select(".agents .focus-source"));
  await until('document.querySelectorAll(".agents .model-rank").length === 1');
  assert.match(await evaluate(select(".agents .source-filter") + ".textContent"), /Codex/);
  assert.equal(await totalText(), "721.6K");
  await screenshot("agents-source-430-light");
  await click(select(".usage-details summary"));
  await until(select(".usage-details .stat"));
  const details = await evaluate(select(".usage-details") + ".innerText");
  assert.match(details, /Codex · 会话/);
  assert.match(details, /估算 USD/);
  assert.match(details, /实际 未知/);
  assert.doesNotMatch(details, /Claude Code/);
  const downloads = path.join(profile, "downloads");
  fs.mkdirSync(downloads);
  await call("Browser.setDownloadBehavior", { behavior: "allow", downloadPath: downloads });
  await click(select(".export-csv"));
  const csvPath = path.join(downloads, "agent-usage.csv");
  // Chrome can create an empty destination before committing the download.
  async function waitForDownload(file) {
    for (let i = 0; i < 100; i++) {
      if (fs.statSync(file, { throwIfNoEntry: false })?.size) return;
      await sleep(50);
    }
    throw new Error("Download did not finish: " + path.basename(file));
  }
  await waitForDownload(csvPath);
  const csv = fs.readFileSync(csvPath, "utf8").trim().split(/\r?\n/);
  assert.equal(csv.length, 2, "One day, one source, one model");
  assert.match(csv[1], /"Codex","codex","gpt-5"/);
  assert.equal(Number(csv[1].split(",")[8]), 721600);
  await click(select(".usage-details summary"));
  await until("!" + select(".toast.show"));
  await click(select(".agents .source-filter"));
  await until('document.querySelectorAll(".agents article").length === 6');
  assert.equal(await totalText(), total);

  const signature = await rowSignature();
  const usedBar = '[...document.querySelectorAll(".agents .bars button")].find(b => !b.getAttribute("aria-label").includes(" 0 Token"))';
  await evaluate(`(${usedBar}).dispatchEvent(new MouseEvent("mouseenter"))`);
  await until(select(".agents .chart-value") + '.textContent.includes(":")');
  assert.equal(await rowSignature(), signature);
  assert.match(await evaluate(select(".agents .chart-tip") + ".innerText"), /Codex/);
  assert(await evaluate(`(() => {
    const tip = document.querySelector(".agents .chart-tip").getBoundingClientRect();
    return tip.top >= document.querySelector(".agents .tools").getBoundingClientRect().bottom
      && tip.bottom <= document.querySelector("main").getBoundingClientRect().bottom;
  })()`), "chart tooltip must fit below the sticky toolbar");
  await screenshot("agents-hover-430-light");
  await click(usedBar);
  await until(select(".agents .pin-label") + " && " + select(".agents .scope") + '.textContent.includes(":")');
  assert.notEqual(await rowSignature(), signature);
  assert.equal(await totalText(), total);
  await screenshot("agents-pinned-430-light");
  await switchRank(true);
  assert.equal(await totalText(), total);
  assert(await evaluate("!!" + select(".agents .pin-label")));
  await switchRank(false);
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
  await switchRank(true);
  await noOverflow();
  await switchRank(false);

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
  await click(select(".agents .date"));
  await until(select(".agents .range-editor"));
  const endDate = await evaluate(select(".agents .range-editor input") + ".max");
  const startDate = new Date(Date.parse(endDate) - 2 * 86400000).toISOString().slice(0,10);
  const setDates = (a,b) => evaluate(`[...document.querySelectorAll(".agents .range-editor input")]
    .forEach((el,i) => { el.value = ${JSON.stringify([a,b])}[i]; el.dispatchEvent(new Event("input")); })`);
  await setDates(endDate, startDate);
  assert(await evaluate(select(".agents .range-editor button") + ".disabled"));
  await setDates(startDate, endDate);
  await click(select(".agents .range-editor button"));
  await until(select(".agents .range-label") + ".textContent === " + JSON.stringify(startDate + " – " + endDate));
  assert.equal(await evaluate('document.querySelectorAll(".agents .bars button").length'), 3);
  await click(select(".agents .comparison"));
  await click(select(".agents .comparison-info button"));
  await until(select(".agents .range-label") + ".textContent.includes(" + JSON.stringify(
    new Date(Date.parse(startDate) - 86400000).toISOString().slice(0,10)) + ")");
  await click(select(".agents .reset"));
  await until("!" + select(".agents .reset"));
  await click(select(".agents .settings"));
  await until(select(".agents .preferences .done"));
  await click(select(".agents .preferences .done"));
  await until(select(".agents .hero strong"));

  await evaluate('localStorage.setItem("o2a.agent.period","30d")');
  await call("Page.navigate", { url: url + "/?agentFixture=large" });
  await until('location.search === "?agentFixture=large" && document.querySelector("#headSub .sub-rest")?.textContent.includes("11011")');
  await tab("Agent");
  await until(select(".agents .hero strong") + '?.textContent.endsWith("B")');
  assert.equal(await evaluate(select(".agents .read-ratio b") + ".textContent"), "84.4%");
  assert(await evaluate('document.querySelector(".agents article:last-of-type .share-line").textContent.includes("<0.1%")'));
  await screenshot("agents-large-430-light");
  await resize(320, 560);
  await noOverflow();
  await screenshot("agents-large-320-light");
  assert(await evaluate(`[...document.querySelectorAll(".agents .hero > div, .agents .composition .parts > div")]
    .every(el => el.scrollWidth <= el.clientWidth + 1)`), "Large values must fit their cells");

  // Use a mock source to distinguish visibility, pause and destructive clearing.
  const button = (scope, text) => `[...document.querySelectorAll(${JSON.stringify(scope + " button")})].find(el => el.textContent.trim() === ${JSON.stringify(text)})`;
  const choose = async (scope, text) => {
    const expression = button(scope, text);
    await until(expression + "?.disabled === false");
    await click(expression);
  };
  await resize(430, 740);
  const largeTotal = await totalText();
  await click(select(".agents .settings"));
  const source = '.preferences article:has([aria-label="Codex 显示方式"])';
  await choose(source, "隐藏");
  assert.equal(await evaluate(button(source, "隐藏") + '.getAttribute("aria-pressed")'), "true");
  assert(await evaluate("!!" + button(source, "停止采集")));
  await click(select(".preferences .done"));
  await until(select(".agents .hero strong") + "?.textContent !== " + JSON.stringify(largeTotal));
  await click(select(".agents .settings"));
  await choose(source, "自动");
  await choose(source, "停止采集");
  await until(select(source + " .identity small") + '?.textContent.includes("天记录")');
  await screenshot("agents-paused-430-light");
  await choose(source, "清除索引");
  await choose(".cd-actions", "取消");
  assert(await evaluate(select(source + " .identity small") + '.textContent.includes("天记录")'));
  await choose(source, "清除索引");
  await choose(".cd-actions", "清除索引");
  await until(select(source + " .identity small") + '?.textContent.includes("无索引")');
  await choose(source, "恢复采集");
  await until(select(source + " .identity .active"));
  await click(select(".preferences .done"));
  await until(select(".agents .hero strong") + "?.textContent === " + JSON.stringify(largeTotal));

  async function configFixture(name) {
    const search = "?configFixture=" + name;
    await call("Page.navigate", { url: url + "/" + search });
    await until("location.search === " + JSON.stringify(search) + ' && document.querySelector("nav.tabs")');
  }
  // The page buttons must stay under the pointer even when the service selector
  // changes height. A short viewport makes both scroll restoration checks real.
  await resize(430, 500);
  await configFixture("navigation");
  await until('document.querySelector("#headSub .sub-rest")?.textContent.includes("11011")');
  const tabPositions = () => evaluate(`[...document.querySelectorAll("nav.tabs .tab")].map(el => {
    const r = el.getBoundingClientRect();
    return [r.x + r.width / 2, r.y + r.height / 2];
  })`);
  let positions = await tabPositions();
  assert.equal(positions.length, 4);
  const checkNavigation = async name => {
    await until(select("nav.tabs .tab.active") + '?.textContent.trim() === ' + JSON.stringify(name));
    const current = await tabPositions();
    assert.equal(current.length, positions.length);
    current.forEach(([x, y], i) => assert(
      Math.abs(x - positions[i][0]) <= 1 && Math.abs(y - positions[i][1]) <= 1,
      name + " moved navigation: " + JSON.stringify({ positions, current }),
    ));
  };
  const mainTop = () => evaluate('document.querySelector("main").getBoundingClientRect().top');
  const mainScroll = 'document.querySelector("main").scrollTop';
  const scrollTo = async offset => {
    await evaluate(mainScroll + " = " + offset);
    const actual = await evaluate(mainScroll);
    assert(actual > 30, "The fixture must have scrollable content");
    return actual;
  };
  await checkNavigation("统计");
  await click(select(".svc-entry-tab"));
  await tab("配置");
  await checkNavigation("配置");
  await until(select(".panel.active .acct-row"));
  await screenshot("navigation-entry-430");
  await evaluate('document.querySelector("nav .tab.active").dispatchEvent(new KeyboardEvent("keydown", {key:"ArrowRight",bubbles:true,cancelable:true}))');
  await checkNavigation("账号");
  await tab("配置");
  const configScroll = await scrollTo(240);
  await tab("Agent");
  await checkNavigation("Agent");
  await until(select(".agents article .agent-row") + " && !" + select(".agents .scan-state"));
  const agentTop = await mainTop();
  await screenshot("navigation-agents-430");
  await click(select(".agents article .agent-row"));
  await until(select(".agents article.open .detail"));
  const openName = select(".agents article.open .identity b") + ".textContent";
  const opened = await evaluate(openName);
  const agentScroll = await scrollTo(115);
  await tab("配置");
  await checkNavigation("配置");
  assert(await evaluate("!!" + select(".svc-entry-tab.active")));
  assert(Math.abs(await evaluate(mainScroll) - configScroll) <= 2, "Entry scroll position lost");
  await tab("账号");
  await checkNavigation("账号");
  await tab("Agent");
  await checkNavigation("Agent");
  assert.equal(await evaluate(openName), opened);
  assert(Math.abs(await evaluate(mainScroll) - agentScroll) <= 2, "Agent scroll position lost");
  await tab("统计");
  await click(select(".svc-toggle"));
  await until(select(".slv-row") + "?.offsetHeight > 0");
  await checkNavigation("统计");
  await tab("Agent");
  await checkNavigation("Agent");
  assert(await evaluate('!document.querySelector(".slv-row")?.getClientRects().length'));
  assert(Math.abs(await mainTop() - agentTop) <= 1, "Hidden service list occupied Agent space");
  await tab("统计");
  await checkNavigation("统计");
  await until(select(".slv-row") + "?.offsetHeight > 0");
  assert(await evaluate(`(() => {
    const input = document.querySelector(".slv-search-input");
    input.focus();
    return document.activeElement === input;
  })()`), "The service list should remain open and usable");
  await click(select(".svc-toggle"));
  await resize(430, 740);

  await configFixture("entry");
  await until('document.querySelector("#headSub .sub-rest")?.textContent.includes("11011")');
  positions = await tabPositions(); // The taller fixture uses standard header spacing.
  const probes = () => evaluate('performance.getEntriesByType("mark").map(m => m.name).filter(n => n.startsWith("entry:"))');
  const entryForm = ".panel.active .settings";
  const member = name => select('.acct-row input[aria-label="' + name + '参与聚合"]');
  await click(select(".svc-entry-tab"));
  await tab("配置");
  await until(member("oc-go") + "?.checked");
  assert.equal(await evaluate(member("oc-go") + ".disabled"), true);
  assert.equal(await evaluate("!!" + button(".section-nav", "重名")), false);
  await tab("统计");
  await tab("配置");
  assert.deepEqual(await probes(), [], "opening the panel and switching tabs must not probe accounts");
  await choose(entryForm, "刷新路由");
  await until(button(entryForm, "刷新路由") + "?.disabled === false");
  assert.deepEqual(await probes(), ["entry:routes"]);
  await click(member("ds"));
  await until(button(".section-nav", "重名"));
  await tab("Agent");
  await checkNavigation("Agent");
  await tab("配置");
  await checkNavigation("配置");
  assert.equal(await evaluate(member("ds") + ".checked"), true);
  assert(await evaluate("!!" + select(".tab-dirty")));
  assert.deepEqual(await probes(), ["entry:routes"], "visiting Agent does not save, reload or probe the draft");
  await choose(entryForm, "拉取候选");
  await until(select(".dup-list .dup-row"));
  assert.deepEqual(await probes(), ["entry:routes", "entry:models:acc-3", "entry:models:acc-4"]);
  await click(member("oc-go"));
  await until("!" + button(".section-nav", "重名"));
  assert.equal(await evaluate(button(entryForm, "刷新路由") + ".disabled"), true);
  assert.equal(await evaluate(member("ds") + ".disabled"), true);
  await choose(entryForm, "拉取候选");
  await until(button(entryForm, "拉取候选") + "?.disabled === false");
  assert.deepEqual(await probes(), ["entry:routes", "entry:models:acc-3", "entry:models:acc-4", "entry:models:acc-3"]);
  await choose(".section-nav", "账号");
  await resize(360, 760);
  await sleep(400);
  assert(await evaluate('document.querySelector("main").scrollWidth <= document.querySelector("main").clientWidth + 1'));
  await screenshot("entry-selected-360");
  await resize(430, 740);

  await configFixture("invalid");
  await until(select(".load-error") + '?.textContent.includes("已阻止写入")');
  assert.equal(await evaluate("!!" + select(".guide")), false);
  await screenshot("config-invalid-430-light");
  await choose(".load-error", "恢复备份");
  await choose(".cd-actions", "取消");
  assert(await evaluate("!!" + select(".load-error")));
  await choose(".load-error", "恢复备份");
  await choose(".cd-actions", "恢复备份");
  await until('!document.querySelector(".load-error") && document.querySelector("#headSub .sub-rest")?.textContent.includes("11011")');
  await configFixture("recovery");
  await until(select(".load-error") + '?.textContent.includes("自动恢复失败")');
  assert.equal(await evaluate("!!" + button(".load-error", "恢复备份")), false);
  await choose(".load-error", "重新读取");
  await until(select(".load-error") + '?.textContent.includes("已阻止写入")');
  for (const name of ["save", "conflict"]) {
    await configFixture(name);
    await until('document.querySelector("#headSub .sub-rest")?.textContent.includes("11011")');
    await tab("账号");
    await click(select(".acc-row"));
    await choose(".account-detail", "编辑账号");
    const field = select(".acc-edit .secret-field input");
    await until(field + '?.type === "password"');
    assert.equal(await evaluate(field + '.dispatchEvent(new Event("copy",{cancelable:true}))'), false);
    await click(select(".acc-edit .secret-field button"));
    assert.equal(await evaluate(field + ".type"), "text");
    await evaluate('window.dispatchEvent(new Event("blur"))');
    await until(field + '.type === "password"');
    const input = select(".acc-edit label:first-child input");
    await evaluate(`(() => { const el = ${input}; el.value = "fixture-edit"; el.dispatchEvent(new Event("input")); })()`);
    await choose(".acc-view .slab-h", "保存配置");
    const message = name === "save" ? "保存失败" : "其他实例已修改配置";
    await until(select(".load-error") + "?.textContent.includes(" + JSON.stringify(message) + ")");
    if (name === "save") await choose(".load-error", "重试保存");
    else {
      await choose(".load-error", "重新读取");
      await choose(".cd-actions", "取消");
    }
    assert.equal(await evaluate(input + ".value"), "fixture-edit");
    assert(await evaluate("!!" + select(".tab-dirty")));
  }

  await configFixture("exit");
  await until(select(".proxy-failure") + '?.textContent.includes("意外退出")');
  await screenshot("proxy-exit-430-light");
  await choose(".proxy-failure", "重新启动");
  await until('!document.querySelector(".proxy-failure") && document.querySelector("#headSub .sub-rest")?.textContent.includes("11011")');
  await configFixture("empty");
  await until(select(".guide") + '?.textContent.includes("配置上游账号")');
  await screenshot("first-run-430-light");
  await choose(".guide", "查看 Agent");
  await until(select(".agents .hero"));
  await click(select(".more-wrap > button"));
  await choose(".more-menu", "帮助与诊断");
  await until(select(".hp-report"));
  const preview = await evaluate(select(".hp-report") + ".textContent");
  assert.match(preview, /o2a-proxy v\d+\.\d+\.\d+/);
  assert.doesNotMatch(preview, /sk-|https?:|Users|fixture|config\.json|Codex|gpt-5/);
  await screenshot("diagnostics-430-light");
  await click(select(".export-diagnostics"));
  const report = path.join(downloads, "o2a-diagnostics.txt");
  await waitForDownload(report);
  assert.equal(fs.readFileSync(report, "utf8"), preview);

  // Exercise the actual three-state theme switch and live OS changes.
  await resize(720, 840);
  await configFixture("wide");
  await until('document.querySelector("#headSub .sub-rest")?.textContent.includes("11011")');
  await tab("Agent");
  await until(select(".agents .hero strong"));
  await click(select('button[title="切换为跟随系统"]'));
  await until('localStorage.getItem("o2a-theme") === "system"');
  const wide = await noOverflow();
  for (const value of ["dark", "light"]) {
    await call("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value }] });
    await until("document.documentElement.dataset.theme === " + JSON.stringify(value));
    await noOverflow();
    await screenshot("agents-720-system-" + value);
  }

  const result = { fixture: "45 synthetic active sources, delayed last source", partialMs, fullMs, reentryMs,
    firstScreen, narrow, smallest, wide, systemThemeVerified: true, total, hoverStable: true, pinVerified: true,
    breakdownVerified: true, modelRankingVerified: true, sourceFilterVerified: true, billionScaleVerified: true,
    modelFilterVerified: true, expansionVerified: true, refreshRetainsSnapshot: true, calendarAndSourcesVerified: true,
    quickFiltersVerified: true, searchVerified: true, navigationVerified: true, entrySelectionVerified: true, collectionControlsVerified: true, configRecoveryVerified: true, secretMaskingVerified: true,
    metricChartVerified: true, rangeComparisonVerified: true, csvDownloadVerified: true,
    restartVerified: true, firstRunVerified: true, diagnosticDownloadVerified: true };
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
  fs.rmSync(profile, { recursive: true, force: true, maxRetries: 5 });
}
