import { useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import { AlertCircle, Check, ChevronRight, RefreshCw, X } from 'lucide-react';
import { managedProviderNames, managedSessions, type ManagedExecutorRecord, type ManagedModel, type ManagedSession, type ManagedSettings, type ManagedStatus } from '../services/managedSessions';
import { BusyIndicator } from '../components/BusyIndicator';
import { recordedTimestamp } from './conversationTiming';
import './ManagedConversationSettings.css';

function modelLabel(model: ManagedModel | null | undefined) {
  return model ? [model.provider, model.model, model.reasoning_effort].filter(Boolean).join(' · ') : '执行器尚未报告';
}

export function codexAccessLabel(access: string | undefined) {
  switch (access) {
    case 'read_only': return '只读分析 · 原生';
    case 'workspace_write': return '工作区开发 · 原生';
    case 'full_access': return '完全访问 · 原生';
    case 'workspace_tools_unelevated': return '工作区执行 · Windows 兼容沙箱';
    case 'workspace_tools': return '工作区执行 · 系统沙箱';
    case 'text_suggestions': return '仅文字对话';
    default: return '权限待确认';
  }
}

export function codexAccessScope(access: string | undefined) {
  switch (access) {
    case 'read_only': return '使用 Codex 原生只读沙箱；本地文件不可写入。';
    case 'workspace_write': return '使用 Codex 原生工作区写入沙箱，可读写当前工作区并执行允许的命令。';
    case 'full_access': return '使用 Codex 原生完全访问；工作目录不是文件系统沙箱，不授予操作系统管理员权限。';
    case 'workspace_tools':
    case 'workspace_tools_unelevated': return '可读取和修改工作区、执行原生命令。禁止联网或提权。';
    case 'text_suggestions': return '无工作区文件权限，无法运行命令。';
    default: return '尚未确认工具权限。';
  }
}

export function claudeAccessLabel(access: string | undefined) {
  if (access === 'approval_required') return '操作需审批';
  if (access === 'read_only' || access === 'full_access') return codexAccessLabel(access);
  return access === 'selected_workspace_files' ? '本轮可授权指定文件'
    : access === 'text_suggestions' || access === 'conversation_only' ? '仅文字对话' : '权限待确认';
}

export function claudeAccessScope(access: string | undefined) {
  return access === 'read_only' ? '仅开放原生 Read、Glob、Grep；读取遵循原生规则，工作目录非沙箱。'
    : access === 'approval_required' ? 'Claude Code 执行命令、写入和编辑文件时在对话中请求确认，也可发起追问。'
    : access === 'full_access' ? 'Claude Code 原生完全访问；工作目录非沙箱，不授予管理员权限。'
    : access === 'selected_workspace_files' ? '仅限本轮选中的工作区文件，可设为只读或可修改。'
    : access === 'text_suggestions' || access === 'conversation_only' ? '此会话未开放文件工具。' : '尚未确认文件权限。';
}

export function harnessAccessLabel(access: string | undefined) {
  return ['read_only', 'workspace_write', 'full_access'].includes(access ?? '') ? codexAccessLabel(access) : '权限待确认';
}

export function harnessAccessScope(access: string | undefined) {
  switch (access) {
    case 'read_only': return '使用 Harness 原生只读策略；不可修改文件或执行命令。';
    case 'workspace_write': return '使用 Harness 原生工作区写入沙箱，可读写当前工作区并执行允许的命令。';
    case 'full_access': return 'Harness 原生完全访问；工作目录非沙箱，不授予管理员权限。';
    default: return '尚未确认工具权限。';
  }
}

export function opencodeAccessLabel(access: string | undefined) {
  return access === 'read_only' || access === 'full_access' ? codexAccessLabel(access) : '权限待确认';
}

export function opencodeAccessScope(access: string | undefined) {
  return access === 'read_only' ? '使用 OpenCode 原生只读策略；仅开放读取，其他工具被拒绝。'
    : access === 'full_access' ? 'OpenCode 原生完全访问；工作目录非沙箱，不授予管理员权限。'
    : '尚未确认工具权限。';
}

export function ManagedConversationSettings({ id, headingId, session, dates, capabilities, executor, onModelApplied, onClose }: {
  id: string; headingId: string; session: ManagedSession; capabilities?: ManagedStatus['runtime_capabilities']; executor?: ManagedExecutorRecord;
  dates?: ManagedStatus['dates'];
  onModelApplied?: (settings: ManagedSettings) => void; onClose: () => void;
}) {
  const [settings, setSettings] = useState<ManagedSettings | null>(null);
  const [loading, setLoading] = useState(true);
  const [failed, setFailed] = useState(false);
  const [refresh, setRefresh] = useState(0);
  const [modelChoice, setModelChoice] = useState('');
  const [savingModel, setSavingModel] = useState(false);
  const [modelIssue, setModelIssue] = useState('');
  const [modelNotice, setModelNotice] = useState('');
  const modelInputId = useId();
  const modelIssueId = useId();
  const heading = useRef<HTMLHeadingElement>(null);
  const body = useRef<HTMLDivElement>(null);
  const modelForm = useRef<HTMLFormElement>(null);
  const requestVersion = useRef(0);
  const selectionSession = useRef('');
  const retired = session.runtime_provider === 'himind.builtin';
  const created = recordedTimestamp(dates?.created_at);
  const activity = recordedTimestamp(dates?.last_activity_at);
  useLayoutEffect(() => {
    heading.current?.focus({ preventScroll: true });
  }, []);
  useLayoutEffect(() => {
    if (!(modelIssue || modelNotice) || !body.current || !modelForm.current) return;
    const scrollArea = body.current;
    const form = modelForm.current;
    // Keep the action in view when the result footer takes space from the scroll area.
    const revealModelAction = () => {
      const overflow = form.getBoundingClientRect().bottom - scrollArea.getBoundingClientRect().bottom;
      if (overflow > 0) scrollArea.scrollTop += Math.ceil(overflow);
    };
    revealModelAction();
    const observer = new ResizeObserver(revealModelAction);
    observer.observe(scrollArea);
    return () => observer.disconnect();
  }, [modelIssue, modelNotice]);
  useEffect(() => {
    if (retired) return;
    let canceled = false;
    const version = ++requestVersion.current;
    const identity = `${session.runtime_provider}:${session.session_id}`;
    const keepChoice = selectionSession.current === identity;
    selectionSession.current = identity;
    if (!keepChoice) setModelChoice('');
    setSavingModel(false); setModelIssue(''); setModelNotice('');
    setLoading(true); setFailed(false); setSettings(null);
    managedSessions.settings(session.session_id).then(value => {
      if (!canceled) {
        if (value.session_id !== session.session_id || value.runtime_provider !== session.runtime_provider) setFailed(true);
        else {
          setSettings(value);
          setModelChoice(current => keepChoice && value.available_models?.some(model => model.id === current)
            ? current : value.available_models?.some(model => model.id === value.current_model_id) ? value.current_model_id! : '');
        }
      }
    }).catch(() => { if (!canceled) setFailed(true); })
      .finally(() => { if (!canceled) setLoading(false); });
    return () => { canceled = true; if (requestVersion.current === version) requestVersion.current += 1; };
  }, [session.session_id, session.runtime_provider, retired, refresh]);
  const codex = session.runtime_provider === 'personal.codex';
  const claude = session.runtime_provider === 'personal.claude';
  const harness = session.runtime_provider === 'acp.deepseek-harness';
  const opencode = session.runtime_provider === 'acp.opencode';
  const nativeAcp = harness || opencode;
  const access = capabilities?.execution_access ?? settings?.execution_access;
  const nativeCodex = codex && ['read_only', 'workspace_write', 'full_access'].includes(access ?? '');
  const codexTools = nativeCodex || codex && (access === 'workspace_tools' || access === 'workspace_tools_unelevated');
  const modelOptions = nativeAcp && settings?.can_change_model ? settings.available_models ?? [] : [];
  const chosenModel = modelOptions.find(model => model.id === modelChoice);
  const knownSettings = !loading && !failed && settings?.state !== 'unavailable' ? settings : null;
  const verifiedOpenCodeAccess = knownSettings?.session_policy_verified === true
    && knownSettings.session_id === session.session_id && knownSettings.runtime_provider === 'acp.opencode'
    ? knownSettings.execution_access : undefined;
  const executorRecord = settings?.executor ?? executor;
  const binding = executorRecord?.state === 'bound' ? executorRecord.binding : null;
  const claudeNative = claude && (access === 'read_only' || access === 'full_access' || access === 'approval_required');
  const claudeFull = claude && access === 'full_access';
  const accessLabel = codex ? codexAccessLabel(access)
    : claude ? claudeAccessLabel(access)
    : harness ? harnessAccessLabel(access)
    : opencode ? opencodeAccessLabel(verifiedOpenCodeAccess)
    : retired ? '仅查看历史' : '权限待确认';
  const scope = codex ? codexAccessScope(access)
    : claude ? claudeAccessScope(access)
    : harness ? harnessAccessScope(access)
    : opencode ? opencodeAccessScope(verifiedOpenCodeAccess)
    : '旧版会话仅保留历史记录。';
  const interruption = !capabilities ? '停止范围待确认。'
    : capabilities.supports_turn_interrupt ? '可停止当前轮次。'
    : '此会话未报告停止当前轮次的能力。';
  async function applyModel() {
    if (!nativeAcp || !settings?.can_change_model || !chosenModel || modelChoice === settings.current_model_id || savingModel || loading) return;
    const version = requestVersion.current;
    const requestedModel = modelChoice;
    setSavingModel(true); setModelIssue(''); setModelNotice('');
    try {
      const value = await managedSessions.setModel(session.session_id, requestedModel);
      if (requestVersion.current !== version) return;
      if (value.session_id !== session.session_id || value.runtime_provider !== session.runtime_provider
        || value.current_model_id !== requestedModel || value.state === 'unavailable') throw new Error('Model selection was not confirmed');
      setSettings(value);
      onModelApplied?.(value);
      setModelNotice('模型已应用');
    } catch {
      if (requestVersion.current === version) setModelIssue('未能确认模型已更新，当前选择已保留。请刷新设置核对后再试。');
    } finally {
      if (requestVersion.current === version) setSavingModel(false);
    }
  }
  return <section id={id} className="workspace-conversation-settings" aria-labelledby={headingId}>
    <header className="workspace-conversation-settings-toolbar">
      <h3 id={headingId} ref={heading} tabIndex={-1} data-initial-focus>会话详情</h3>
      <div className="workspace-conversation-settings-actions">
        {!retired ? <button type="button" className="btn btn-icon" aria-label="刷新设置" title="刷新设置"
          disabled={loading || savingModel} onClick={() => setRefresh(value => value + 1)}><RefreshCw size={15} aria-hidden="true" /></button> : null}
        <button type="button" className="btn btn-icon" aria-label="关闭会话详情" title="关闭会话详情"
          onClick={onClose}><X size={17} aria-hidden="true" /></button>
      </div>
    </header>
    <div ref={body} className="workspace-conversation-settings-body">
      <dl className="workspace-conversation-settings-facts">
        <div><dt>执行器</dt><dd>{managedProviderNames[session.runtime_provider]}</dd></div>
        <div><dt>权限模式</dt><dd>{accessLabel}</dd></div>
        {created !== undefined ? <div><dt>创建时间</dt><dd><ConversationDate value={created} /></dd></div> : null}
        {activity !== undefined && (created === undefined || activity >= created)
          ? <div><dt>最后活动</dt><dd><ConversationDate value={activity} /></dd></div> : null}
        {settings && (codex || nativeAcp) ? <>
          <div><dt>当前模型配置</dt><dd>{modelLabel(settings.current_model)}
            {settings.current_source === 'executor_default' ? <small>沿用默认</small> : null}</dd></div>
          {settings.last_used_model ? <div><dt>最近实际使用</dt><dd>{modelLabel(settings.last_used_model)}</dd></div> : null}
          <div><dt>执行器默认模型</dt><dd>{modelLabel(settings.new_conversation_default)}</dd></div>
        </> : null}
      </dl>
      {!retired && loading ? <p className="session-settings-feedback" role="status"><BusyIndicator size={14} />正在读取执行器设置…</p>
        : !retired && (failed || !claude && settings?.state === 'unavailable') ? <p className="session-settings-feedback is-error" role="status"><AlertCircle size={14} aria-hidden="true" />暂时无法取得{claude ? '会话' : '模型'}设置。请刷新；若仍失败，请重新连接执行器。</p>
        : null}
      {nativeAcp && knownSettings ? knownSettings.can_change_model && modelOptions.length ? (
        <form ref={modelForm} className="workspace-conversation-model" aria-label="会话模型选择" aria-busy={savingModel} onSubmit={event => { event.preventDefault(); void applyModel(); }}>
          <fieldset disabled={savingModel || loading}>
            <label htmlFor={modelInputId}>切换当前对话模型</label>
            <div className="workspace-conversation-model-controls">
              <select id={modelInputId} title={chosenModel?.label} aria-describedby={modelIssue ? modelIssueId : undefined}
                value={chosenModel ? modelChoice : ''} onChange={event => { setModelChoice(event.target.value); setModelIssue(''); setModelNotice(''); }}>
                <option value="" disabled>选择模型与来源</option>
                {modelOptions.map(model => <option key={model.id} value={model.id}>{model.label}</option>)}
              </select>
              <button type="submit" className="btn session-settings-apply" disabled={savingModel || !chosenModel || modelChoice === knownSettings.current_model_id}>
                {savingModel ? <BusyIndicator size={14} /> : null}{savingModel ? '正在应用' : '应用模型'}
              </button>
            </div>
          </fieldset>
          {savingModel ? <span className="sr-only" role="status">正在应用模型</span> : null}
        </form>
      ) : <p className="session-settings-feedback" role="status">{knownSettings.can_change_model
        ? '执行器暂未提供可选模型。' : '此会话不支持切换模型。'}</p> : null}
      {!retired ? <div className="workspace-conversation-settings-limits">
        <h4>权限与运行限制</h4>
        <p>{scope}</p>
        <p>{interruption}{codexTools || claudeFull ? '已启动的命令可能在本轮停止后继续运行。' : ''}</p>
        <details className="workspace-conversation-capabilities">
          <summary><ChevronRight size={14} aria-hidden="true" />详细能力</summary>
          <ul>
            {codex ? <li>工具权限在新建对话时确定，已有对话不会自动升级。{access === 'workspace_tools_unelevated' ? '兼容沙箱隔离较少。' : ''}</li> : null}
            {claudeNative ? <li>工具权限在新建对话时确定，已有对话不会自动升级。</li> : null}
            {harness ? <>
              <li>工具权限在新建对话时确定，已有对话不会自动升级。</li>
              {access === 'read_only' ? <li>未开放文件写入和命令工具。</li>
                : access === 'workspace_write' || access === 'full_access' ? <li>使用官方原生文件和命令工具，遵循当前权限与平台配置。</li> : null}
            </> : null}
            {opencode ? <>
              <li>工具权限在新建对话时确定，已有对话不会自动升级。</li>
              {verifiedOpenCodeAccess === 'read_only' ? <li>未开放文件写入和命令工具。</li>
                : verifiedOpenCodeAccess === 'full_access' ? <li>沿用原生工具、MCP 和插件配置，网络遵循执行器配置。</li> : null}
              <li>此执行器未提供工作区写入沙箱。</li>
            </> : null}
            {claudeFull ? <><li>沿用原生工具、MCP、Skills 和 hooks 配置，HiMind 不强制开启。</li><li>外部工具遵循各自授权边界。</li></>
              : claudeNative ? <li>未开放写入、命令、MCP、Skills 或 hooks。文件读取仍遵循原生规则。</li> : null}
            {nativeCodex ? <>
              <li>原生工具、MCP 和插件继承用户与项目配置，HiMind 不强制开启。</li>
              <li>本地沙箱不约束 MCP、插件等外部工具的全部副作用。</li>
              <li>网络遵循原生配置；不保证与 Codex 命令行的默认行为相同。</li>
            </> : null}
            {codex ? <li>{capabilities?.supports_image_context ? '可粘贴 PNG/JPEG，或从工作区选图。图片仅随下一条消息发送。' : '当前无法添加图片。'}</li>
              : <li>{claude && !claudeFull ? '命令工具和图片输入未开放。' : '当前不支持图片输入。'}</li>}
            {harness ? <li>HiMind 会取消 Harness 的权限请求。此处无法回应协作提问。</li>
              : opencode ? <li>仅处理本轮会话权限请求，不处理协作提问。</li>
              : codex ? <li>原生审批请求会被拒绝。此处无法回应协作提问。</li>
              : <li>此处无法处理原生工具审批或协作提问。</li>}
            <li>{codex && capabilities?.supports_turn_steer
              ? '运行中可写草稿，主动追加到当前轮次。'
              : '运行中可写草稿，完成后发送。'}</li>
            {capabilities?.supports_message_queue === false ? <li>当前连接未启用消息排队。</li> : null}
            <li>可将文字交接为同项目的另一条对话草稿。</li>
            {codex ? <li>模型配置由 Codex 报告，不代表每轮实际调用。</li> : null}
          </ul>
        </details>
      </div> : <p className="session-settings-feedback">历史会话不能继续运行。</p>}
      <details className="workspace-conversation-capabilities" aria-label="执行器实例记录">
        <summary><ChevronRight size={14} aria-hidden="true" />执行器实例 · {binding ? '已绑定' : executorRecord?.state === 'unbound' ? '未记录' : '待核对'}</summary>
        {binding ? <>
          <dl className="workspace-conversation-settings-facts">
            <div><dt>配置实例</dt><dd>{binding.instance.instance_id}</dd></div>
            <div><dt>执行方式</dt><dd>{binding.instance.execution_type === 'app_server' ? 'AppServer' : binding.instance.execution_type === 'acp' ? 'ACP' : 'CLI'}</dd></div>
            <div><dt>程序路径</dt><dd>{binding.instance.executable}</dd></div>
            <div><dt>配置来源</dt><dd>{binding.instance.configuration_source}</dd></div>
            <div><dt>填写的版本</dt><dd>{binding.version.configured || '未填写'}</dd></div>
            <div><dt>{binding.version.source === 'cli_version' ? '实测 CLI 版本' : '协议报告版本'}</dt><dd>{binding.version.reported_version || '未报告'}</dd></div>
            <div><dt>执行器报告身份</dt><dd>{binding.version.reported_name || '未报告'}</dd></div>
            <div><dt>记录时间</dt><dd><time dateTime={binding.observed_at}>{new Date(binding.observed_at).toLocaleString('zh-CN', { hour12: false })}</time></dd></div>
            <div><dt>启动文件 SHA-256</dt><dd>{binding.instance.executable_sha256}</dd></div>
            <div><dt>配置摘要</dt><dd>{binding.instance.configuration_sha256}</dd></div>
          </dl>
          <p>创建时记录，未核验当前可用性或认证。摘要仅含启动文件。</p>
        </> : <p>{executorRecord?.state === 'unbound'
          ? '此会话未记录具体实例，历史记录保留；不会根据当前配置补绑。'
          : loading && !executorRecord ? '正在读取实例记录…' : '未能读取实例记录，请刷新设置后核对。'}</p>}
      </details>
    </div>
    {modelIssue || modelNotice ? <div className="workspace-conversation-settings-result">
      {modelIssue ? <p id={modelIssueId} className="session-settings-feedback is-error" role="alert"><AlertCircle size={14} aria-hidden="true" />{modelIssue}</p>
        : <p className="session-settings-feedback is-success" role="status"><Check size={14} aria-hidden="true" />{modelNotice}</p>}
    </div> : null}
  </section>;
}

function ConversationDate({ value }: { value: number }) {
  const date = new Date(value);
  return <time dateTime={date.toISOString()} title={date.toLocaleString()}>{date.toLocaleString([], {
    year: 'numeric', month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit',
  })}</time>;
}
