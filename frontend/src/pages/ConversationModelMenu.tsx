import { useEffect, useRef, useState } from 'react';
import { Check, ChevronDown, CircleAlert, Clock, Cpu, Plus, RotateCw, Settings2 } from 'lucide-react';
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
type Props = (DraftProps | SessionProps) & {
  services?: import('../services/managedSessions').ManagedServiceCatalog;
  onSelectService?: (serviceId?: string, modelId?: string) => Promise<boolean>;
  onOpenServices?: (add: boolean) => void;
  onSwitchToCodex?: () => void;
};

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
  const service = props.services;
  const selectedRoute = service?.selected;
  const selectedService = service?.groups.find(group => group.id === selectedRoute?.service_id);
  const serviceStatus = selectedRoute && !service?.supported ? '已保留选择，切回 Codex 生效'
    : !service?.selection_available && selectedRoute ? '服务配置已变更，重新选用'
    : service?.pending ? '下一轮生效' : selectedRoute ? '执行器已接纳' : '';
  const label = (service?.supported ? selectedRoute?.model_id : undefined) || options.find(option => option.id === displayId)?.label
    || displayId || model?.model || '模型';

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

  function close() {
    if (disclosure.current) disclosure.current.open = false;
    trigger.current?.focus({ preventScroll: true });
  }

  async function choose(id: string) {
    if (props.disabled || locked) return;
    if (selectedRoute && !await props.onSelectService?.()) return;
    if (id !== (currentId ?? '') || (!draft && props.pendingModelId)) void props.onSelect(id);
    close();
  }

  async function chooseService(serviceId?: string, modelId?: string) {
    if (await props.onSelectService?.(serviceId, modelId)) close();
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
      title={selectedRoute ? [label, selectedService?.name ?? selectedRoute.service_id, serviceStatus].filter(Boolean).join(' · ')
        : displayId ? label : draft ? '模型 · 执行器默认' : model?.model || '选择对话模型'}
      aria-description={serviceStatus || undefined}
      onClick={event => { if (props.disabled) event.preventDefault(); }}>
      <Cpu size={14} aria-hidden="true" className="conversation-model-compact-icon" />
      <span>{label}</span>
      {selectedRoute && !service?.selection_available ? <CircleAlert size={13} aria-hidden="true" />
        : service?.pending ? <Clock size={13} aria-hidden="true" />
        : <ChevronDown size={12} aria-hidden="true" />}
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
      {service && props.onOpenServices ? <>
        {serviceStatus ? <p role="status">{selectedService?.name || selectedRoute?.service_id} {serviceStatus}</p> : null}
        {selectedRoute ? <button type="button" onClick={() => void chooseService()} disabled={props.disabled}>
          <Cpu size={14} aria-hidden="true" /><span>使用执行器模型</span>
        </button> : null}
        {service.groups.map(group => <div key={group.id} className="conversation-service-model-group" role="group" aria-label={group.name}>
          <div title={group.name}>{group.name}</div>
          {!group.codex_compatible ? <p>此服务仅提供 Anthropic 接口，当前会话绑定需要 OpenAI 兼容端点。</p>
            : !service.supported ? <p>切换到 Codex 后可使用此服务。</p> : null}
          {group.models.map(model => {
            const chosen = selectedRoute?.service_id === group.id && selectedRoute.model_id === model;
            return <button key={model} type="button" aria-pressed={chosen} title={model}
              disabled={props.disabled || !service.supported || !group.codex_compatible}
              onClick={() => void chooseService(group.id, model)}>
              {chosen ? <Check size={14} aria-hidden="true" /> : <span aria-hidden="true" />}
              <span>{model}</span>
            </button>;
          })}
        </div>)}
        {!service.supported && props.onSwitchToCodex && !service.pending_executor ? <button type="button" disabled={props.disabled}
          onClick={() => { close(); props.onSwitchToCodex?.(); }}><Cpu size={14} aria-hidden="true" /><span>切换到 Codex</span></button> : null}
        <button type="button" onClick={() => { close(); props.onOpenServices?.(true); }}>
          <Plus size={14} aria-hidden="true" /><span>添加服务</span>
        </button>
        <button type="button" onClick={() => { close(); props.onOpenServices?.(false); }}>
          <Settings2 size={14} aria-hidden="true" /><span>管理服务</span>
        </button>
      </> : null}
    </div>
  </details>;
}
