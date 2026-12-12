import React, { useRef, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { Shell } from '/src/components/Shell';
import { InstalledPage } from '/src/pages/InstalledPage';
import { CapabilityLibraryPage } from '/src/pages/CapabilityLibraryPage';
import { GlobalSearch } from '/src/components/GlobalSearch';
import { useCapabilityCatalog } from '/src/capabilities/useCapabilityCatalog';
import { capabilitySearchItem, capabilityTypes } from '/src/capabilities/model';
import { restoreNavigationFocus } from '/src/components/navigationReturnFocus';
import { useExtensionSearch } from '/src/components/ExtensionSearch';
import { agentApi } from '/src/services/agentApi';
import { assetPacks } from '/src/services/assetPacks';
import { capabilityInput, rule, asset } from './capability-data';
import '/src/appearance/bootstrap';
import '/styles.css';
const noop = () => {}, stats = { rules: 0, assets: 0, refreshes: 0, writes: 0, requests: [] };
const controls = { failRules: false, failAssets: false, malformedRules: false, malformedAssets: false, delay: 5 };
agentApi.instructionPackDrafts = async () => { stats.rules++; await new Promise(resolve => setTimeout(resolve, controls.delay)); if (controls.failRules) throw new Error('fixture rule error'); return controls.malformedRules ? [{ manifest: { id: {} } }] : [rule]; };
assetPacks.request = async (operation, input) => { stats.requests.push({ operation, input }); if (operation !== 'list') { stats.writes++; throw new Error('read only'); } stats.assets++; await new Promise(resolve => setTimeout(resolve, controls.delay)); if (controls.failAssets) throw new Error('fixture asset error'); return { items: controls.malformedAssets ? [null] : [asset], total: 1, warnings: [] }; };
agentApi.workConversationsPage = async () => ({ sessions: [], summaries: {}, total: 0, omitted: 0, snapshot_id: 'fixture', observed_at: '2026-12-02' });
const ownerInput = capabilityInput(67);
function SourceRows({ records, kind }) { const { query } = useExtensionSearch(); return <section aria-label="来源记录">{records.filter(item => item.kind === kind && (!query || `${item.id} ${item.name}`.includes(query))).map(item => <p key={item.key}>{item.name} · {item.versionLabel}</p>)}</section>; }
function App() {
  const [route, setRoute] = useState({ page: 'installed', capabilityView: 'catalog' }), [open, setOpen] = useState(false), [ownerError, setOwnerError] = useState(''), [input, setInput] = useState(ownerInput);
  const context = useRef(), frame = useRef(), focus = useRef();
  const saveContext = useRef(value => { context.current = value; }).current;
  const catalog = useCapabilityCatalog({ enabled: route.capabilityView !== 'manage' || open, input, ownerIssues: { plugin: ownerError }, ownerLoading: false, refreshOwners: async () => { stats.refreshes++; } });
  const navigate = target => { const next = typeof target === 'string' ? { page: target } : target; if (route.capabilityView !== 'manage' && next.capabilityView === 'manage') frame.current = { target: route, label: '能力库', focus: { workId: document.activeElement?.getAttribute('data-work-id') } }; setRoute(next); };
  const back = () => { setRoute({ page: 'installed', capabilityView: 'catalog' }); if (frame.current) focus.current = restoreNavigationFocus(frame.current); };
  window.capabilityFixture = { stats, controls, route, items: catalog.items, issues: catalog.issues, loading: catalog.loading, context: context.current, setOwnerError, setInput, initialInput: ownerInput, refresh: catalog.refresh, back };
  const kind = route.kind || 'plugin', counts = Object.fromEntries([...Object.keys(capabilityTypes), 'policy'].map(key => [key, catalog.items.filter(item => item.kind === key).length]));
  return <Shell currentPage="installed" onNavigate={navigate} onOpenSearch={() => setOpen(true)} approvalCount={0} workflowApprovalCount={0} identity={null} dashboardEnabled={true} agentVersion="fixture" updateBusy={false} currentTask={null} activeRunCount={0} activeRun={null} quickPluginViews={[]} onOpenPluginView={noop} onOpenSettings={noop} onOpenDashboard={noop} onOpenBuiltinAi={noop} onCheckUpdate={noop} onOpenAgentDirectory={noop} onQuit={noop}>
    {route.capabilityView === 'manage' ? <InstalledPage key={`${kind}:${route.assetId}`} kind={kind} counts={counts} dashboardEnabled={true} targetId={route.assetId} targetVersion={route.assetVersion} targetSource={route.assetSource} onBackToLibrary={back} onSelectKind={next => setRoute({ page: 'installed', capabilityView: 'manage', kind: next })}><SourceRows records={catalog.items} kind={kind} /></InstalledPage> : <CapabilityLibraryPage catalog={catalog} initialContext={context.current} onContextChange={saveContext} onNavigate={navigate} onManageKind={kind => navigate({ page: 'installed', capabilityView: 'manage', kind })} />}
    {open ? <GlobalSearch work={[]} registry={null} results={{ items: [], issues: [], loading: false, ready: true, refresh: async () => {}, hasMorePublications: false }} capabilities={catalog.items.map(capabilitySearchItem)} issues={catalog.issues} onClose={() => setOpen(false)} onAction={action => { if (action.kind === 'navigate') navigate(action.target); }} /> : null}
  </Shell>;
}
createRoot(document.getElementById('root')).render(<App />);
