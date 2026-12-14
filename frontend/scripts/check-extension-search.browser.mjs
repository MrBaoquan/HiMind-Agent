import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import { dirname, resolve } from 'node:path';
import { writeFileSync } from 'node:fs';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { createRuntime } from './remediation/service-ui-runtime.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const runtime = createRuntime('browser');
const { chromium } = createRequire(import.meta.url)('playwright');
const server = await createServer({ root, cacheDir: runtime.cache, configFile: false, plugins: [react()], server: { host: '127.0.0.1', port: 0, hmr: false } });
await server.listen();
const browser = await chromium.launch({ headless: true, channel: 'msedge' });
const records = [], bulkRecords = [], errors = [];
const page = await browser.newPage();
page.on('pageerror', error => errors.push(error.message));
const tabs = { installed: '.installed-tabs button', market: '.market-kind-tabs button', development: '.development-toolbar .plugin-tabs button' };
const search = () => page.locator('.extension-search-control input');
const clear = () => page.getByRole('button', { name: '清空搜索', exact: true });
try {
  await page.goto(`http://127.0.0.1:${server.httpServer.address().port}/scripts/fixtures/extension-search.html`);
  await search().waitFor();
  for (const width of [1280, 1024]) {
    await page.setViewportSize({ width, height: 820 });
    for (const scope of Object.keys(tabs)) {
      await page.evaluate(scope => window.extensionFixture.setPage(scope), scope);
      await page.locator(tabs[scope]).first().waitFor();
      const count = await page.locator(tabs[scope]).count();
      let firstGeometry;
      for (let index = 0; index < count; index++) {
        await page.locator(tabs[scope]).nth(index).click();
        assert.equal(await search().count(), 1, `${scope}/${index}: one shared search`);
        if (index) assert.equal(await search().inputValue(), 'cover-key');
        const label = await search().getAttribute('aria-label');
        assert.ok(label.startsWith('搜索'));
        assert.equal(await search().getAttribute('placeholder'), '搜索名称、ID 或用途');
        await search().fill('cover-key');
        const geometry = await page.locator('.extension-search-control').evaluate(element => {
          const box = element.getBoundingClientRect(), input = element.querySelector('input').getBoundingClientRect(), style = getComputedStyle(element);
          return { left: box.left, right: box.right, top: box.top, width: box.width, height: box.height, paddingLeft: style.paddingLeft, paddingRight: style.paddingRight, inputRight: input.right, scrollWidth: element.scrollWidth, clientWidth: element.clientWidth };
        });
        firstGeometry ||= geometry;
        assert.ok(Math.abs(geometry.left - firstGeometry.left) <= 1 && Math.abs(geometry.width - firstGeometry.width) <= 1 && Math.abs(geometry.height - firstGeometry.height) <= 1, `${scope}/${width}/${index}: consistent geometry ${JSON.stringify({firstGeometry,geometry})}`);
        assert.ok(geometry.right <= width + 1 && geometry.inputRight <= geometry.right && geometry.scrollWidth <= geometry.clientWidth + 1, `${scope}/${width}/${index}: contained ${JSON.stringify(geometry)}`);
        await search().fill('没有匹配的超长关键词-'.repeat(60));
        assert.ok(await page.locator('.extension-search-control').evaluate(e => e.scrollWidth <= e.clientWidth + 1));
        if (label === '搜索素材包') {
          await page.getByText('没有匹配的素材包', { exact: true }).waitFor();
          assert.equal(await page.locator('.asset-pack-detail').count(), 0);
        }
        if (scope === 'installed' && ['搜索插件','搜索专家','搜索 MCP 工具'].includes(label)) {
          await page.getByText(label.replace('搜索','没有匹配的'), {exact:true}).waitFor();
        }
        if (scope === 'installed' && label === '搜索项目规则') await page.getByText('没有匹配的项目规则，换个关键词再试。', {exact:true}).waitFor();
        await clear().click();
        assert.equal(await search().inputValue(), '');
        assert.equal(await search().evaluate(e => e === document.activeElement), true);
        await search().fill('临时搜索');
        await page.keyboard.press('Escape');
        assert.equal(await search().inputValue(), '');
        await search().fill('cover-key');
        records.push({ scope, width, tab: index, label, geometry });
      }
      await page.screenshot({ path: resolve(runtime.directory, `${scope}-${width}.png`) });
    }
  }
  for (const [width, height] of [[1280, 820], [1024, 680]]) {
    await page.setViewportSize({width, height});
    for (const scope of ['market', 'installed', 'development']) {
      await page.evaluate(scope => {
        window.extensionFixture.setAssetPackCount(33);
        window.extensionFixture.setKind('asset_pack');
        window.extensionFixture.setPage(scope);
      }, scope);
      await page.locator(tabs[scope]).first().waitFor();
      if (scope !== 'installed') await page.locator(tabs[scope]).filter({hasText:'素材包'}).click();
      await search().fill('没有匹配的长关键词'.repeat(12));
      await page.getByText('没有匹配的素材包', {exact:true}).waitFor();
      await clear().click();
      await page.waitForFunction(() => document.querySelectorAll('.asset-pack-item').length === 33);
      const geometry = await search().evaluate(input => {
        const r = input.getBoundingClientRect();
        const bar = input.closest('.extension-search-toolbar').getBoundingClientRect();
        const hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
        return {left:r.left, top:r.top, right:r.right, bottom:r.bottom, barHeight:bar.height, receivesPointer:hit === input, hit:hit?.tagName};
      });
      bulkRecords.push({scope,width,height,items:33,geometry});
      await page.screenshot({path:resolve(runtime.directory,`bulk-${scope}-${width}.png`)});
      assert.ok(geometry.receivesPointer && geometry.barHeight >= 36, `${scope}/${width}: long list hides shared search ${JSON.stringify(geometry)}`);
      await search().click({timeout:2000});
      await page.keyboard.type('bulk-no-match');
      assert.equal(await search().inputValue(),'bulk-no-match');
      await page.getByText('没有匹配的素材包', {exact:true}).waitFor();
      await page.keyboard.press('Escape');
      assert.equal(await search().inputValue(),'');
    }
  }
  await page.evaluate(() => {window.extensionFixture.setAssetPackCount(1);window.extensionFixture.setPage('control');});
  await page.getByRole('searchbox',{name:'搜索扩展',exact:true}).waitFor();
  await page.setViewportSize({width:1024,height:820});
  await page.evaluate(() => { window.extensionFixture.setPage('installed'); window.extensionFixture.setKind('asset_pack'); });
  await page.locator('.asset-pack-toolbar button').first().waitFor();
  await search().fill('');
  await page.evaluate(() => window.extensionFixture.setAssetError(true));
  await page.locator('.asset-pack-toolbar button').first().click();
  await page.getByRole('alert').filter({hasText:'测试来源暂不可用'}).waitFor();
  await search().fill('错误时仍可搜索');
  await page.evaluate(() => window.extensionFixture.setAssetError(false));
  await page.getByRole('button',{name:'重试',exact:true}).click();
  await clear().click();
  await page.locator('.asset-pack-detail').waitFor();
  await page.evaluate(() => window.extensionFixture.setKind('instruction'));
  await search().fill('fixture.rule.6');
  await page.getByText('规则 cover-key 6', {exact:true}).waitFor();
  assert.equal(await page.locator('.instruction-pack-draft').count(), 1);
  for (const kind of ['plugin','workflow','asset_pack']) {
    await page.evaluate(kind => {window.extensionFixture.setKind(kind);window.extensionFixture.setPage('standalone');},kind);
    await page.getByRole('searchbox',{name:{plugin:'搜索插件',workflow:'搜索工作流',asset_pack:'搜索素材包'}[kind],exact:true}).waitFor();
    assert.equal(await search().count(),1);
    await search().fill('standalone-key');
    await clear().click();
  }
  await page.goto(`http://127.0.0.1:${server.httpServer.address().port}/scripts/fixtures/extension-search.html?plugin-failure`);
  const pluginRow = page.locator('.plugin-list-item').filter({hasText:'状态恢复专用'});
  await pluginRow.waitFor();
  assert.match(await pluginRow.innerText(), /发布者未注明/);
  assert.match(await pluginRow.innerText(), /版本未提供/);
  assert.doesNotMatch(await pluginRow.innerText(), /v--|作者：/);
  await pluginRow.click();
  const pluginDetail = page.locator('.plugin-detail');
  await pluginDetail.getByRole('heading', {name:/状态恢复专用/}).waitFor();
  await pluginDetail.getByText(/连续调用失败.*共 4 次/).waitFor();
  await pluginDetail.getByText('连续失败已暂停调用，依赖它的技能暂不可用；「修复并重试」立即解封，5 分钟后也会自动重试。', {exact:true}).waitFor();
  const repair = pluginDetail.getByRole('button', {name:'修复并重试', exact:true});
  await repair.waitFor();
  await pluginDetail.getByText('查看技术详情', {exact:true}).click();
  assert.equal(await pluginDetail.locator('.plugin-failure-diagnostic pre').innerText(), 'missing field storage');
  await page.screenshot({path:resolve(runtime.directory,'plugin-failure-detail.png')});
  await page.setViewportSize({width:390,height:700});
  const narrowGeometry = await repair.evaluate(button => {
    const rect = button.getBoundingClientRect();
    return {left:rect.left,right:rect.right,width:innerWidth,documentWidth:document.documentElement.scrollWidth};
  });
  assert.ok(narrowGeometry.left >= 0 && narrowGeometry.right <= narrowGeometry.width + 1, JSON.stringify(narrowGeometry));
  assert.ok(narrowGeometry.documentWidth <= narrowGeometry.width, JSON.stringify(narrowGeometry));
  await page.screenshot({path:resolve(runtime.directory,'plugin-failure-detail-390.png')});
  const mobileLayout = await page.evaluate(() => {
    const workspace = document.querySelector('.plugin-workspace');
    const aside = workspace.querySelector('aside');
    const main = workspace.querySelector('main');
    const back = workspace.querySelector('.workspace-back');
      const title = workspace.querySelector('.plugin-title-line h3').getBoundingClientRect();
    return {
      width: innerWidth,
      mobileMedia: matchMedia('(max-width: 760px)').matches,
      workspaceClass: workspace.className,
      asideDisplay: getComputedStyle(aside).display,
      mainDisplay: getComputedStyle(main).display,
      backDisplay: getComputedStyle(back).display,
        titleWidth: title.width,
        titleHeight: title.height,
    };
  });
  console.log('Plugin detail narrow layout:', JSON.stringify(mobileLayout));
  assert.equal(mobileLayout.asideDisplay, 'none', JSON.stringify(mobileLayout));
  assert.equal(mobileLayout.backDisplay, 'inline-flex', JSON.stringify(mobileLayout));
  assert.ok(mobileLayout.titleWidth >= 160 && mobileLayout.titleHeight <= 150, JSON.stringify(mobileLayout));
  await repair.click();
  assert.equal(await page.evaluate(() => window.pluginRepairRequested), 'com.fixture.long-plugin-name');
  records.push({scope:'installed-plugin-error',action:'repair-and-retry',versionFallback:'visible',narrowGeometry});
  await page.getByRole('button', {name:/返回插件列表/}).click();
  await page.setViewportSize({width:1280,height:820});
  const opaquePluginId = '01742b7aa61666f9eccf12bfa704bad75a7284cb697a6089eafb25e817eea470';
  const opaquePluginRow = page.locator('.plugin-list-item').filter({hasText:'插件 · 01742b7a'});
  await opaquePluginRow.waitFor();
  const opaquePluginRowText = await opaquePluginRow.innerText();
  assert.match(opaquePluginRowText, /发布者未注明/);
  assert.match(opaquePluginRowText, /版本未提供/);
  assert.doesNotMatch(opaquePluginRowText, new RegExp(opaquePluginId));
  await opaquePluginRow.click();
  await pluginDetail.getByRole('heading', {name:'插件 · 01742b7a', exact:true}).waitFor();
  const opaquePluginDetailText = await pluginDetail.innerText();
  assert.match(opaquePluginDetailText, /当前运行\s+版本未提供/);
  assert.doesNotMatch(opaquePluginDetailText, /v--/);
  assert.doesNotMatch(await pluginDetail.locator('.plugin-title-line h3').innerText(), new RegExp(opaquePluginId));
  records.push({scope:'installed-plugin-opaque-identity',checks:['short readable title','unknown author fallback','missing version fallback']});
  await page.setViewportSize({width:390,height:700});
  assert.ok(await pluginDetail.evaluate(element => element.scrollWidth <= element.clientWidth + 1));
  await page.screenshot({path:resolve(runtime.directory,'plugin-opaque-identity-390.png')});
  await page.getByRole('button',{name:/返回插件列表/}).click();
  await page.setViewportSize({width:1280,height:820});
  const disabledRow = page.locator('.plugin-list-item').filter({hasText:'已停用插件'});
  assert.match(await disabledRow.innerText(), /已停用/);
  assert.match(await disabledRow.innerText(), /v1\.2\.0/);
  const updateRow = page.locator('.plugin-list-item').filter({hasText:'可更新插件'});
  assert.match(await updateRow.innerText(), /可更新/);
  await updateRow.click();
  await pluginDetail.getByRole('button', {name:'更新到 v2.0.0',exact:true}).waitFor();
  await pluginDetail.getByRole('tab', {name:'版本',exact:true}).click();
  await pluginDetail.getByText('v2.0.0',{exact:true}).waitFor();
  await page.screenshot({path:resolve(runtime.directory,'plugin-update-versions.png')});
  const corruptRow = page.locator('.plugin-list-item').filter({hasText:'损坏来源插件'});
  assert.match(await corruptRow.innerText(), /需要处理/);
  await corruptRow.click();
  await pluginDetail.getByText(/最近调用失败.*共 2 次/).waitFor();
  await pluginDetail.getByRole('button', {name:'修复并重试',exact:true}).waitFor();
  await pluginDetail.getByText('查看技术详情',{exact:true}).click();
  assert.equal(await pluginDetail.locator('.plugin-failure-diagnostic pre').innerText(),'source archive is corrupted');
  records.push({scope:'installed-plugin-status-matrix',checks:['disabled','updatable','corrupt-source','retry-action']});
  await page.evaluate(() => window.extensionFixture.setPage('control'));
  await page.getByRole('searchbox',{name:'搜索扩展',exact:true}).waitFor();
  for (const width of [320,240,180]) {
    await page.setViewportSize({width,height:680});
    await search().fill('长关键词'.repeat(100));
    assert.ok(await page.locator('.extension-search-control').evaluate(e => {const r=e.getBoundingClientRect();return r.left>=0 && r.right<=innerWidth && e.scrollWidth<=e.clientWidth+1;}));
    await clear().click();
  }
  await search().fill('输入法组合中');
  await search().dispatchEvent('keydown',{key:'Escape',bubbles:true,isComposing:true});
  assert.equal(await search().inputValue(),'输入法组合中');
  await page.keyboard.press('Escape');
  assert.equal(await search().inputValue(),'');
  await page.setViewportSize({ width: 1280, height: 820 });
  await page.goto(`http://127.0.0.1:${server.httpServer.address().port}/scripts/fixtures/extension-search.html?large-market`);
  const marketRows = page.locator('.market-item');
  await page.getByText('6038 个扩展', { exact: true }).waitFor();
  assert.equal(await marketRows.count(), 48);
  const more = page.getByRole('button', { name: /^显示更多（还有/ });
  await more.press('Enter');
  assert.equal(await marketRows.count(), 96);
  assert.ok(await marketRows.nth(48).evaluate(row => row === document.activeElement));
  await marketRows.nth(48).click();
  const list = page.locator('.market-list');
  const beforeLateSource = await list.evaluate(node => node.scrollTop);
  await page.evaluate(() => window.extensionFixture.addMarketSource());
  await page.getByText('6039 个扩展', { exact: true }).waitFor();
  assert.equal(await marketRows.nth(48).getAttribute('aria-expanded'), 'true');
  assert.ok(Math.abs(await list.evaluate(node => node.scrollTop) - beforeLateSource) <= 1);
  await search().fill('边界技能 6037');
  await marketRows.getByText('边界技能 6037', { exact: true }).waitFor();
  assert.equal(await marketRows.count(), 1);
  await search().fill('未注册技能');
  await page.getByText('没有匹配的扩展', { exact: true }).waitFor();
  await search().fill('');
  assert.equal(await marketRows.count(), 48);
  assert.deepEqual(errors,[]);
  console.log(JSON.stringify({result:'PASS',tab_checks:records.length,bulk_asset_checks:bulkRecords.length,error_retry_checks:1,standalone_checks:3,narrow_control_checks:3,rule_full_list_checks:1,large_market_checks:1,evidence:runtime.directory,scope:'Real React pages at supported desktop sizes and narrow control fixtures; supplemental regression, NOT production e2e or production DOM geometry'}));
} finally {
  await page.screenshot({path:resolve(runtime.directory,'final-state.png')});
  writeFileSync(resolve(runtime.directory,'extension-search.json'),JSON.stringify({records,bulkRecords,errors},null,2));
  await browser.close();
  await server.close();
}
