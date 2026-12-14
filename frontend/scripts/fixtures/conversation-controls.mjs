export const executorTrigger = page => page.locator('summary[aria-label="对话执行器"]');
export const permissionTrigger = page => page.locator('summary[aria-label="权限"]');
export const permissionMenu = page => page.locator('.is-permission[open] .conversation-toolbar-options');
export const sessionRows = page => page.locator('.conversation-session-link');
export const historyToggle = page => page.locator('.conversation-history-toggle');
export const sessionDetails = page => page.getByRole('region', { name: '会话详情', exact: true })
  .or(page.getByRole('dialog', { name: '会话详情', exact: true })).first();
export const openCodeConfig = page => page.getByRole('region', { name: 'OpenCode 运行配置', exact: true });

export async function selectExecutor(page, provider) {
  await executorTrigger(page).click();
  await page.locator(`[data-executor="${provider}"]`).click();
}

export async function selectPermission(page, permission) {
  if (!await permissionMenu(page).isVisible()) await permissionTrigger(page).click();
  await permissionMenu(page).locator(`[data-permission="${permission}"]`).click();
}

export async function showOpenCodeConfig(page) {
  if (await openCodeConfig(page).isVisible()) return;
  await executorTrigger(page).click();
  await page.getByRole('button', { name: 'OpenCode 运行配置', exact: true }).click();
}

export async function showHistory(page) {
  const list = page.getByRole('complementary', { name: '对话列表', exact: true });
  if (!await list.isVisible()) {
    await historyToggle(page).or(page.getByRole('button', { name: '主导航', exact: true })).first().click();
    await list.waitFor();
  }
}

export async function sessionAction(page, name, row = sessionRows(page).and(page.locator('[aria-pressed="true"]'))) {
  const menu = page.getByRole('menu', { name: /^对话操作 · / });
  if (!await menu.isVisible()) {
    const manage = ['重命名','置顶','取消置顶','归档','恢复会话','删除对话','恢复已删除的对话',
      '标记任务完成','交付记录','重新打开任务','交接到另一对话','压缩前保留交接','取回压缩前的交接'].includes(name);
    const titleMenu = page.getByRole('button', { name: manage ? '管理会话' : '会话操作', exact: true });
    if (await titleMenu.isVisible() && await row.and(page.locator('[aria-pressed="true"]')).count()) {
      await titleMenu.click();
    } else {
      await showHistory(page);
      await row.first().press('Shift+F10');
    }
  }
  if (/^导出 (Markdown|JSON)$/.test(name)) await menu.getByRole('menuitem', { name: '导出对话…' }).click();
  return menu.getByRole('menuitem', { name, exact: true });
}

export async function showSessionDetails(page) {
  await (await sessionAction(page, '会话详情')).click();
  await sessionDetails(page).waitFor();
}

export async function waitForSessionFocus(page) {
  await page.waitForFunction(() => document.activeElement?.matches('.conversation-session-link, .conversation-history-toggle, .conversation-title-menu'));
}
