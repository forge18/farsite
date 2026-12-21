#!/usr/bin/env node
/**
 * Runs Stagehand, Puppeteer, and WebdriverIO against the exact same local HTTP
 * fixtures as benchmarks/compare_browsers.py and prints structured JSON to stdout.
 *
 * Expects NODE_PATH pointing to a node_modules directory containing:
 *   @browserbasehq/stagehand, puppeteer, webdriverio
 */
import { createRequire } from "node:module";
import { performance } from "node:perf_hooks";
import fs from "node:fs";
import path from "node:path";

const [baseUrl, chromePath, workDir, warmRunsStr] = process.argv.slice(2);
const WARM_RUNS = Number(warmRunsStr || "5");
if (!baseUrl || !chromePath || !workDir) {
  console.error("Usage: run_js_competitors.mjs <baseUrl> <chromePath> <workDir> [warmRuns]");
  process.exit(2);
}

const depsDir = process.env.BENCH_DEPS_DIR || "/tmp/farsite-bench-deps";
const req = createRequire(path.join(depsDir, "package.json"));
const pkg = req(path.join(depsDir, "package.json"));

function median(arr) {
  const s = [...arr].sort((a, b) => a - b);
  const mid = Math.floor(s.length / 2);
  return Number((s.length % 2 ? s[mid] : (s[mid - 1] + s[mid]) / 2).toFixed(1));
}

function estTokens(text) {
  return Math.ceil(text.length / 4);
}

async function benchStagehand() {
  const { Stagehand, localBrowser } = await import(path.join(depsDir, "node_modules/@browserbasehq/stagehand/dist/index.mjs"));
  const formUrl = `${baseUrl}/form`;
  const dashUrl = `${baseUrl}/dashboard`;

  const t0 = performance.now();
  const browser = await localBrowser.launch({ executablePath: chromePath, headless: true });
  const sh = await Stagehand.create({
    browser,
    logging: { level: "error" },
  });
  const ctx = sh.browser.context;
  const page = (await ctx.activePage()) || (await ctx.newPage());
  await page.goto(formUrl);
  const coldFormMs = performance.now() - t0;

  // Form fixture: snapshot -> click -> snapshot to verify
  const formSnap1 = await page.snapshot();
  const formTree1 = formSnap1.formattedTree || "";
  await page.getByRole("button", { name: "Save Changes" }).click();
  const formSnap2 = await page.snapshot();
  const formTree2 = formSnap2.formattedTree || "";
  const formTask = formTree1 + formTree2;

  // Dashboard fixture
  await page.goto(dashUrl);
  const dashSnap1 = await page.snapshot();
  const dashTree1 = dashSnap1.formattedTree || "";
  await page.getByRole("button", { name: "Save Changes" }).click();
  const dashSnap2 = await page.snapshot();
  const dashTree2 = dashSnap2.formattedTree || "";
  const dashTask = dashTree1 + dashTree2;

  const snapMs = [], navMs = [], clickMs = [], evalMs = [], shotMs = [];
  for (let i = 0; i < WARM_RUNS; i++) {
    let s = performance.now();
    await page.snapshot();
    snapMs.push(performance.now() - s);

    s = performance.now();
    await page.evaluate(() => 1 + 1);
    evalMs.push(performance.now() - s);

    s = performance.now();
    await page.getByRole("button", { name: "Save Changes" }).click();
    clickMs.push(performance.now() - s);

    s = performance.now();
    const buf = await page.screenshot();
    fs.writeFileSync(path.join(workDir, `sh-${i}.png`), buf);
    shotMs.push(performance.now() - s);

    s = performance.now();
    await page.goto(`${dashUrl}?r=${i}`);
    navMs.push(performance.now() - s);
  }

  await sh.close().catch(() => {});
  await browser.close?.().catch(() => {});
  return {
    version: req(path.join(depsDir, "node_modules/@browserbasehq/stagehand/package.json")).version,
    form_25: {
      cold_start_ms: Number(coldFormMs.toFixed(1)),
      snapshot_bytes: Buffer.byteLength(formTree1, "utf8"),
      snapshot_est_tokens: estTokens(formTree1),
      task_3step_bytes: Buffer.byteLength(formTask, "utf8"),
      task_3step_est_tokens: estTokens(formTask),
    },
    dashboard_500: {
      snapshot_bytes: Buffer.byteLength(dashTree1, "utf8"),
      snapshot_est_tokens: estTokens(dashTree1),
      task_3step_bytes: Buffer.byteLength(dashTask, "utf8"),
      task_3step_est_tokens: estTokens(dashTask),
      warm_median_ms: {
        perceive: median(snapMs),
        navigate: median(navMs),
        click: median(clickMs),
        eval: median(evalMs),
        screenshot: median(shotMs),
      },
    },
  };
}

