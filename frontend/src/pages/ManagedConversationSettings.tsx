import { useEffect, useId, useRef, useState } from 'react';
import { managedProviderNames, managedSessions, type ManagedModel, type ManagedSession, type ManagedSettings, type ManagedStatus } from '../services/managedSessions';
import { BusyIndicator } from '../components/BusyIndicator';
import './ManagedConversationSettings.css';

function modelLabel(model: ManagedModel | null) {
  return model ? [model.provider, model.model, model.reasoning_effort].filter(Boolean).join(' · ') : '执行器尚未报告';
}

export function codexAccessLabel(access: string | undefined) {
  switch (access) {
    case 'workspace_tools_unelevated': return '工作区执行 · Windows 兼容沙箱';
    case 'workspace_tools': return '工作区执行 · 系统沙箱';
    case 'text_suggestions': return '仅文字对话';
    default: return '权限待确认';
  }
}

export function ManagedConversationSettings({ id, session, capabilities }: { id?: string; session: ManagedSession; capabilities?: ManagedStatus['runtime_capabilities'] }) {
  const [settings, setSettings] = useState<ManagedSettings | null>(null);
  const [loading, setLoading] = useState(true);
  const [failed, setFailed] = useState(false);
  const [refresh, setRefresh] = useState(0);
  const [modelChoice, setModelChoice] = useState('');
  const [savingModel, setSavingModel] = useState(false);
  const [modelIssue, setModelIssue] = useState('');
  const [modelNotice, setModelNotice] = useState('');
  const modelInputId = useId();
  const modelHintId = useId();
  const requestVersion = useRef(0);
  const selectionSession = useRef('');
  useEffect(() => {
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
  }, [session.session_id, session.runtime_provider, refresh]);
  const codex = session.runtime_provider === 'personal.codex';
  const claude = session.runtime_provider === 'personal.claude';
  const harness = session.runtime_provider === 'acp.deepseek-harness';
  const access = capabilities?.execution_access ?? settings?.execution_access;
  const codexTools = codex && (access === 'workspace_tools' || access === 'workspace_tools_unelevated');
  const modelOptions = harness && settings?.can_change_model ? settings.available_models ?? [] : [];
  const chosenModel = modelOptions.find(model => model.id === modelChoice);
  async function applyModel() {
    if (!harness || !settings?.can_change_model || !chosenModel || modelChoice === settings.current_model_id || savingModel || loading) return;
    const version = requestVersion.current;
    const requestedModel = modelChoice;
    setSavingModel(true); setModelIssue(''); setModelNotice('');
    try {
      const value = await managedSessions.setModel(session.session_id, requestedModel);
      if (requestVersion.current !== version) return;
      if (value.session_id !== session.session_id || value.runtime_provider !== session.runtime_provider
        || value.current_model_id !== requestedModel || value.state === 'unavailable') throw new Error('Model selection was not confirmed');
      setSettings(value);
      setModelNotice(`已应用模型：${value.available_models?.find(model => model.id === requestedModel)?.label || chosenModel.label}`);
    } catch {
      if (requestVersion.current === version) setModelIssue('未能确认模型已更新，当前选择已保留。请刷新设置核对后再试。');
    } finally {
      if (requestVersion.current === version) setSavingModel(false);
    }
  }
  return <section id={id} className="workspace-conversation-settings" aria-label="会话设置">
    <div className="workspace-conversation-settings-toolbar"><strong>会话设置</strong><button type="button" className="btn" disabled={loading || savingModel} onClick={() => setRefresh(value => value + 1)}>刷新设置</button></div>
    {claude ? <p>{access === 'selected_workspace_files'
      ? 'Claude Code 默认仅对话。可为本轮选择文件；命令工具未启用。'
      : '此 Claude Code 会话仅用于对话，文件和命令工具未启用。'}</p> : null}
    <details className="workspace-conversation-capabilities">
      <summary>执行器能做什么</summary>
      {capabilities ? <ul>
        <li><strong>文件与图片：</strong>{codex ? `${codexTools ? '允许读取及修改当前工作区、执行原生命令；不允许联网或提权。' : access === 'text_suggestions' ? '当前会话仅提供文字建议。' : '暂时无法确认工具权限。'}${capabilities.supports_image_context ? '可为本轮添加工作区内的 PNG 或 JPEG。' : '当前运行时未启用图片输入。'}` : claude ? (capabilities.execution_access === 'selected_workspace_files' ? '可为本轮选择只读或可修改的文件；命令与图片未启用。' : '当前会话仅支持文字对话。') : harness ? '当前工作区只读；不允许写文件或执行命令，未启用图片附件。' : '这是已退役执行器的历史记录。'}</li>
        <li><strong>审批与提问：</strong>{codex || claude ? '此处不支持通用工具审批或结构化提问。' : '收到待处理提示时，请在执行器原客户端处理。'}</li>
        <li><strong>运行控制：</strong>{capabilities.supports_turn_interrupt ? '可停止本轮。' : '只能停止整个会话的运行。'}{codexTools ? '已启动的命令可能在本轮停止后继续运行。' : ''}{codex && capabilities.supports_turn_steer ? '运行中可写草稿，主动追加到当前轮次。' : '运行中可写草稿，当前适配器未接入轮次追加。'}当前连接未启用消息排队。</li>
        <li><strong>历史与交接：</strong>同一对话沿用原生会话。可将文字交接到同项目草稿。</li>
        <li><strong>未启用：</strong>编辑已发内容、分支、文件回滚。</li>
      </ul> : <p role="status">执行器尚未报告可用能力。</p>}
    </details>
    {loading ? <p role="status"><BusyIndicator />读取执行器设置…</p> : failed || settings?.state === 'unavailable' ? <p role="status">暂时无法取得模型设置，可刷新或重新连接执行器。</p> : null}
    {harness && settings && settings.state !== 'unavailable' ? settings.can_change_model ? modelOptions.length ? <form className="workspace-conversation-model" aria-label="会话模型选择" aria-busy={savingModel} onSubmit={event => { event.preventDefault(); void applyModel(); }}>
      <fieldset disabled={savingModel || loading}>
        <label htmlFor={modelInputId}>当前对话模型</label>
        <div className="workspace-conversation-model-controls">
          <select id={modelInputId} title={chosenModel?.label} aria-describedby={modelHintId} value={chosenModel ? modelChoice : ''} onChange={event => { setModelChoice(event.target.value); setModelIssue(''); setModelNotice(''); }}>
            <option value="" disabled>选择模型与来源</option>
            {modelOptions.map(model => <option key={model.id} value={model.id}>{model.label}</option>)}
          </select>
          <button type="submit" className="btn" disabled={savingModel || !chosenModel || modelChoice === settings.current_model_id}>{savingModel ? <BusyIndicator size={14} /> : null}{savingModel ? '正在应用' : '应用模型'}</button>
        </div>
      </fieldset>
      <p id={modelHintId}>仅更改当前对话，点击“应用模型”后生效。</p>
      {modelIssue ? <p className="workspace-conversation-model-error" role="alert">{modelIssue}</p> : null}
      {modelNotice ? <p role="status">{modelNotice}</p> : null}
    </form> : <p role="status">执行器暂未提供可选模型，可刷新设置后重试。</p> : <p>此会话暂未提供模型切换。</p> : null}
    {settings ? <dl>
      <div><dt>当前执行器</dt><dd>{managedProviderNames[session.runtime_provider]}</dd></div>
      {codex ? <div><dt>工具权限</dt><dd>{codexAccessLabel(access)}</dd></div> : null}
      <div><dt>{codex ? '会话模型配置' : '下一步使用模型'}</dt><dd>{modelLabel(settings.current_model)}{settings.current_source === 'executor_default' ? '（沿用执行器默认）' : ''}</dd></div>
      {!codex ? <div><dt>最近请求使用模型</dt><dd>{modelLabel(settings.last_used_model)}</dd></div> : null}
      <div><dt>新对话默认模型</dt><dd>{modelLabel(settings.new_conversation_default)}</dd></div>
    </dl> : null}
    <p>默认模型对应当前执行器和会话目录。新建时沿用执行器默认，已有会话保留原生设置。</p>
    {codex ? <p>Codex 报告当前或最近保存的模型配置，不代表每轮实际调用的模型。</p> : null}
    {codex ? <p>工具权限在新建时确定；需要其他权限时，请新建对话。{access === 'workspace_tools_unelevated' ? '当前使用隔离较少的 Windows 兼容沙箱。' : ''}</p> : null}
    {!harness ? <p>模型在执行器原客户端中调整；此处仅按需读取。</p> : null}

  </section>;
}
