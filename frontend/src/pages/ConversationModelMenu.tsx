import { useEffect, useRef, useState, type ReactNode } from 'react';
import { Check, ChevronDown, CircleAlert, Clock, Cpu, Plus, RotateCw, Search, Settings2, Star } from 'lucide-react';
import { managedProviderNames, managedSessions, type ManagedModelOption, type ManagedSession, type ManagedSettings } from '../services/managedSessions';
import { BusyIndicator } from '../components/BusyIndicator';
import { useNavigationPreference } from '../components/useNavigationPreference';
import { ExecutorLogo, navigateMenu } from './ConversationToolbarMenu';
import { conversationPathKey } from './conversationWorkspaceTarget';
import { managedError } from './managedConversationModel';

const catalogTtl = 5 * 60_000;
const opencodeCatalogTtl = 15_000;
const modelFavoritesKey = 'workspace-conversation-model-favorites.v1';
function normalizeFavorites(input: unknown): string[] {
  if (!Array.isArray(input)) return [];
  return [...new Set(input.filter((value): value is string => typeof value === 'string' && value.length <= 2048))].slice(0, 80);
}
const effortLabels = { none: '无', minimal: '最低', low: '低', medium: '中', high: '高', xhigh: '极高', max: '最大', ultra: 'Ultra' };
export type ReasoningEffort = keyof typeof effortLabels;
export function isReasoningEffort(value: unknown): value is ReasoningEffort {
  return typeof value === 'string' && Object.prototype.hasOwnProperty.call(effortLabels, value);
}
type ModelCatalog = { options: ManagedModelOption[]; readAt: number; settings?: ManagedSettings };
const catalogs = new Map<string, ModelCatalog>();
const catalogReads = new Map<string, Promise<ModelCatalog>>();
const catalogListeners = new Set<() => void>();
let directorySubscription: Promise<() => void> | undefined;

function cacheCatalog(key: string, value: ModelCatalog) {
  catalogs.delete(key);
  catalogs.set(key, value);
  if (catalogs.size > 80) catalogs.delete(catalogs.keys().next().value!);
}

function watchCatalogDirectory(refresh: () => void) {
  catalogListeners.add(refresh);
  directorySubscription ??= Promise.resolve().then(() => managedSessions.onServiceDirectoryChange(() => {
    for (const value of catalogs.values()) value.readAt = 0;
    catalogReads.clear();
    for (const listener of catalogListeners) listener();
  })).catch(() => {
    directorySubscription = undefined;
    return () => {};
  });
  return () => { catalogListeners.delete(refresh); };
}

function readCatalog(key: string, load: () => Promise<ModelCatalog>) {
  const pending = catalogReads.get(key);
  if (pending) return pending;
  const next = load().then(value => {
    // A directory update can supersede this read while it is in flight.
    if (catalogReads.get(key) === next) cacheCatalog(key, value);
    return value;
  }).finally(() => {
    if (catalogReads.get(key) === next) catalogReads.delete(key);
  });
  catalogReads.set(key, next);
  return next;
}

type DraftProvider = 'personal.codex' | 'acp.deepseek-harness' | 'acp.opencode' | 'acp.workbuddy' | 'acp.antigravity';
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
  optimisticModelId?: string;
  onSettings: (value: ManagedSettings) => void;
  onSelect: (id: string) => Promise<void>;
  locked: boolean;
};
type Props = (DraftProps | SessionProps) & {
  instanceRevision?: string;
  favoriteInstanceId?: string;
  runtimeRevision?: number;
  onRepair?: () => Promise<void>;
  onSetUpExecutor?: () => void;
  nativeCatalog?: boolean;
  services?: import('../services/managedSessions').ManagedServiceCatalog;
  onSelectService?: (serviceId?: string, modelId?: string) => Promise<boolean>;
  onOpenServices?: (add: boolean) => void;
  executorChoices?: (close: () => void) => ReactNode;
  executorBusy?: boolean;
  reasoning?: { value: string; inherit?: ReasoningEffort; projectDefault: boolean; onChange: (value: string) => void };
};

