import { useEffect, useRef, useState } from 'react';
import { Check, ChevronDown, Cpu, RotateCw } from 'lucide-react';
import { managedSessions, type ManagedModelOption, type ManagedSession, type ManagedSettings } from '../services/managedSessions';
import { BusyIndicator } from '../components/BusyIndicator';
import { navigateMenu } from './ConversationToolbarMenu';

type DraftProvider = 'personal.codex' | 'acp.deepseek-harness' | 'acp.opencode';
type DraftProps = {
  disabled: boolean;
  provider: DraftProvider;
  workspace: string;
  runtimeInstanceId?: string;
  selectedModelId?: string;
  onSelect: (id: string) => void;
};
type SessionProps = {
  disabled: boolean;
  session: ManagedSession;
  settings: ManagedSettings | null;
  pendingModelId?: string;
  onSettings: (value: ManagedSettings) => void;
  onSelect: (id: string) => Promise<void>;
  locked: boolean;
};
type Props = DraftProps | SessionProps;

export function ConversationModelMenu(props: Props) {
  const disclosure = useRef<HTMLDetailsElement>(null);
  const trigger = useRef<HTMLElement>(null);
  const request = useRef(0);
  const [catalog, setCatalog] = useState<ManagedModelOption[]>([]);
  const [loading, setLoading] = useState(true);
  const [failed, setFailed] = useState(false);
  const draft = 'workspace' in props;
  const locked = !draft && props.locked;
  const settings = draft ? null : props.settings;
  const options = draft ? catalog : settings?.can_change_model ? settings.available_models ?? [] : [];
  const currentId = draft ? props.selectedModelId : settings?.current_model_id;
  const model = settings?.current_model;
  const displayId = draft ? currentId : props.pendingModelId || currentId;
  const label = options.find(option => option.id === displayId)?.label || displayId || model?.model || '模型';

  useEffect(() => () => { request.current += 1; }, []);
  useEffect(() => {
    function dismiss(event: PointerEvent) {
      if (event.target instanceof Node && disclosure.current?.open && !disclosure.current.contains(event.target)) {
        disclosure.current.open = false;
      }
    }
    document.addEventListener('pointerdown', dismiss, true);
    return () => document.removeEventListener('pointerdown', dismiss, true);
  }, []);

  async function readOptions() {
    const version = ++request.current;
    setLoading(true);
    setFailed(false);
    try {
      if ('workspace' in props) {
        const result = props.provider === 'personal.codex'
          ? await managedSessions.codexModels(props.workspace)
          : await managedSessions.acpModels(props.workspace, props.provider, props.runtimeInstanceId);
        if (request.current === version) setCatalog(result);
      } else {
        const { session } = props;
        const value = await managedSessions.settings(session.session_id);
        if (request.current !== version) return;
        if (value.session_id !== session.session_id || value.runtime_provider !== session.runtime_provider || value.state === 'unavailable') {
          throw new Error('Model metadata unavailable');
        }
        props.onSettings(value);
      }
    } catch {
      if (request.current === version) setFailed(true);
    } finally {
      if (request.current === version) setLoading(false);
    }
  }

  function choose(id: string) {
    if (props.disabled || locked) return;
    if (id !== (currentId ?? '') || (!draft && props.pendingModelId)) void props.onSelect(id);
    if (disclosure.current) disclosure.current.open = false;
    trigger.current?.focus({ preventScroll: true });
  }

  return <details ref={disclosure} className="conversation-composer-model-menu" onToggle={event => {
    if (event.currentTarget.open) void readOptions();
  }} onKeyDown={event => {
    if (event.nativeEvent.isComposing || !event.currentTarget.open) return;
    if (event.key !== 'Escape') {
      navigateMenu(event);
      return;
    }
    event.preventDefault();
    event.stopPropagation();
    event.currentTarget.open = false;
    trigger.current?.focus({ preventScroll: true });
  }}>
    <summary ref={trigger} className="conversation-composer-model-trigger" aria-label="选择对话模型" aria-disabled={props.disabled}
      title={displayId ? label : draft ? '模型 · 执行器默认' : model?.model || '选择对话模型'}
      onClick={event => { if (props.disabled) event.preventDefault(); }}>
      <Cpu size={14} aria-hidden="true" className="conversation-model-compact-icon" /><span>{label}</span><ChevronDown size={12} aria-hidden="true" />
    </summary>
    <div className="conversation-composer-model-options" role="group" aria-label="对话模型">
      {draft ? <button type="button" aria-pressed={!currentId} disabled={props.disabled} onClick={() => choose('')}>
        {!currentId ? <Check size={14} aria-hidden="true" /> : <span aria-hidden="true" />}
        <span>执行器默认</span>
      </button> : null}
      {loading ? <p role="status"><BusyIndicator size={14} />读取模型…</p>
        : failed ? <button type="button" onClick={() => void readOptions()}><RotateCw size={14} aria-hidden="true" /><span>读取失败，重试</span></button>
        : options.length ? options.map(option => <button key={option.id} type="button"
          aria-pressed={option.id === currentId} disabled={props.disabled || locked} title={option.label} onClick={() => choose(option.id)}>
          {option.id === currentId ? <Check size={14} aria-hidden="true" /> : <span aria-hidden="true" />}
          <span>{option.label}</span>
        </button>)
        : <p>{model ? `当前模型 · ${model.model}` : '执行器未提供可选模型'}</p>}
      {!loading && !failed && locked ? <p>当前轮次结束后可切换模型</p> : null}
    </div>
  </details>;
}
