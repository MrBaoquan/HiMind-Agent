import { ChevronDown, ChevronUp, Hammer, ListChecks, RefreshCw } from 'lucide-react';
import { BusyIndicator } from '../components/BusyIndicator';
import { useEffect, useId, useMemo, useRef, useState } from 'react';
import { agentApi, type ConversationPreviewReceipt, type PluginConversationPreviewContribution, type PluginItem, type WorkspaceRegistrySnapshot } from '../services/agentApi';
import { WorkspaceBrowser, emptyWorkspaceBrowser, type WorkspaceBrowserState } from './WorkspaceBrowser';
import type { ManagedPreviewBinding } from './ConversationWorkspace';
import { ManagedPreviewToolbar } from './ManagedPreviewToolbar';
import './ConversationManagedPreview.css';

type Provider = { plugin: PluginItem; viewId: string; viewTitle: string; contract: PluginConversationPreviewContribution };
type Operation = ConversationPreviewReceipt['operation'];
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
  const [busy, setBusy] = useState<Operation | ''>('');
  const [sessionReceipt, setSessionReceipt] = useState<ConversationPreviewReceipt>();
  const [taskReceipt, setTaskReceipt] = useState<ConversationPreviewReceipt>();
  const [verified, setVerified] = useState<{ key: string; url: string }>();
  const [detailsOpen, setDetailsOpen] = useState(false);
  const [buildOpen, setBuildOpen] = useState(false);
  const [editingConfiguration, setEditingConfiguration] = useState(false);
  const detailsTitle = useId();
  const detailsId = useId();
  const detailsHeading = useRef<HTMLHeadingElement>(null);
  const detailsTrigger = useRef<HTMLButtonElement>(null);
  const buildId = useId();

  useEffect(() => {
    if (detailsOpen) detailsHeading.current?.focus({ preventScroll: true });
  }, [detailsOpen]);

  function closeDetails() {
    setDetailsOpen(false);
    detailsTrigger.current?.focus({ preventScroll: true });
  }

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
    .map(view => ({ plugin, viewId: view.id, viewTitle: view.short_title || view.title, contract: view.conversation_preview! }))), [plugins]);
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

  async function run(operation: Operation) {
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
      if (operation === 'build' || operation === 'verify') setTaskReceipt(value);
      else setSessionReceipt(value);
      if (!value.ok) {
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
        if (!sameBinding) setTaskReceipt(undefined);
        if (operation === 'start') {
          setEditingConfiguration(false);
          setBuildOpen(false);
          setDetailsOpen(false);
        }
        onBindingChange(next);
      }
      if (operation === 'stop') onBindingChange(undefined);
    } catch (error) {
      setNotice(`操作失败：${String(error)}`);
      if (operation === 'status') setVerified(undefined);
    } finally { setBusy(''); }
  }

  const bound = !editingConfiguration && binding && bindingId && activePreview;
  const browserState: WorkspaceBrowserState = bound && binding
    ? activePreview.url === binding.url
      ? binding.browser : { ...emptyWorkspaceBrowser, history: [activePreview.url], index: 0 }
    : emptyWorkspaceBrowser;

  const projectLabel = projectRoot.trim().split(/[\\/]/).filter(Boolean).pop() || '请选择工程';
  const title = selectedProvider?.viewTitle ?? '工程预览';
  const taskOperation = busy === 'build' || busy === 'verify';
  const sessionStatus = busy === 'stop' ? '停止中' : busy === 'status' ? '核对中'
    : sessionReceipt?.operation === 'status' && !sessionReceipt.ok ? '状态异常' : '运行中';
  const health = Boolean(bound && !(sessionReceipt?.operation === 'status' && !sessionReceipt.ok) && busy !== 'stop');
  const canBuild = Boolean(selectedProvider?.contract.build_capability || selectedProvider?.contract.verify_capability);
  const taskStatus = taskOperation ? operationProgress(busy) : taskReceipt ? operationResultTitle(taskReceipt) : '';
  const errorNotice = notice ? <p className="conversation-managed-preview-notice" role="alert">{notice}</p> : null;
  const workspaceNotice = workspaceRoot && registered && !currentIsRegistered && !chosenRoot
    ? <p className="conversation-managed-preview-notice">请选择已登记的工作区，再填写工程目录。</p> : null;
  const configuration = <div className={`conversation-managed-preview-fields${providers.length === 1 ? ' single-provider' : ''}`}>
    {providers.length > 1 ? <label>运行目标<select aria-label="运行目标" value={selectedProvider ? `${selectedProvider.plugin.id}/${selectedProvider.viewId}` : ''}
      onChange={event => setProviderKey(event.target.value)} disabled={Boolean(bound) || busy !== ''}>
      <option value="">选择工程类型</option>
      {providers.map(item => <option key={`${item.plugin.id}/${item.viewId}`} value={`${item.plugin.id}/${item.viewId}`}>{item.plugin.name || item.plugin.id} · {item.contract.title}</option>)}
    </select></label> : null}
    <label>项目工作区<select aria-label="项目工作区" value={chosenRoot} onChange={event => setRegisteredRoot(event.target.value)} disabled={Boolean(bound) || busy !== ''}>
      <option value="">选择已登记工作区</option>
      {registeredRoots.map(item => <option key={item.id} value={item.path}>{projectNames.get(item.project_id) || item.path}</option>)}
    </select></label>
    <label className="conversation-managed-preview-project-path">工程目录<input value={projectRoot} spellCheck={false}
      placeholder="登记工作区中的工程目录" onChange={event => setProjectRoot(event.target.value)} readOnly={Boolean(bound)} disabled={busy !== ''} /></label>
    {tool ? <label className="conversation-managed-preview-cli-path">{tool.label}<input value={toolPath} spellCheck={false}
      placeholder="本机可执行文件路径" onChange={event => setToolPath(event.target.value)} readOnly={Boolean(bound)} disabled={busy !== ''} /></label> : null}
  </div>;
  const panelError = bound && sessionReceipt?.operation === 'stop' && !sessionReceipt.ok
    ? sessionReceipt : undefined;

  return <section className="conversation-managed-preview" aria-label={title}>
    {bound ? <>
      <WorkspaceBrowser
        key={binding.sessionId}
        state={browserState}
        managedPreview
        renderToolbar={actions => {
          const pickActions = actions.pick;
          return <ManagedPreviewToolbar
            project={projectLabel}
            path={projectRoot}
            status={sessionStatus}
            health={health}
            detailsId={detailsId}
            detailsOpen={detailsOpen}
            detailsTrigger={detailsTrigger}
            details={() => { setDetailsOpen(value => !value); setBuildOpen(false); }}
            build={canBuild ? () => { setDetailsOpen(false); setBuildOpen(true); setNotice(''); } : undefined}
            stop={selectedProvider?.contract.stop_capability ? () => void run('stop') : undefined}
            browser={{ ...actions, pick: pickActions ? {
              ...pickActions,
              disabled: pickActions.disabled || Boolean(busy),
            } : undefined }} />;
        }}
        onAttach={onAttach}
        onComment={onComment ? comment => onComment({ ...comment, preview: `${binding.label} · ${projectLabel} · ${binding.sessionId.slice(0, 10)}` }) : undefined}
        onDiagnostics={onComment ? items => onComment({
          url: activePreview.url,
          preview: `${binding.label} · ${projectLabel} · ${binding.sessionId.slice(0, 10)}`,
          text: ('浏览器错误：\n' + items.slice(0, 5).map(item => `[${item.kind}] ${item.message}`).join('\n')).slice(0, 1100),
        }) : undefined}
        onNavigate={browser => onBindingChange({ ...binding, url: activePreview.url, browser })} />
      <div className="conversation-managed-preview-build-dock" data-open={buildOpen}>
        {canBuild ? <button type="button" className="conversation-managed-preview-build-toggle"
          aria-expanded={buildOpen} aria-controls={buildId} onClick={() => { setDetailsOpen(false); setBuildOpen(value => !value); }}>
          {taskStatus ? <span className={taskOperation || !taskReceipt?.ok ? 'is-error' : 'is-success'}>{taskStatus}</span>
            : <span>构建与校验</span>}
          {buildOpen ? <ChevronDown size={14} aria-hidden="true" /> : <ChevronUp size={14} aria-hidden="true" />}
        </button> : null}
        {buildOpen && canBuild ? <section id={buildId} className="conversation-managed-preview-build-panel" aria-label="构建与校验">
          <div className="conversation-managed-preview-build-actions" role="group" aria-label="构建与校验操作">
            {selectedProvider?.contract.build_capability ? <button type="button" className="btn btn-primary" disabled={busy !== ''} onClick={() => void run('build')}>
              <Hammer size={14} aria-hidden="true" />构建工程
            </button> : null}
            {selectedProvider?.contract.verify_capability ? <button type="button" className="btn" disabled={busy !== ''} onClick={() => void run('verify')}>
              <ListChecks size={14} aria-hidden="true" />校验工程
            </button> : null}
          </div>
          {errorNotice}
          {taskReceipt ? <PreviewOperationResult receipt={taskReceipt} projectRoot={projectRoot} /> : null}
        </section> : null}
      </div>
      {panelError ? <PreviewOperationResult receipt={panelError} projectRoot={projectRoot} /> : null}
      {detailsOpen ? <section id={detailsId} className="conversation-managed-preview-details" aria-labelledby={detailsTitle}
        onKeyDown={event => {
          if (event.key !== 'Escape' || event.defaultPrevented || event.nativeEvent.isComposing) return;
          event.preventDefault();
          event.stopPropagation();
          closeDetails();
        }}>
        <header className="conversation-managed-preview-details-heading">
          <h2 id={detailsTitle} ref={detailsHeading} tabIndex={-1}>工程与会话</h2>
          <button type="button" className="btn" onClick={closeDetails}>关闭</button>
        </header>
        <div className="conversation-managed-preview-details-body">
          <dl>
            <dt>工程</dt><dd title={projectRoot}>{projectLabel}</dd>
            <dt>工作区</dt><dd>{chosenRoot}</dd>
            <dt>运行目标</dt><dd>{selectedProvider?.contract.title}</dd>
            <dt>会话 ID</dt><dd><code>{binding.sessionId}</code></dd>
            {tool ? <><dt>{tool.label}</dt><dd><code>{toolPath}</code></dd></> : null}
          </dl>
          <button type="button" className="btn" disabled={busy !== ''} onClick={() => {
            setDetailsOpen(false);
            setBuildOpen(false);
            setEditingConfiguration(true);
            setSessionReceipt(undefined);
          }}>更换工程</button>
        </div>
      </section> : null}
    </> : <div className="conversation-managed-preview-content">
      {errorNotice}
      {workspaceNotice}
      {selectedProvider ? <>
        {configuration}
        <div className="conversation-managed-preview-build-actions">
          <button type="button" className="btn btn-primary" disabled={!canInvoke || busy !== ''}
            onClick={() => void run('start')}>{busy === 'start' ? '正在启动…' : bindingId ? '重新连接开发会话' : '启动开发会话'}</button>
          {editingConfiguration && binding ? <button type="button" className="btn" disabled={busy !== ''} onClick={() => {
            setProviderKey(`${binding.pluginId}/${binding.viewId}`);
            setRegisteredRoot(binding.registeredRoot);
            setProjectRoot(binding.workspaceRoot);
            setToolPath(binding.toolPath ?? '');
            setNotice('');
            setEditingConfiguration(false);
          }}>返回当前工程</button> : null}
        </div>
        {busy === 'start' ? <p className="conversation-managed-preview-busy" role="status"><BusyIndicator size={13} />{operationProgress(busy)}</p> : null}
        {sessionReceipt && (!sessionReceipt.ok || sessionReceipt.operation === 'stop')
          ? <PreviewOperationResult receipt={sessionReceipt} projectRoot={projectRoot} /> : null}
      </> : <p className="conversation-managed-preview-notice">当前没有已启用的工程预览插件。</p>}
    </div>}
  </section>;
}
function PreviewOperationResult({ receipt, projectRoot }: { receipt: ConversationPreviewReceipt; projectRoot: string }) {
  const operation = operationName(receipt.operation);
  const title = !receipt.ok ? `${operation}失败`
    : receipt.operation === 'verify' ? '工程校验通过'
    : receipt.operation === 'stop' ? '开发会话已停止' : `${operation}完成`;
  const stderr = receipt.stderr?.trim().split(/\r?\n/).pop();
  const message = receipt.summary?.message?.trim() || stderr;
  const exitCode = typeof receipt.exit_code === 'number' ? `退出码 ${receipt.exit_code}` : '';
  const fileCount = typeof receipt.artifact?.file_count === 'number' ? `${receipt.artifact.file_count} 个文件` : '';
  const hash = receipt.artifact?.sha256 ? `SHA-256 ${receipt.artifact.sha256.slice(0, 12)}` : '';
  const metadata = [exitCode, fileCount, hash].filter(Boolean).join(' · ');
  const artifactPath = receipt.artifact?.path;
  return <section className={`conversation-managed-preview-result${receipt.ok ? '' : ' is-error'}`} aria-label="最近操作结果">
    <div className="conversation-managed-preview-result-copy" role={receipt.ok ? 'status' : 'alert'}>
      <strong>{title}</strong>
      {metadata ? <span>{metadata}</span> : null}
      {message ? <p>{message}</p> : null}
    </div>
    <div className="conversation-managed-preview-result-actions">
      {receipt.ok && artifactPath && isWithinPath(artifactPath, projectRoot)
        ? <button type="button" className="btn" onClick={() => void agentApi.openFolder(artifactPath)}>打开产物</button> : null}
      <details className="conversation-managed-preview-receipt">
        <summary>查看工具回执</summary>
        <pre>{JSON.stringify(receipt, null, 2)}</pre>
      </details>
    </div>
  </section>;
}

function operationName(operation: ConversationPreviewReceipt['operation']) {
  return operation === 'build' ? '构建'
    : operation === 'verify' ? '工程校验'
      : operation === 'stop' ? '停止会话'
        : operation === 'status' ? '读取状态' : '启动会话';
}

function operationProgress(operation: string) {
  return operation === 'build' ? '正在构建工程…'
    : operation === 'verify' ? '正在校验工程…'
      : operation === 'stop' ? '正在停止开发会话…'
      : operation === 'status' ? '正在读取会话状态…' : '正在启动开发会话…';
}

function operationResultTitle(receipt: ConversationPreviewReceipt) {
  return !receipt.ok ? `${operationName(receipt.operation)}失败`
    : receipt.operation === 'verify' ? '工程校验通过'
      : receipt.operation === 'build' ? '构建完成'
        : operationName(receipt.operation);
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
