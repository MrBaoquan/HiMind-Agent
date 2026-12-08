import React, { useState } from 'react';
import { createRoot } from 'react-dom/client';
import { Shell } from '/src/components/Shell';
import { GlobalSearch } from '/src/components/GlobalSearch';
import { SettingsWindow } from '/src/components/SettingsWindow';
import { AppearancePanel } from '/src/components/AppearancePanel';
import { ModalSurface } from '/src/components/ModalSurface';
import { settingsWindowTarget } from '/src/settingsWindowTarget';
import { SETTINGS_CATALOG } from '/src/settingsCatalog';
import { settingsRailNavigation } from '/src/settingsRoutes';
import { useGlobalSearchShortcut } from '/src/search/useGlobalSearchShortcut';
import { projectWork } from '/src/work/model';
import { projectResults } from '/src/work/results';
import { agentApi } from '/src/services/agentApi';
import { registry, workflows, mission, delivery } from './result-catalog-data';
import '/src/appearance/bootstrap';
import '/styles.css';
const noop = () => {}, stats = { started: [], finished: [], actions: [], writes: 0 }, controls = { failure: false, moreFailure: false, expired: false };
const stamp = '2026-12-02T08:00:00Z';
const session = (id, title) => ({ session_id: id, provider_session_id: `native:${id}`, runtime_provider: 'personal.codex', project_id: 'p', workspace_ref: 'C:/fixture/p', title });
const local = session('local-session', '当前交付工作');
const localCatalog = { sessions: [local], summaries: { [local.session_id]: { title: local.title, updated_at: stamp } }, total: 1 };
const work = projectWork({ conversations: localCatalog, missions: [mission()], activities: [], registry });
const resultItems = projectResults({ workflows, missions: [mission()], links: null, registry, publications: { 'mission-1': { signature: 'fixture', value: delivery() } } });
const results = { items: resultItems, issues: [], loading: false, ready: true, registry, refresh: async () => {}, hasMorePublications: false, loadMorePublications: noop };
agentApi.workConversationsPage = async request => {
  const key = request.query || ''; stats.started.push({ ...request });
  await new Promise(resolve => setTimeout(resolve, key === '迟到' ? 650 : 15));
  try {
    if (controls.failure || request.cursor && controls.moreFailure) throw new Error('fixture metadata source unavailable');
    if (request.cursor && controls.expired) throw new Error('WORK_CATALOG_SNAPSHOT_EXPIRED');
    const items = key.includes('较早') ? Array.from({ length: 65 }, (_, index) => session(`older-${index}`, `较早测试对话 ${String(index).padStart(2, '0')}`)) : key === '迟到' ? [session('old-query', '迟到的旧查询')] : key === '快速' ? [session('fast-query', '快速新查询')] : [];
    const offset = request.cursor ? Number(request.cursor.split(':').pop()) : 0;
    const selected = items.slice(offset, offset + 50);
    return { schema_version: 'work.conversations.v1', sessions: selected, summaries: Object.fromEntries(selected.map(item => [item.session_id, { title: item.title, updated_at: stamp }])), total: items.length, snapshot_id: `query:${key}`, observed_at: stamp, omitted: 0, next_cursor: offset + 50 < items.length ? `query:${key}:${offset + 50}` : null };
  } finally { stats.finished.push(key); }
};
function App() {
  const initialField = new URLSearchParams(location.search).get('field');
  const [settings, setSettings] = useState(initialField ? settingsWindowTarget({ field: initialField }) : null), [revision, setRevision] = useState(0);
  const [open, setOpen] = useState(false), [otherModal, setOtherModal] = useState(false), [route, setRoute] = useState({ page: 'work' });
  const [draft, setDraft] = useState('这份草稿需要保留。');
  useGlobalSearchShortcut(!settings, () => setOpen(true));
  const locate = field => { setSettings(settingsWindowTarget({ panel: 'settings', section: 'general', field })); setRevision(value => value + 1); };
  window.globalSearchFixture = { stats, controls, route, locate, settings, back: () => setSettings(null), setOtherModal };
  if (settings) return <SettingsWindow activeKey={settings.railKey} fieldRequest={settings.field ? { id: settings.field, revision } : undefined} onSelect={(key, field) => { const next = settingsRailNavigation(key); setSettings(settingsWindowTarget({ ...next, field: field?.id })); setRevision(value => value + 1); }}>
    {settings.railKey === 'appearance' ? <AppearancePanel /> : <section><h1>{settings.railKey}</h1>{SETTINGS_CATALOG.filter(field => field.key === settings.railKey && (!field.tab || field.tab === settings.tab) && (!field.aiTab || field.aiTab === settings.aiTab)).map(field => <details key={field.id}><summary>配置 {field.label}</summary><label>{field.label}<input data-setting={field.id} defaultValue="" /></label></details>)}</section>}
  </SettingsWindow>;
  return <Shell currentPage={route.page} onNavigate={setRoute} onOpenSearch={() => setOpen(true)} approvalCount={0} workflowApprovalCount={0} identity={null} dashboardEnabled={false} agentVersion="fixture" updateBusy={false} currentTask={null} activeRunCount={0} quickPluginViews={[]} onOpenPluginView={noop} onOpenSettings={noop} onOpenDashboard={noop} onOpenBuiltinAi={noop} onCheckUpdate={noop} onOpenAgentDirectory={noop} onQuit={noop}>
    <h1>全局查找验证</h1><p data-testid="source-location">{JSON.stringify(route)}</p><textarea aria-label="保留的草稿" value={draft} onChange={event => setDraft(event.target.value)} /><button className="btn" onClick={() => setOtherModal(true)}>打开原有弹窗</button>
    {open ? <GlobalSearch work={work} registry={registry} results={results} capabilities={[
      { kind: 'skill', id: 'skill:delivery', name: '交付检查技能', source: '个人', status: '已分发', version: '1.0.0' },
      { kind: 'skill', id: 'skill:long', name: '长路径用例 ' + '项目发布版本与归档检查'.repeat(18), source: 'C:/fixture/' + 'long_unbroken_directory'.repeat(32) },
    ]} onClose={() => setOpen(false)} onAction={action => { stats.actions.push(action); if (action.kind === 'setting') locate(action.fieldId); else setRoute(action.target); }} /> : null}
    {otherModal ? <ModalSurface className="confirm-modal" titleId="other-title" onClose={() => setOtherModal(false)}><h2 id="other-title">原有弹窗</h2><button data-initial-focus onClick={() => setOtherModal(false)}>关闭原有弹窗</button></ModalSurface> : null}
  </Shell>;
}
createRoot(document.getElementById('root')).render(<App />);
