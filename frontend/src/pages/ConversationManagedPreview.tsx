import { Hammer, RefreshCw, Square, TriangleAlert } from 'lucide-react';
import { useEffect, useMemo, useState } from 'react';
import { agentApi, type ConversationPreviewReceipt, type PluginConversationPreviewContribution, type PluginItem, type WorkspaceRegistrySnapshot } from '../services/agentApi';
import { WorkspaceBrowser, emptyWorkspaceBrowser, type WorkspaceBrowserState } from './WorkspaceBrowser';
import type { ManagedPreviewBinding } from './ConversationWorkspace';
import './ConversationManagedPreview.css';

type Provider = { plugin: PluginItem; viewId: string; viewTitle: string; contract: PluginConversationPreviewContribution };
function sessionFacts(receipt: ConversationPreviewReceipt) {
  if (!receipt.runtime) throw new Error('回执缺少开发会话信息。');
  return { sessionId: receipt.runtime.id, url: receipt.runtime.preview.url };
}

export function ConversationManagedPreview({ workspaceRoot, plugins, binding, onBindingChange, onAttach, onComment }: {
  workspaceRoot?: string;
  plugins: PluginItem[];
  binding?: ManagedPreviewBinding;
  onBindingChange: (binding: ManagedPreviewBinding | undefined) => void;
  onAttach?: (image: File) => Promise<boolean>;
  onComment?: React.ComponentProps<typeof WorkspaceBrowser>['onComment'];
}) {
  const [registered, setRegistered] = useState<WorkspaceRegistrySnapshot>();
  const [providerKey, setProviderKey] = useState(binding ? `${binding.pluginId}/${binding.viewId}` : '');
  const [registeredRoot, setRegisteredRoot] = useState(binding?.registeredRoot ?? '');
  const [projectRoot, setProjectRoot] = useState(binding?.workspaceRoot ?? workspaceRoot ?? '');
  const [toolPath, setToolPath] = useState(binding?.toolPath ?? '');
  const [notice, setNotice] = useState('');
  const [busy, setBusy] = useState('');
  const [receipt, setReceipt] = useState<ConversationPreviewReceipt>();
  const [verified, setVerified] = useState<{ key: string; url: string }>();

  useEffect(() => {
    if (binding?.workspaceRoot) setProjectRoot(binding.workspaceRoot);
    else setProjectRoot(workspaceRoot ?? '');
  }, [binding?.workspaceRoot, workspaceRoot]);

  useEffect(() => {
    let live = true;
    void agentApi.workspaceRegistry().then(workspaces => {
      if (live) setRegistered(workspaces);
    }).catch(error => { if (live) setNotice(`读取登记工作区失败：${String(error)}`); });
    return () => { live = false; };
  }, []);

  const providers = useMemo<Provider[]>(() => plugins.flatMap(plugin => (plugin.views ?? [])
    .filter(view => view.conversation_preview && plugin.enabled && plugin.kind === 'plugin')
    .map(view => ({ plugin, viewId: view.id, viewTitle: view.title, contract: view.conversation_preview! }))), [plugins]);
  const selectedProvider = providers.find(item => `${item.plugin.id}/${item.viewId}` === providerKey) ?? providers[0];
  const projectNames = new Map(registered?.projects.map(project => [project.id, project.name]) ?? []);
  const registeredRoots = registered?.workspaces.filter(item => item.role === 'root') ?? [];
  const enclosingRoots = registeredRoots.filter(item => isWithinPath(workspaceRoot, item.path)).sort((a, b) => b.path.length - a.path.length);
  const currentIsRegistered = enclosingRoots.length > 0;
  const chosenRoot = registeredRoot && registeredRoots.some(item => samePath(item.path, registeredRoot)) ? registeredRoot
    : enclosingRoots[0]?.path ?? '';
  const tool = selectedProvider?.contract.tool_path;
  const bindingId = binding && selectedProvider && sameSession(binding, selectedProvider, projectRoot.trim(), chosenRoot)
    ? binding.sessionId : undefined;
  const pluginId = selectedProvider?.plugin.id;
  const viewId = selectedProvider?.viewId;
  const checkKey = JSON.stringify([pluginId, viewId, chosenRoot, projectRoot.trim(), toolPath.trim(), bindingId]);
  const activePreview = verified?.key === checkKey ? verified : undefined;
  const canInvoke = Boolean(pluginId && viewId && chosenRoot && projectRoot.trim() && (!tool || toolPath.trim()));

  useEffect(() => {
    if (!bindingId || !pluginId || !viewId || !canInvoke || activePreview) return;
    let live = true;
    void agentApi.invokeConversationPreviewCapability({
      pluginId, viewId, operation: 'status', workspaceRoot: chosenRoot,
      sessionId: bindingId, projectRoot: projectRoot.trim(), toolPath: toolPath.trim(),
    }).then(value => {
      if (!live) return;
      if (!value.ok) throw new Error('原开发会话已结束。');
      const facts = sessionFacts(value);
      if (facts.sessionId !== bindingId) throw new Error('原开发会话已更换。');
      setVerified({ key: checkKey, url: facts.url });
      const sameBinding = binding?.sessionId === facts.sessionId && binding.url === facts.url;
      onBindingChange({
        pluginId,
        viewId,
        sessionId: facts.sessionId,
        url: facts.url,
        workspaceRoot: projectRoot.trim(),
        registeredRoot: chosenRoot,
        label: selectedProvider?.contract.title ?? '工程预览',
        ...(tool ? { toolPath: toolPath.trim() } : {}),
        browser: sameBinding && binding?.browser
          ? binding.browser : { ...emptyWorkspaceBrowser, history: [facts.url], index: 0 },
      });
    }).catch(error => { if (live) setNotice(`无法恢复预览。请重新启动或连接开发会话。 ${String(error)}`); });
    return () => { live = false; };
  }, [bindingId, pluginId, viewId, canInvoke, activePreview, chosenRoot, projectRoot, toolPath, checkKey]);

  async function run(operation: 'start' | 'status' | 'stop' | 'build' | 'verify') {
    if (!selectedProvider || !canInvoke) return;
    setBusy(operation); setNotice('');
    try {
      const value = await agentApi.invokeConversationPreviewCapability({
        pluginId: selectedProvider.plugin.id,
        viewId: selectedProvider.viewId,
        operation,
        workspaceRoot: chosenRoot,
        sessionId: bindingId,
        projectRoot: projectRoot.trim(),
        toolPath: toolPath.trim(),
      });
      setReceipt(value);
      const code = value.exit_code;
      if (!value.ok) {
        setNotice(code ? `开发工具返回退出码 ${code}。请检查下方回执。` : '操作失败，请检查下方回执。');
        if (operation === 'status') setVerified(undefined);
        return;
      }
      if (operation === 'start' || operation === 'status') {
        const facts = sessionFacts(value);
        if (operation === 'status' && bindingId && facts.sessionId !== bindingId) {
          setNotice('开发会话已更换，当前预览仍绑定旧会话。');
          setVerified(undefined);
          return;
        }
        const label = selectedProvider.contract.title;
        const nextKey = JSON.stringify([pluginId, viewId, chosenRoot, projectRoot.trim(), toolPath.trim(), facts.sessionId]);
        const sameBinding = binding && binding.sessionId === facts.sessionId && binding.url === facts.url;
        const next: ManagedPreviewBinding = {
          pluginId: selectedProvider.plugin.id, viewId: selectedProvider.viewId,
          sessionId: facts.sessionId, url: facts.url, workspaceRoot: projectRoot.trim(), registeredRoot: chosenRoot, label,
          ...(tool ? { toolPath: toolPath.trim() } : {}),
          browser: sameBinding ? binding.browser : { ...emptyWorkspaceBrowser, history: [facts.url], index: 0 },
        };
        setVerified({ key: nextKey, url: facts.url });
        onBindingChange(next);
      }
      if (operation === 'stop') onBindingChange(undefined);
    } catch (error) {
      setNotice(`操作失败：${String(error)}`);
      if (operation === 'status') setVerified(undefined);
    } finally { setBusy(''); }
  }

  const bound = binding && bindingId && activePreview;
  const browserState: WorkspaceBrowserState = bound && binding
    ? activePreview.url === binding.url
      ? binding.browser : { ...emptyWorkspaceBrowser, history: [activePreview.url], index: 0 }
    : emptyWorkspaceBrowser;

  const projectLabel = projectRoot.trim().split(/[\\/]/).filter(Boolean).pop() || '请选择工程';
  const title = selectedProvider?.viewTitle ?? '工程预览';
  return <section className="conversation-managed-preview" aria-label={title}>
    <header className="conversation-managed-preview-heading">
      <div><strong>{title}</strong>{selectedProvider ? <span>{selectedProvider.contract.title}</span> : null}</div>
      <small title={projectLabel}>{projectLabel}</small>
    </header>
    <div className="conversation-managed-preview-controls">
      <label>预览 Provider<select aria-label="预览 Provider" value={selectedProvider ? `${selectedProvider.plugin.id}/${selectedProvider.viewId}` : ''}
        onChange={event => setProviderKey(event.target.value)} disabled={busy !== ''}>
        <option value="">选择已启用的 Provider</option>
        {providers.map(item => <option key={`${item.plugin.id}/${item.viewId}`} value={`${item.plugin.id}/${item.viewId}`}>{item.plugin.name || item.plugin.id} · {item.contract.title}</option>)}
      </select></label>
      <label>登记工作区<select aria-label="登记工作区" value={chosenRoot} onChange={event => setRegisteredRoot(event.target.value)} disabled={busy !== ''}>
        <option value="">选择项目工作区</option>
        {registeredRoots.map(item => <option key={item.id} value={item.path}>{projectNames.get(item.project_id) || item.path}</option>)}
      </select></label>
      <label>工程目录<input value={projectRoot} spellCheck={false} placeholder="登记工作区内的工程目录" onChange={event => setProjectRoot(event.target.value)} disabled={busy !== ''} /></label>
      {tool ? <label>{tool.label}<input value={toolPath} spellCheck={false} placeholder="本机可执行文件路径" onChange={event => setToolPath(event.target.value)} disabled={busy !== ''} /></label> : null}
    </div>
    {notice ? <p className="conversation-managed-preview-notice" role="alert">{notice}</p> : null}
    {!providers.length ? <p className="conversation-managed-preview-empty">当前没有已启用且声明了对话预览的插件。</p> : null}
    {workspaceRoot && !currentIsRegistered ? <p className="conversation-managed-preview-notice" role="status">当前目录不在登记工作区下。请选择已登记的工作区并填写工程目录。</p> : null}
    {bound ? <div className="conversation-managed-preview-session">
      <div className="conversation-managed-preview-session-head">
        <span title={binding.url}>{binding.label} · 会话已绑定</span>
        <code>{binding.sessionId.slice(0, 10)}</code>
      </div>
      <div className="conversation-managed-preview-actions" role="group" aria-label="开发会话操作">
        <button type="button" className="btn btn-icon" title="读取开发会话状态" aria-label="读取开发会话状态" disabled={busy !== ''} onClick={() => void run('status')}><RefreshCw size={14} /></button>
        {selectedProvider?.contract.build_capability ? <button type="button" className="btn btn-icon" title="构建" aria-label="构建" disabled={busy !== ''} onClick={() => void run('build')}><Hammer size={14} /></button> : null}
        {selectedProvider?.contract.verify_capability ? <button type="button" className="btn btn-icon" title="校验工程" aria-label="校验工程" disabled={busy !== ''} onClick={() => void run('verify')}><TriangleAlert size={14} /></button> : null}
        {selectedProvider?.contract.stop_capability ? <button type="button" className="btn btn-icon" title="停止此开发会话" aria-label="停止此开发会话" disabled={busy !== ''} onClick={() => void run('stop')}><Square size={14} /></button> : null}
      </div>
      <WorkspaceBrowser key={binding.sessionId} state={browserState} managedPreview onAttach={onAttach}
        onComment={onComment ? comment => onComment({ ...comment, preview: `${binding.label} · ${projectLabel} · ${binding.sessionId.slice(0, 10)}` }) : undefined}
        onDiagnostics={onComment ? items => onComment({ url: activePreview.url,
          preview: `${binding.label} · ${projectLabel} · ${binding.sessionId.slice(0, 10)}`,
          text: ('浏览器错误：\n' + items.slice(0, 5).map(item => `[${item.kind}] ${item.message}`).join('\n')).slice(0, 1100) }) : undefined}
        onNavigate={browser => onBindingChange({ ...binding, url: activePreview.url, browser })} />
    </div> : <div className="conversation-managed-preview-start">
      <button type="button" className="btn btn-primary" disabled={!canInvoke || busy !== ''}
        onClick={() => void run('start')}>{busy === 'start' ? '正在启动…' : bindingId ? '重新连接开发会话' : '启动开发会话'}</button>
    </div>}
    {busy && busy !== 'start' ? <p className="conversation-managed-preview-notice" role="status">正在执行 {busy}…</p> : null}
    {receipt !== undefined ? <details className="conversation-managed-preview-receipt" open>
      <summary>开发工具回执</summary>
      {(() => {
        const artifactPath = receipt.artifact?.path;
        return typeof artifactPath === 'string' && isWithinPath(artifactPath, projectRoot.trim())
          ? <button type="button" className="btn" onClick={() => void agentApi.openFolder(artifactPath)}>打开构建产物</button> : null;
      })()}
      <pre>{JSON.stringify(receipt, null, 2)}</pre>
    </details> : null}
  </section>;
}

function sameSession(binding: ManagedPreviewBinding, provider: Provider, project: string, registeredRoot: string) {
  return binding.pluginId === provider.plugin.id && binding.viewId === provider.viewId
    && samePath(binding.workspaceRoot, project) && samePath(binding.registeredRoot, registeredRoot);
}

function samePath(left?: string, right?: string) {
  return Boolean(left && right && left.replace(/[\\/]+$/, '').toLowerCase() === right.replace(/[\\/]+$/, '').toLowerCase());
}

function isWithinPath(candidate?: string, root?: string) {
  if (!candidate || !root) return false;
  const normalize = (path: string) => {
    const segments = path.replace(/[\\/]+/g, '/').split('/').filter(segment => segment && segment !== '.');
    return segments.includes('..') ? '' : segments.join('/').toLowerCase();
  };
  const child = normalize(candidate);
  const parent = normalize(root);
  return Boolean(child && parent && (child === parent || child.startsWith(`${parent}/`)));
}
