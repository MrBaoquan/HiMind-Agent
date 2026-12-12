import assert from 'node:assert/strict';
import { writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
import { createRuntime } from './remediation/service-ui-runtime.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const runtime = createRuntime('stream-timing', { shortTemporary: true });
const server = await createServer({
  root, configFile: false, cacheDir: runtime.cache, plugins: [react()],
  server: { host: '127.0.0.1', port: 0, hmr: false },
});
await server.listen();
const browser = await chromium.launch({ channel: 'msedge', args: ['--enable-precise-memory-info'] });
const origin = 'http://127.0.0.1:' + server.httpServer.address().port;
const scenarios = ['short', 'long', 'tools'];
const rounds = Number(process.env.HIMIND_TIMING_SAMPLES || 6);
const samples = [];
try {
  for (const scenario of scenarios) {
    const page = await browser.newPage({ viewport: { width: 1280, height: 820 }, reducedMotion: 'reduce' });
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.addInitScript(() => {
      const sample = window.streamTiming = { readings: 0, bytes: 0 };
      window.addEventListener('fixture-stream-timing', event => {
        if (sample.submit === undefined) return;
        const { stage, bytes, sequence } = event.detail;
        if (stage === 'settled' && sequence !== undefined) sample.finalSequence = sequence;
        if (stage === 'events' || stage === 'previewRead' || stage === 'statusRead') {
          sample[stage] = (sample[stage] || 0) + 1;
          sample.readings++;
          sample.bytes += bytes || 0;
        } else sample[stage] ??= performance.now();
      });
      window.addEventListener('click', event => {
        if (!(event.target instanceof Element) || !event.target.closest('button[aria-label="发送"]')) return;
        Object.keys(sample).forEach(key => delete sample[key]);
        const heap = performance.memory?.usedJSHeapSize ?? null;
        Object.assign(sample, { submit: performance.now(), readings: 0, bytes: 0, initialHeap: heap, peakHeap: heap });
      }, true);
      new MutationObserver(() => {
        if (sample.submit === undefined) return;
        if (performance.memory?.usedJSHeapSize) sample.peakHeap = Math.max(sample.peakHeap ?? 0, performance.memory.usedJSHeapSize);
        const preview = document.querySelector('.managed-conversation-preview');
        if (preview?.textContent?.includes('流式块')) {
          sample.firstPaint ??= performance.now();
          sample.maxBlock = Math.max(sample.maxBlock ?? 0, ...Array.from(preview.textContent.matchAll(/流式块 (\d+)/g), match => Number(match[1])));
        }
        const final = document.querySelector('.workspace-conversation-messages article.assistant[data-sequence="' + sample.finalSequence + '"]');
        if (final?.textContent?.includes('最终回执。')) sample.finalPaint ??= performance.now();
      }).observe(document, { childList: true, subtree: true, characterData: true });
    });
    await page.goto(origin + '/scripts/fixtures/conversation-entry.html?shell-entry&workspace-preview&live-preview&stream-timing=' + scenario,
      { timeout: 120000, waitUntil: 'domcontentloaded' });
    await page.locator('[data-session-row="managed:workspace-preview-followup"]').first().click();
    const message = page.getByRole('textbox', { name: '消息', exact: true });
    for (let round = 0; round < rounds; round++) {
      await message.fill('计时样本 ' + scenario + ' ' + round);
      await page.getByRole('button', { name: '发送', exact: true }).click();
      try {
        await page.waitForFunction(() => window.streamTiming.finalPaint != null);
      } catch (error) {
        const snapshot = await page.evaluate(() => ({ timing: window.streamTiming,
          tail: document.querySelector('.workspace-conversation-messages')?.textContent?.slice(-120),
          history: JSON.parse(sessionStorage.getItem('fixture-history-reads') || '[]').slice(-6) }));
        console.log(JSON.stringify({ scenario, round, snapshot, errors }));
        throw error;
      }
      const sample = await page.evaluate(() => window.streamTiming);
      assert.ok(sample.firstPaint >= sample.firstText && sample.firstText >= sample.dispatched);
      samples.push({ scenario, coldView: round === 0,
        submitToAdmission: sample.admitted - sample.submit, admissionToDispatch: sample.dispatched - sample.admitted,
        dispatchToText: sample.firstText - sample.dispatched, textToView: sample.firstPaint - sample.firstText,
        settledToView: sample.finalPaint - sample.settled, events: sample.events || 0, previewReads: sample.previewRead || 0,
        statusReads: sample.statusRead || 0, reads: sample.readings, bytes: sample.bytes, maxBlock: sample.maxBlock,
        initialHeap: sample.initialHeap, peakHeap: sample.peakHeap });
    }
    assert.deepEqual(errors, []);
    await page.close();
  }
  writeFileSync(resolve(runtime.directory, 'result.json'), JSON.stringify({ sessions: scenarios.length, rounds, samples }, null, 2));
  console.log(JSON.stringify({ samples: samples.length, evidence: runtime.directory }));
} finally {
  await browser.close();
  await server.close();
}
