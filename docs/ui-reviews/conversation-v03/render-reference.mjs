import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFile, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const [sourceDirectory] = process.argv.slice(2);
assert(sourceDirectory, "Pass the approved v0.3 preview directory.");
const require = createRequire(new URL("../../../frontend/package.json", import.meta.url));
const { chromium } = require("playwright");
const { createElement } = require("react");
const { renderToStaticMarkup } = require("react-dom/server");
const icons = require("lucide-react");
const artifact = (name) => new URL(name, import.meta.url);
const sourceNames = ["himind-composer-v03.html", "himind-visual-style-v03.md"];
const sources = await Promise.all(
  sourceNames.map((name) => readFile(resolve(sourceDirectory, name))),
);
const sha256 = (bytes) => createHash("sha256").update(bytes).digest("hex");
const preview = sources[0].toString("utf8").replace(
  /<i data-lucide="([a-z-]+)" aria-hidden="true"><\/i>/gu,
  (_node, name) => {
    const exportName = name.split("-").map((piece) => piece[0].toUpperCase() + piece.slice(1)).join("");
    assert(icons[exportName], `Lucide export missing: ${exportName}`);
    return renderToStaticMarkup(createElement(icons[exportName], { "aria-hidden": "true" }));
  },
);
const document = `<!doctype html><html lang="zh-CN"><meta charset="utf-8">
<title>HiMind 对话 v0.3</title>
<style>body { margin: 0 }</style>
${preview}
<style>#himind-modern-composer .hm-window { min-height: 100vh }</style>
</html>`;

const desktop = { width: 1440, height: 900 };
const narrow = { width: 360, height: 680 };
const scenarios = [
  ["desktop", desktop],
  ["narrow", narrow],
  ["empty", desktop],
  ["pasted", desktop],
  ["generating", desktop],
  ["pasted-narrow", narrow],
];
const draft = "这是卡住时的截图。";
const filename = "扩展构建截图.png";
const browser = await chromium.launch({ channel: "msedge" });
const report = {
  sources: Object.fromEntries(sourceNames.map((name, index) => [name, sha256(sources[index])])),
  browser: `Microsoft Edge ${browser.version()}`,
  deviceScaleFactor: 1,
  pointer: "fine",
  screenshots: [],
};
try {
  let sample;
  for (const theme of ["light", "dark"]) {
    for (const [scenario, viewport] of scenarios) {
      const page = await browser.newPage({
        viewport,
        deviceScaleFactor: 1,
        colorScheme: theme,
        reducedMotion: "reduce",
      });
      try {
        await page.setContent(document);
        const thumbnail = page.locator(".hm-draft-image img");
        if (!sample) {
          const source = await thumbnail.getAttribute("src");
          assert(source?.startsWith("data:image/png;base64,"));
          assert.deepEqual(await thumbnail.evaluate(async (image) => {
            await image.decode();
            return [image.naturalWidth, image.naturalHeight];
          }), [388, 238]);
          sample = source.split(",")[1];
          const bytes = Buffer.from(sample, "base64");
          await writeFile(artifact("sample-build.png"), bytes);
          report.sample = { filename: "sample-build.png", width: 388, height: 238, sha256: sha256(bytes) };
        }
        const input = page.getByRole("textbox", { name: "输入消息" });
        await page.locator("[data-remove]").click();
        await input.fill("");
        if (scenario === "empty") {
          await page.locator("[data-thread=new]").click();
          assert(await page.getByText("想在这个工作区做什么？").isVisible());
        }
        if (["pasted", "pasted-narrow", "generating"].includes(scenario)) {
          const accepted = await input.evaluate((element, { sample, filename, draft }) => {
            const bytes = Uint8Array.from(atob(sample), (byte) => byte.charCodeAt(0));
            const clipboardData = new DataTransfer();
            clipboardData.items.add(new File([bytes], filename, { type: "image/png" }));
            clipboardData.setData("text/plain", draft);
            return !element.dispatchEvent(new ClipboardEvent("paste", {
              bubbles: true,
              cancelable: true,
              clipboardData,
            }));
          }, { sample, filename, draft });
          assert(accepted);
          assert.equal(await input.inputValue(), draft);
          await thumbnail.waitFor();
          await thumbnail.evaluate((image) => image.decode());
        }
        if (scenario === "generating") {
          await page.getByRole("button", { name: "发送消息" }).click();
          assert(await page.getByRole("button", { name: "停止生成" }).isVisible());
          assert(await page.locator(".hm-sent-image").isVisible());
        }
        // Focus states have their own audit in the product. Capture the resting composition.
        await input.blur();
        await page.mouse.move(5, 5);
        await page.evaluate(() => window.getSelection()?.removeAllRanges());
        const png = `reference-${scenario}-${theme}.png`;
        const metrics = await page.evaluate(() => {
          const target = (selector) => document.querySelector(selector);
          const measure = (selector) => {
            const element = target(selector);
            if (!element.getClientRects().length) return null;
            const { x, y, width, height } = element.getBoundingClientRect();
            return { x, y, width, height };
          };
          const paint = (selector, property) => getComputedStyle(target(selector))[property];
          return {
            viewport: [innerWidth, innerHeight],
            document: [document.documentElement.scrollWidth, document.documentElement.scrollHeight],
            frame: measure(".hm-window"),
            history: measure("aside"),
            main: measure(".hm-main"),
            messages: measure(".hm-messages"),
            composer: measure(".hm-card"),
            add: measure("[data-attach]"),
            sendOrStop: measure(".hm-send"),
            thumbnail: measure(".hm-draft-image img"),
            composerBorder: paint(".hm-card", "borderTopWidth"),
            composerRadius: paint(".hm-card", "borderTopLeftRadius"),
            canvasColor: paint(".hm-window", "backgroundColor"),
            sidebarColor: paint("aside", "backgroundColor"),
            composerColor: paint(".hm-card", "backgroundColor"),
            actionColor: paint(".hm-send", "backgroundColor"),
            actionName: target(".hm-send").getAttribute("aria-label"),
          };
        });
        assert.deepEqual(metrics.document, metrics.viewport, `reference window overflows: ${png}`);
        assert.deepEqual([metrics.frame.width, metrics.frame.height], metrics.viewport);
        assert.equal(metrics.composerRadius, "24px");
        assert.equal(metrics.composerBorder, "1px");
        assert.equal(metrics.composer.width, metrics.messages.width);
        assert.equal(metrics.composer.x, metrics.messages.x);
        assert.equal(metrics.sendOrStop.width, 40);
        assert.equal(metrics.sendOrStop.height, 40);
        const includesDraftImage = ["pasted", "pasted-narrow"].includes(scenario);
        assert.equal(Boolean(metrics.thumbnail), includesDraftImage);
        if (includesDraftImage) assert.deepEqual([metrics.thumbnail.width, metrics.thumbnail.height], [76, 68]);
        const bytes = await page.screenshot();
        await writeFile(artifact(png), bytes);
        report.screenshots.push({ png, sha256: sha256(bytes), theme, scenario, metrics });
      } finally {
        await page.close();
      }
    }
  }
  await writeFile(artifact("reference-geometry.json"), JSON.stringify(report, null, 2) + "\n");
  console.log(`Rendered ${report.screenshots.length} screenshots with ${report.browser}.`);
} finally {
  await browser.close();
}