export function ConversationModelMenu(props: Props) {
  const disclosure = useRef<HTMLDetailsElement>(null);
  const trigger = useRef<HTMLElement>(null);
  const request = useRef(0);
  const draft = 'workspace' in props;
  const executor = draft ? props.provider : props.session.runtime_provider;
  const catalogLifetime = executor === 'acp.opencode' ? opencodeCatalogTtl : catalogTtl;
  const key = JSON.stringify(draft
    ? [props.provider, conversationPathKey(props.workspace), props.runtimeInstanceId, props.instanceRevision, props.runtimeRevision]
    : [props.session.runtime_provider, conversationPathKey(props.session.workspace_ref), props.session.session_id, props.session.provider_session_id, props.instanceRevision, props.runtimeRevision]);
  const cached = catalogs.get(key);
  const [catalog, setCatalog] = useState<{ key: string; value: ModelCatalog }>();
  const [failure, setFailure] = useState<{ key: string; message: string; action: string; repair?: boolean; setup?: boolean }>();
  const [choosingService, setChoosingService] = useState<{ model?: string }>();
  const [search, setSearch] = useState('');
  const favorites = useNavigationPreference(modelFavoritesKey, normalizeFavorites);
  const serviceWrite = useRef(false);
  const inFlight = useRef(false);
  const entry = catalog?.key === key ? catalog.value : cached;
  const locked = !draft && props.locked;
  const settings = draft ? null : props.settings ?? entry?.settings;
  const options = draft ? entry?.options ?? [] : settings?.can_change_model ? settings.available_models ?? [] : [];
  const service = props.services;
  const showNative = props.nativeCatalog !== false && !(executor === 'acp.workbuddy' && service?.selected);
  const modelIssue = showNative && failure?.key === key ? failure : undefined;
  const loading = showNative && !entry && !settings && !modelIssue;
  const currentId = draft ? props.selectedModelId : settings?.current_model_id;
  const model = settings?.current_model;
  const displayId = draft ? currentId : props.optimisticModelId || props.pendingModelId || currentId;
  const nativeFavoriteScope = props.favoriteInstanceId ?? (draft ? props.runtimeInstanceId : undefined);
  const favoriteId = (id: string, serviceId?: string) => JSON.stringify(serviceId ? ['service', serviceId, id] : [executor, nativeFavoriteScope ?? '', id]);
  const query = search.trim().toLowerCase();
  const matches = (values: Array<string | undefined>) => !query || values.some(value => value?.toLowerCase().includes(query));
  const ordered = <T,>(values: T[], id: (value: T) => string) => [...values].sort((left, right) =>
    Number(favorites.value.includes(id(right))) - Number(favorites.value.includes(id(left))));
  const matchingOptions = ordered(options.filter(option => matches([option.label, option.model, option.id, option.provider])), option => favoriteId(option.id));
  const matchingServices = service?.groups.flatMap(group => {
    const models = ordered(group.models.filter(model => matches([group.name, model])), model => favoriteId(model, group.id));
    return models.length || !query ? [{ ...group, models }] : [];
  }) ?? [];
  const selectedRoute = service?.selected;
  const advertisedEfforts = draft && executor === 'personal.codex' && !selectedRoute && props.reasoning
    ? options.find(option => option.id === currentId)?.reasoning_efforts ?? [] : [];
  const efforts = (Object.keys(effortLabels) as ReasoningEffort[]).filter(effort => advertisedEfforts.includes(effort));
  const selectedService = service?.groups.find(group => group.id === selectedRoute?.service_id);
  const serviceStatus = selectedRoute && !service?.supported ? '当前执行器不支持此服务'
    : !service?.selection_available && selectedRoute ? '服务配置已变更，重新选用'
    : executor === 'acp.workbuddy' ? '' : service?.pending ? '下一轮生效' : selectedRoute ? '执行器已接纳' : '';
  const routeLabel = choosingService ? choosingService.model : service?.supported ? selectedRoute?.model_id : undefined;
  const label = routeLabel || options.find(option => option.id === displayId)?.label
    || displayId || model?.model || '模型';

  useEffect(() => () => {
    request.current += 1;
    inFlight.current = false;
  }, [key]);
  const refreshOpenCatalog = useRef<() => void>(() => {});
  refreshOpenCatalog.current = () => {
    if (disclosure.current?.open) void readOptions(true);
  };
  useEffect(() => watchCatalogDirectory(() => {
    if (disclosure.current?.open) refreshOpenCatalog.current();
    else {
      request.current += 1;
      inFlight.current = false;
    }
  }), []);
  useEffect(() => { refreshOpenCatalog.current(); }, [key]);
  useEffect(() => {
    function dismiss(event: PointerEvent) {
      if (event.target instanceof Node && disclosure.current?.open && !disclosure.current.contains(event.target)) {
        disclosure.current.open = false;
      }
    }
    document.addEventListener('pointerdown', dismiss, true);
    return () => document.removeEventListener('pointerdown', dismiss, true);
  }, []);

  async function readOptions(force = false) {
    if (!showNative) return;
    if ((!force && inFlight.current) || (!force && cached && Date.now() - cached.readAt < catalogLifetime)) return;
    const version = ++request.current;
    inFlight.current = true;
    setFailure(undefined);
    try {
      const value = await readCatalog(key, async () => {
        if ('workspace' in props) {
          const options = props.provider === 'personal.codex'
            ? await managedSessions.codexModels(props.workspace)
            : await managedSessions.acpModels(props.workspace, props.provider, props.runtimeInstanceId);
          return { options, readAt: Date.now() };
        }
        const { session } = props;
        const settings = await managedSessions.settings(session.session_id, session.runtime_provider === 'acp.opencode');
        if (settings.catalog_error) throw new Error(settings.catalog_error);
        if (settings.session_id !== session.session_id || settings.runtime_provider !== session.runtime_provider || settings.state === 'unavailable') {
          throw new Error('Model metadata unavailable');
        }
        return { options: settings.available_models ?? [], readAt: Date.now(), settings };
      });
      if (request.current !== version) return;
      if (!draft && value.settings) props.onSettings(value.settings);
      setCatalog({ key, value });
    } catch (error) {
      if (request.current !== version) return;
      const { detail } = managedError(error);
      const issue = [
        ['ANTIGRAVITY_AUTH_REQUIRED', '请先登录 Antigravity CLI', '管理执行器'],
        ['ANTIGRAVITY_RUNTIME_UNAVAILABLE', '找不到 Antigravity CLI', '管理执行器'],
        ['ANTIGRAVITY_ACP_UNSUPPORTED', '此 Antigravity CLI 的 ACP 协议不兼容', '管理执行器'],
        ['ANTIGRAVITY_PROFILE_INVALID', 'Antigravity CLI 配置不可用', '管理执行器'],
        ['WORKBUDDY_AUTH_REQUIRED', '使用原生模型需登录 WorkBuddy Code CLI', '管理执行器'],
        ['WORKBUDDY_CONFIG_DIRECTORY_UNAVAILABLE', 'WorkBuddy Code CLI 的账号配置不可用', '管理执行器'],
        ['WORKBUDDY_PROFILE_UNAVAILABLE', '找不到 WorkBuddy Code CLI', '管理执行器'],
        ['WORKBUDDY_RELEASE_UNSUPPORTED', '此 WorkBuddy Code CLI 版本暂不支持', '管理执行器'],
        ['OPENCODE_PROFILE_UNAVAILABLE', 'OpenCode 运行配置不可用', '重新读取'],
        ['OPENCODE_RUNTIME_UNAVAILABLE', '找不到 OpenCode 程序', '重新检测'],
        ['OPENCODE_NATIVE_EXECUTABLE_REQUIRED', 'OpenCode 启动项不是原生程序', '重新检测'],
        ['OPENCODE_ACP_UNSUPPORTED', 'OpenCode 版本的 ACP 协议不兼容', '重新检测'],
        ['OPENCODE_SESSION_POLICY_UNAVAILABLE', '无法验证 OpenCode 的会话权限', '重新检测'],
        ['OPENCODE_RPC_TIMEOUT', 'OpenCode 响应超时', '重试'],
        ['OPENCODE_EXECUTOR_REPAIR_REQUIRED', 'OpenCode 已更新', '修复连接'],
        ['SESSION_EXECUTOR_BINDING_CONFLICT', '执行器与会话记录不一致', '重新读取'],
        ['SESSION_SETTINGS_OFFLINE', '执行器连接暂不可用', '重新读取'],
      ].find(([code]) => detail.includes(code));
      const repair = issue?.[0] === 'OPENCODE_EXECUTOR_REPAIR_REQUIRED' && Boolean(props.onRepair);
      const setup = (issue?.[0].startsWith('WORKBUDDY_') || issue?.[0].startsWith('ANTIGRAVITY_')) && Boolean(props.onSetUpExecutor);
      setFailure({ key, message: issue?.[1] ?? '暂时无法读取模型', action: setup ? '管理执行器'
        : repair ? '修复连接' : issue?.[0] === 'OPENCODE_EXECUTOR_REPAIR_REQUIRED' ? '重新检测'
        : issue?.[2] === '管理执行器' ? '重试' : issue?.[2] ?? '重试', repair, setup });
    } finally {
      if (request.current === version) inFlight.current = false;
    }
  }

  async function recoverCatalog() {
    if (modelIssue?.setup && props.onSetUpExecutor) {
      close();
      props.onSetUpExecutor();
      return;
    }
    if (!modelIssue?.repair || !props.onRepair) return readOptions(true);
    try {
      await props.onRepair();
    } catch (error) {
      const { detail } = managedError(error);
      setFailure({ ...modelIssue, message: detail.includes('SESSION_DELIVERY_RECONCILE_REQUIRED')
        ? '请先核对上一轮投递' : '无法恢复此 OpenCode 会话' });
    }
  }

  function close() {
    if (disclosure.current) disclosure.current.open = false;
    trigger.current?.focus({ preventScroll: true });
  }

  async function selectService(serviceId?: string, modelId?: string) {
    if (!props.onSelectService || serviceWrite.current) return false;
    serviceWrite.current = true;
    setChoosingService({ model: modelId });
    try {
      return await props.onSelectService(serviceId, modelId);
    } finally {
      serviceWrite.current = false;
      setChoosingService(undefined);
    }
  }

  async function choose(id: string) {
    if (props.disabled || locked || serviceWrite.current) return;
    if (selectedRoute && !await selectService()) return;
    if (id !== (currentId ?? '') || (!draft && props.pendingModelId)) {
      // An older background read must not undo the model selected here.
      request.current += 1;
      inFlight.current = false;
      void props.onSelect(id);
    }
    close();
  }

  async function chooseService(serviceId?: string, modelId?: string) {
    if (await selectService(serviceId, modelId)) close();
  }

  function favorite(key: string, title: string) {
    const selected = favorites.value.includes(key);
    const label = `${selected ? '取消收藏' : '收藏'} ${title}`;
    return <button type="button" className="conversation-model-favorite" aria-label={label} title={label} aria-pressed={selected}
      onClick={() => favorites.update(values => selected ? values.filter(value => value !== key) : [key, ...values])}>
      <Star size={14} fill={selected ? 'currentColor' : 'none'} aria-hidden="true" />
    </button>;
  }

  return <details ref={disclosure} className="conversation-composer-model-menu" onToggle={event => {
    if (event.currentTarget.open) void readOptions();
    else setSearch('');
  }} onKeyDown={event => {
    if (event.nativeEvent.isComposing || !event.currentTarget.open) return;
    if (event.key !== 'Escape') {
      if (event.target instanceof HTMLInputElement && event.key !== 'ArrowDown') return;
      navigateMenu(event);
      return;
    }
    event.preventDefault();
    event.stopPropagation();
    event.currentTarget.open = false;
    trigger.current?.focus({ preventScroll: true });
  }}>
    <summary ref={trigger} className="conversation-composer-model-trigger" data-executor={props.executorChoices ? executor : undefined}
      aria-label={props.executorChoices ? '选择执行器和模型' : '选择对话模型'} aria-disabled={props.disabled && !props.executorChoices}
      aria-busy={props.executorBusy || undefined}
      title={selectedRoute ? [label, selectedService?.name ?? selectedRoute.service_id, serviceStatus].filter(Boolean).join(' · ')
        : displayId ? label : draft ? '模型 · 执行器默认' : model?.model || '选择对话模型'}
      aria-description={[props.executorChoices ? managedProviderNames[executor] : '', serviceStatus].filter(Boolean).join(' · ') || undefined}
      onClick={event => { if (props.disabled && !props.executorChoices) event.preventDefault(); }}>
      {props.executorBusy ? <BusyIndicator size={14} /> : props.executorChoices ? <ExecutorLogo provider={executor} />
        : <Cpu size={14} aria-hidden="true" className="conversation-model-compact-icon" />}
      <span>{label}</span>
      {selectedRoute && !service?.selection_available ? <CircleAlert size={13} aria-hidden="true" />
        : service?.pending ? <Clock size={13} aria-hidden="true" />
        : <ChevronDown size={12} aria-hidden="true" />}
    </summary>
    <div className="conversation-composer-model-options" role="group" aria-label="对话模型">
      {options.length > 0 || Boolean(service?.groups.some(group => group.models.length)) ? <label className="conversation-model-search">
        <Search size={14} aria-hidden="true" />
        <input type="search" aria-label="搜索模型" placeholder="搜索模型" value={search} maxLength={200}
          onChange={event => setSearch(event.target.value)} onKeyDown={event => {
            if (event.key === 'Enter' || event.nativeEvent.isComposing) {
              event.stopPropagation();
              if (!event.nativeEvent.isComposing) event.preventDefault();
            } else if (event.key === 'ArrowDown') {
              const first = disclosure.current?.querySelector<HTMLButtonElement>('.conversation-model-row > button:not(:disabled)');
              if (first) { event.preventDefault(); event.stopPropagation(); first.focus(); }
            }
          }} />
      </label> : null}
      {props.executorChoices ? <div className="conversation-executor-options" role="group" aria-label="执行器">
        {props.executorChoices(close)}
      </div> : null}
      {draft && showNative ? <button type="button" aria-pressed={!currentId} disabled={props.disabled} onClick={() => choose('')}>
        {!currentId ? <Check size={14} aria-hidden="true" /> : <span aria-hidden="true" />}
        <span>执行器默认</span>
      </button> : null}
      {loading ? <p role="status"><BusyIndicator size={14} />读取模型…</p> : null}
      {modelIssue ? <>
          <p role="status"><CircleAlert size={14} aria-hidden="true" />{modelIssue.message}</p>
          <button type="button" disabled={props.disabled} onClick={() => void recoverCatalog()}><RotateCw size={14} aria-hidden="true" /><span>{modelIssue.action}</span></button>
        </> : null}
      {showNative && (options.length ? matchingOptions.map(option => <div className="conversation-model-row" key={option.id}><button type="button"
          aria-pressed={option.id === currentId} disabled={props.disabled || locked} title={option.label} onClick={() => choose(option.id)}>
          {option.id === currentId ? <Check size={14} aria-hidden="true" /> : <span aria-hidden="true" />}
          <span>{option.label}</span>
        </button>{favorite(favoriteId(option.id), option.label)}</div>)
        : !loading && !modelIssue ? <p>{model ? `当前模型 · ${model.model}` : '执行器未提供可选模型'}</p> : null)}
      {!loading && !modelIssue && locked ? <p>当前轮次结束后可切换模型</p> : null}
      {efforts.length > 0 && props.reasoning ? <label className="conversation-model-effort"
        title={props.reasoning.projectDefault ? '记为这个项目的默认值' : undefined}>
        <span>推理强度</span>
        <select aria-label="推理强度" value={props.reasoning.value} disabled={props.disabled} onChange={event => props.reasoning?.onChange(event.target.value)}>
          <option value="">{props.reasoning.inherit ? `项目默认 · ${effortLabels[props.reasoning.inherit]}` : '默认'}</option>
          {isReasoningEffort(props.reasoning.value) && !efforts.includes(props.reasoning.value)
            ? <option value={props.reasoning.value} disabled>{effortLabels[props.reasoning.value]} · 当前不可用</option> : null}
          {efforts.map(effort => <option key={effort} value={effort}>{effortLabels[effort]}</option>)}
        </select>
      </label> : null}
      {service && props.onOpenServices ? <>
        {serviceStatus ? <p role="status">{selectedService?.name || selectedRoute?.service_id} {serviceStatus}</p> : null}
        {selectedRoute && (props.nativeCatalog !== false || draft) ? <button type="button" onClick={() => void chooseService()} disabled={props.disabled}>
          <Cpu size={14} aria-hidden="true" /><span>使用执行器模型</span>
        </button> : null}
        {matchingServices.map(group => <div key={group.id} className="conversation-service-model-group" role="group" aria-label={group.name}>
          <div title={group.name}>{group.name}</div>
          {!(group.compatible ?? group.codex_compatible) ? <p>{executor === 'acp.workbuddy'
            ? '需要 OpenAI Chat Completions 接口' : '需要 OpenAI 兼容接口'}</p> : null}
          {group.models.map(model => {
            const chosen = selectedRoute?.service_id === group.id && selectedRoute.model_id === model;
            return <div className="conversation-model-row" key={model}><button type="button" aria-pressed={chosen} title={model}
              disabled={props.disabled || !service.supported || !(group.compatible ?? group.codex_compatible)}
              onClick={() => void chooseService(group.id, model)}>
              {chosen ? <Check size={14} aria-hidden="true" /> : <span aria-hidden="true" />}
              <span>{model}</span>
            </button>{favorite(favoriteId(model, group.id), `${group.name} · ${model}`)}</div>;
          })}
        </div>)}
        <button type="button" onClick={() => { close(); props.onOpenServices?.(true); }}>
          <Plus size={14} aria-hidden="true" /><span>添加服务</span>
        </button>
        <button type="button" onClick={() => { close(); props.onOpenServices?.(false); }}>
          <Settings2 size={14} aria-hidden="true" /><span>管理服务</span>
        </button>
      </> : null}
      {query && !matchingOptions.length && !matchingServices.some(group => group.models.length) && !loading ? <p role="status">没有匹配的模型</p> : null}
      {favorites.error ? <p role="status">{favorites.error}</p> : null}
    </div>
  </details>;
}