async function benchPuppeteer() {
  const puppeteer = req("puppeteer");
  const formUrl = `${baseUrl}/form`;
  const dashUrl = `${baseUrl}/dashboard`;

  const t0 = performance.now();
  const browser = await puppeteer.launch({ executablePath: chromePath, headless: true });
  const page = await browser.newPage();
  await page.goto(formUrl, { waitUntil: "load" });
  const coldFormMs = performance.now() - t0;

  async function takeAxSnapshot() {
    const snap = await page.accessibility.snapshot();
    return JSON.stringify(snap);
  }

  const formSnap1 = await takeAxSnapshot();
  await page.click("#save-btn");
  const formSnap2 = await takeAxSnapshot();
  const formTask = formSnap1 + formSnap2;

  await page.goto(dashUrl, { waitUntil: "load" });
  const dashSnap1 = await takeAxSnapshot();
  await page.click("#save-btn");
  const dashSnap2 = await takeAxSnapshot();
  const dashTask = dashSnap1 + dashSnap2;

  const snapMs = [], navMs = [], clickMs = [], evalMs = [], shotMs = [];
  for (let i = 0; i < WARM_RUNS; i++) {
    let s = performance.now();
    await takeAxSnapshot();
    snapMs.push(performance.now() - s);

    s = performance.now();
    await page.evaluate(() => 1 + 1);
    evalMs.push(performance.now() - s);

    s = performance.now();
    await page.click("#save-btn");
    clickMs.push(performance.now() - s);

    s = performance.now();
    await page.screenshot({ path: path.join(workDir, `pptr-${i}.png`) });
    shotMs.push(performance.now() - s);

    s = performance.now();
    await page.goto(`${dashUrl}?r=${i}`, { waitUntil: "load" });
    navMs.push(performance.now() - s);
  }

  await browser.close();
  return {
    version: req(path.join(depsDir, "node_modules/puppeteer/package.json")).version,
    form_25: {
      cold_start_ms: Number(coldFormMs.toFixed(1)),
      snapshot_bytes: Buffer.byteLength(formSnap1, "utf8"),
      snapshot_est_tokens: estTokens(formSnap1),
      task_3step_bytes: Buffer.byteLength(formTask, "utf8"),
      task_3step_est_tokens: estTokens(formTask),
    },
    dashboard_500: {
      snapshot_bytes: Buffer.byteLength(dashSnap1, "utf8"),
      snapshot_est_tokens: estTokens(dashSnap1),
      task_3step_bytes: Buffer.byteLength(dashTask, "utf8"),
      task_3step_est_tokens: estTokens(dashTask),
      warm_median_ms: {
        perceive: median(snapMs),
        navigate: median(navMs),
        click: median(clickMs),
        eval: median(evalMs),
        screenshot: median(shotMs),
      },
    },
  };
}

async function benchWebdriverIO() {
  const { remote } = await import(path.join(depsDir, "node_modules/webdriverio/build/node.js"));
  const formUrl = `${baseUrl}/form`;
  const dashUrl = `${baseUrl}/dashboard`;

  const t0 = performance.now();
  const browser = await remote({
    logLevel: "silent",
    capabilities: {
      browserName: "chrome",
      "goog:chromeOptions": {
        binary: chromePath,
        args: ["--headless=new", "--no-sandbox"],
      },
    },
  });
  await browser.url(formUrl);
  const coldFormMs = performance.now() - t0;

  async function takeWdioSnapshot() {
    // WebdriverIO standard DOM serialization (getPageSource) — what agents/scripts read from wdio
    return await browser.getPageSource();
  }

  const formSnap1 = await takeWdioSnapshot();
  await browser.$("#save-btn").click();
  const formSnap2 = await takeWdioSnapshot();
  const formTask = formSnap1 + formSnap2;

  await browser.url(dashUrl);
  const dashSnap1 = await takeWdioSnapshot();
  await browser.$("#save-btn").click();
  const dashSnap2 = await takeWdioSnapshot();
  const dashTask = dashSnap1 + dashSnap2;

  const snapMs = [], navMs = [], clickMs = [], evalMs = [], shotMs = [];
  for (let i = 0; i < WARM_RUNS; i++) {
    let s = performance.now();
    await takeWdioSnapshot();
    snapMs.push(performance.now() - s);

    s = performance.now();
    await browser.execute(() => 1 + 1);
    evalMs.push(performance.now() - s);

    s = performance.now();
    await browser.$("#save-btn").click();
    clickMs.push(performance.now() - s);

    s = performance.now();
    await browser.saveScreenshot(path.join(workDir, `wdio-${i}.png`));
    shotMs.push(performance.now() - s);

    s = performance.now();
    await browser.url(`${dashUrl}?r=${i}`);
    navMs.push(performance.now() - s);
  }

  await browser.deleteSession();
  return {
    version: req(path.join(depsDir, "node_modules/webdriverio/package.json")).version,
    form_25: {
      cold_start_ms: Number(coldFormMs.toFixed(1)),
      snapshot_bytes: Buffer.byteLength(formSnap1, "utf8"),
      snapshot_est_tokens: estTokens(formSnap1),
      task_3step_bytes: Buffer.byteLength(formTask, "utf8"),
      task_3step_est_tokens: estTokens(formTask),
    },
    dashboard_500: {
      snapshot_bytes: Buffer.byteLength(dashSnap1, "utf8"),
      snapshot_est_tokens: estTokens(dashSnap1),
      task_3step_bytes: Buffer.byteLength(dashTask, "utf8"),
      task_3step_est_tokens: estTokens(dashTask),
      warm_median_ms: {
        perceive: median(snapMs),
        navigate: median(navMs),
        click: median(clickMs),
        eval: median(evalMs),
        screenshot: median(shotMs),
      },
    },
  };
}

const out = {
  stagehand: await benchStagehand(),
  puppeteer: await benchPuppeteer(),
  webdriverio: await benchWebdriverIO(),
};
console.log(JSON.stringify(out, null, 2));
process.exit(0);
