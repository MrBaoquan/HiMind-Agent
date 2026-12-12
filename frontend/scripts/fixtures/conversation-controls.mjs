export const executorTrigger = page => page.locator('summary[aria-label="对话执行器"]');
export const permissionTrigger = page => page.locator('summary[aria-label="权限"]');
export const permissionMenu = page => page.locator('.is-permission[open] .conversation-toolbar-options');
export const sessionRows = page => page.locator('.conversation-session-link');
export const historyToggle = page => page.locator('.conversation-history-toggle');
export const sessionDetails = page => page.getByRole('region', { name: '会话详情', exact: true });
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
  if (!await page.getByRole('combobox', { name: '对话状态' }).isVisible()) await historyToggle(page).click();
}

export async function sessionAction(page, name, row = sessionRows(page).and(page.locator('[aria-pressed="true"]'))) {
  const menu = page.getByRole('menu', { name: /^对话操作 · / });
  if (!await menu.isVisible()) {
    await showHistory(page);
    await row.press('Shift+F10');
  }
  return menu.getByRole('menuitem', { name, exact: true });
}

export async function showSessionDetails(page) {
  await (await sessionAction(page, '会话详情')).click();
  await sessionDetails(page).waitFor();
}

export async function waitForSessionFocus(page) {
  await page.waitForFunction(() => document.activeElement?.matches('.conversation-session-link, .conversation-history-toggle'));
}
