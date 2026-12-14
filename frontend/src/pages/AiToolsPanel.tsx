import { useEffect, useMemo, useState } from 'react';
import { Activity, Check, CircleAlert, CircleCheck, CircleDashed, Code2, Copy, FolderOpen, Github, MonitorDot, PlugZap, RefreshCw, Settings2, ShieldCheck, Unplug } from 'lucide-react';
import { Pill } from '../components/Common';
import { BusyIndicator } from '../components/BusyIndicator';
import { useConfirm } from '../components/ConfirmDialog';
import { acpPresets, acpProfileStatus, presetCommand, presetVersion, splitCommandLine, type AcpPreset } from './acpProfileView';
import { buildToolConnections, isBindingStoreUnavailable, modelReadinessLabel, modelSourceLabel, type ToolConnection } from './aiToolConnections';
import { primaryRouteServiceId, serviceSupportsCapability } from './aiServiceCapabilities';
import { agentApi } from '../services/agentApi';
import { AIClientSourceControls, configuredSourceLabel } from './AIClientSourceControls';
import { GatewayLegacyCompatibility } from './GatewayLegacyCompatibility';
import { updateAIClient } from './aiClientSync';
import type {
  AIProviderImportStatus,
  AcpRuntimeProfileInput,
  AcpRuntimeProfileSnapshot,
  AIServiceListResult,
  CustomAIService,
  DashboardIdentityStatus,
  InferenceGatewayStatus,
  GatewayProfile,
  ManagedAIServiceSummary,
  McpConnectionTestResult,
  McpTargetDescriptor,
} from '../services/agentApi';

type AiToolsPanelProps = {
  initialExpandedTool?: string;
  targets: McpTargetDescriptor[];
  aiServices: AIServiceListResult | null;
  acpProfiles: AcpRuntimeProfileSnapshot | null;
  gatewayStatus: InferenceGatewayStatus | null;
  gatewayProfiles: GatewayProfile[];
  busyAction: string | null;
  testResult: McpConnectionTestResult | null;
  dashboardEnabled: boolean;
  identity: DashboardIdentityStatus | null;
  onRefresh: () => void;
  onApplyTarget: (targetId: string, resetInvalid?: boolean) => void;
  onApplyAll: () => void;
  onRemoveAll: () => void;
  onRemoveTarget: (targetId: string) => void;
  onOpenDirectory: (path: string) => void;
  onTest: () => void;
  onOpenAccount: () => void;
  onImportAIClient: (target: string, service?: string, replace?: boolean) => Promise<void>;
  onRemoveAIClient: (target: string) => Promise<void>;
  /** 没有可用来源时，「模型」接线要给一条去「模型来源」的路，而不是只留一个禁用按钮。 */
  onOpenModelSources: () => void;
  onSetBindingMode: (target: string, mode: 'gateway' | 'direct', service?: string, profileId?: string, allowDirectRisk?: boolean) => Promise<void>;
  gatewayBusy: boolean;
  onRestartGateway: () => void;
  onStopGateway: () => void;
  onSetGatewayPort: (port: number) => Promise<void>;
  onSaveAcpProfile: (input: AcpRuntimeProfileInput) => Promise<void>;
  onSetAcpProfileEnabled: (providerId: string, enabled: boolean) => Promise<void>;
  onRemoveAcpProfile: (providerId: string) => Promise<void>;
};

const SYNC_REASON_LABELS: Record<string, string> = {
  binding_metadata_missing: '注册记录缺少同步版本',
  source_changed: 'AI 服务已变化',
  gateway_profile_changed: '聚合入口模型或协议已变化',
  gateway_endpoint_changed: '本机网关地址已变化',
  gateway_profile_unavailable: '聚合入口不存在或已停用',
  gateway_models_unavailable: '当前协议没有可用模型',
  client_config_missing: '客户端配置已丢失',
  client_fields_modified: '客户端配置被外部修改',
  client_managed_segment_removed: '客户端配置里的 HiMind 段落已被删除',
  client_config_unparseable: '客户端配置无法解析',
};

function syncReasonText(status?: AIProviderImportStatus | null) {
  const reasons = (status?.sync_reason_codes ?? []).map((code) => SYNC_REASON_LABELS[code] ?? code);
  return reasons.length ? reasons.join('、') : status?.last_error || '客户端配置与当前来源不一致';
}

/**
 * 漂移（`conflict`）与普通待更新不同：同步会覆盖别人写进去的内容，
 * 因此需要用户显式确认，而不是点一下就直接写。
 */
function isDrifted(status?: AIProviderImportStatus | null) {
  return status?.sync_state === 'conflict';
}

type Filter = 'all' | 'attention' | 'idle' | 'ready' | 'unverified';

/**
 * 工具多到这个数才值得在列表头上摆一行筛选按钮。少于它时计数留在概览卡里，
 * 两边用同一个阈值，同一组数字才不会在同一屏里出现两遍。
 */
const FILTER_ROW_MIN_TOOLS = 4;

export function AiToolsPanel({
  initialExpandedTool,
  targets,
  aiServices,
  acpProfiles,
  gatewayStatus,
  gatewayProfiles,
  busyAction,
  testResult,
  dashboardEnabled,
  identity,
  onRefresh,
  onApplyTarget,
  onApplyAll,
  onRemoveAll,
  onRemoveTarget,
  onOpenDirectory,
  onTest,
  onOpenAccount,
  onImportAIClient,
  onRemoveAIClient,
  onOpenModelSources,
  onSetBindingMode,
  gatewayBusy,
  onRestartGateway,
  onStopGateway,
  onSetGatewayPort,
  onSaveAcpProfile,
  onSetAcpProfileEnabled,
  onRemoveAcpProfile,
}: AiToolsPanelProps) {
  const confirm = useConfirm();
  const [filter, setFilter] = useState<Filter>('all');
  const [expanded, setExpanded] = useState<string | null>(initialExpandedTool ?? null);
  const [copied, setCopied] = useState<string | null>(null);
  const [rowBusy, setRowBusy] = useState<string | null>(null);
  const [sourceDraft, setSourceDraft] = useState<Record<string, string>>({});
  const [syncAllBusy, setSyncAllBusy] = useState(false);
  const [syncNotice, setSyncNotice] = useState('');

  const clients = aiServices?.clients?.targets ?? [];
  const customServices = (aiServices?.custom?.services ?? []).filter((service) => serviceSupportsCapability(service, 'chat'));
  const managed: ManagedAIServiceSummary = aiServices?.managed ?? { available: false };
  // 对话主选就是对话路由的第一项（ADR 0023），不再读过渡期投影键。
  const activeServiceId = primaryRouteServiceId(aiServices?.custom?.capability_routes, 'chat');
  const managedLabel = managed.available ? '工作台 AI 服务' : '工作台 AI 服务（未就绪）';
  const gatewayClients = gatewayStatus?.gateway_clients ?? [];
  const gatewayClientSet = new Set(gatewayClients.map((entry) => entry.client));
  const gatewayProfileByClient = new Map(gatewayClients.map((entry) => [entry.client, entry]));
  const clientStatusByTarget = new Map(clients.map((entry) => [entry.target, entry]));
  const pendingClientSync = [...clientStatusByTarget.values()].filter((entry) => entry.state === 'imported' && ['needs_update', 'blocked', 'failed', 'conflict'].includes(entry.sync_state ?? ''));
  const snapshotTime = useMemo(() => new Date().toISOString(), [targets, aiServices, acpProfiles]);

  const connections = useMemo(
    () => buildToolConnections({ targets, clients, acp: acpProfiles }),
    [targets, clients, acpProfiles],
  );

  // 一条可用来源都没有时，页面上所有「模型」接线都会落空：这件事要在列表之前说明。
  const hasAnySource = managed.available || customServices.length > 0;
  const detected = connections.filter((item) => item.detected);
  const attention = detected.filter((item) => item.state === 'attention');
  const ready = detected.filter((item) => item.state === 'ready');
  const unverified = detected.filter((item) => item.state === 'unverified');
  const idle = detected.filter((item) => item.state === 'idle');
  const compactStats = [
    { label: '已就绪', count: ready.length, warning: false },
    { label: '待验证', count: unverified.length, warning: false },
    { label: '待处理', count: attention.length, warning: true },
    { label: '未接入', count: idle.length, warning: false },
  ].filter(item => item.count > 0);
  const undetected = connections.filter((item) => !item.detected);
  const actionable = connections.filter((item) => item.mcp && item.mcp.detected && item.mcp.state !== 'configured' && item.mcp.supports_auto_configure);

  const showFilterRow = detected.length >= FILTER_ROW_MIN_TOOLS;
  const activeFilter = showFilterRow ? filter : 'all';
  const visible = activeFilter === 'attention' ? attention : activeFilter === 'ready' ? ready : activeFilter === 'unverified' ? unverified : activeFilter === 'idle' ? idle : detected;

  const headline = !detected.length ? '尚未发现本机工具' : `${ready.length} 个工具可运行 · ${unverified.length} 个待验证 · ${attention.length} 个需行动`;
  const headlineDescription = !detected.length ? '安装工具后重新检查，或在下方添加自定义执行器。'
    : attention.length ? '查看下方工具的待处理事项。'
    : unverified.length ? '有些连接已经配置，但还没有客户端加载或运行验证。'
    : idle.length ? `${idle.length} 个工具尚未接入。` : '已发现的工具均已就绪。';

  const bindingStoreUnavailable = aiServices?.clients.binding_store_state === 'unreadable'
    || gatewayStatus?.bindings_available === false;
  const gatewayPortEditable = !bindingStoreUnavailable && gatewayClients.length === 0;
  const [portDraft, setPortDraft] = useState('');
  useEffect(() => {
    setPortDraft(gatewayStatus ? String(gatewayStatus.preferred_port) : '');
  }, [gatewayStatus]);
  const parsedPort = Number(portDraft);
  const portValid = portDraft.trim() !== '' && Number.isInteger(parsedPort) && parsedPort >= 1 && parsedPort <= 65535;
  const portChanged = portValid && parsedPort !== gatewayStatus?.preferred_port;

  function toggle(key: string) {
    setExpanded((current) => (current === key ? null : key));
  }

  async function copyConfiguration(target: McpTargetDescriptor) {
    const content = target.config_preview || target.manual_snippet;
    if (!content) return;
    await navigator.clipboard.writeText(content);
    setCopied(target.id);
    window.setTimeout(() => setCopied((current) => (current === target.id ? null : current)), 1800);
  }

  async function runRow(key: string, action: () => Promise<void>) {
    setRowBusy(key);
    try {
      await action();
    } finally {
      setRowBusy(null);
    }
  }

  async function syncOneClient(target: string) {
    setSyncNotice('');
    try {
      await runRow(target, async () => {
        const outcome = await updateAIClient(target, confirm);
        if (!outcome) return;
        if (outcome.blocked) {
          setSyncNotice(outcome.message);
          return;
        }
        const { result } = outcome;
        setSyncNotice(result.restart_required
          ? `${target} 已更新，请重启客户端后生效`
          : `${target} 已更新`);
        onRefresh();
      });
    } catch (error) {
      setSyncNotice(`${target} 更新失败：${String(error)}`);
    }
  }

  async function syncAllClients() {
    setSyncAllBusy(true);
    setSyncNotice('');
    try {
      const result = await agentApi.syncAIClients();
      setSyncNotice(result.ok
        ? `已更新 ${result.synced.length} 个客户端`
        : `已更新 ${result.synced.length} 个客户端，${result.failed.length} 个失败`);
      onRefresh();
    } finally {
      setSyncAllBusy(false);
    }
  }

  const defaultSource = activeServiceId ? `custom:${activeServiceId}` : 'managed';

  return (
    <div className="ai-tools-view">
      {bindingStoreUnavailable ? <div className="ai-client-sync-banner" role="alert">
        <div><strong>绑定记录不可用，已暂停来源变更</strong><span>{aiServices?.clients.binding_store_error || gatewayStatus?.binding_store_error}</span></div>
        <button type="button" className="btn ai-service-tool-btn" onClick={onRefresh}><RefreshCw size={12} />重新检查</button>
      </div> : aiServices?.clients.binding_store_state === 'recovered' ? <div className="ai-client-sync-banner" role="status"><span>绑定记录已从有效备份恢复，请核对工具的分发状态。</span></div> : null}
      <section className={`ai-overview ${attention.length ? 'attention' : ready.length ? 'ready' : 'empty'}`}>
        <div className="ai-overview-main">
          <div className="ai-overview-icon">{attention.length ? <CircleAlert size={20} /> : ready.length ? <ShieldCheck size={20} /> : <MonitorDot size={20} />}</div>
          <div className="ai-overview-copy">
            <span className="ai-overview-eyebrow">工具接入</span>
            <strong>{headline}</strong>
            <span>{headlineDescription} <time dateTime={snapshotTime} title={new Date(snapshotTime).toLocaleString()}>检查于 {new Date(snapshotTime).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })}</time></span>
          </div>
        </div>
        {/* 计数只出现一次：工具多到摆得下筛选按钮时交给按钮，概览卡不再重复一遍。 */}
        {detected.length > 0 && detected.length < FILTER_ROW_MIN_TOOLS ? (
          <div className="ai-overview-stats" aria-label="工具接入统计">
            {compactStats.map(item => <div key={item.label}><span>{item.label}</span><strong className={item.warning ? 'warning-text' : ''}>{item.count}</strong></div>)}
          </div>
        ) : null}
        <div className="ai-overview-actions">
          {actionable.length ? <button className="btn btn-primary" disabled={Boolean(busyAction)} onClick={onApplyAll}>
            <PlugZap size={15} />{busyAction === 'apply-all' ? '接入中' : '接入全部'}
          </button> : <button type="button" className="btn btn-primary" disabled={Boolean(busyAction)} onClick={onRefresh}><RefreshCw size={15} />重新发现工具</button>}
          <button className="btn btn-quiet" disabled={Boolean(busyAction)} onClick={onTest}>{busyAction === 'test' ? <BusyIndicator size={13} /> : <Activity size={15} />}{busyAction === 'test' ? '检查中' : '检查连接'}</button>
        </div>
      </section>

      {testResult ? (
        <div className={`mcp-test-result ${testResult.ok ? 'success' : 'error'}`} role="status">
          <div className="mcp-test-icon">{testResult.ok ? <CircleCheck size={17} /> : <CircleAlert size={17} />}</div>
          <div className="mcp-test-copy">
            <strong>{testResult.ok ? '本机连接正常' : '本机连接异常'}</strong>
            <span>{testResult.ok ? `已发现 ${testResult.capability_count} 项功能` : '请检查应用状态后重试'}</span>
          </div>
        </div>
      ) : null}

      {dashboardEnabled && !identity?.authorized ? <div className="blocker account-blocker"><CircleAlert size={18} /><div><strong>工作台账号未连接</strong><span>不影响本机工具接入；需要工作台数据时再连接账号。</span></div><button className="btn" onClick={onOpenAccount}>连接账号</button></div> : null}

      {!hasAnySource ? <div className="ai-optional-source"><PlugZap size={16} aria-hidden="true" /><div><strong>由 Agent 提供模型（可选）</strong><span>原生账号可直接使用；统一分发模型时再添加服务。</span></div><button className="btn" onClick={onOpenModelSources}>新增 AI 服务</button></div> : null}

      <details className={`ai-advanced ai-gateway-advanced${gatewayStatus?.running ? ' is-running' : ''}`}>
        <summary>
          <div className="ai-gateway-advanced-dot"><span className={`status-dot ${gatewayStatus?.running ? 'success' : ''}`} aria-hidden="true" /></div>
          <span>
            <strong>本机推理网关</strong>
            <small>{bindingStoreUnavailable ? '绑定记录不可用，工具数量未知' : gatewayStatus?.running ? `运行中 · ${gatewayStatus.url} · ${gatewayClients.length} 个工具经此转发` : gatewayStatus?.last_error || '未启动'}</small>
          </span>
        </summary>
        <div className="ai-gateway-advanced-body">
          <label className="ai-gateway-port" title={gatewayPortEditable ? '端口是写进各 AI 工具配置的地址，改动会重启本机推理网关' : '有工具走网关时不能改端口：请先把这些工具切回直连'}>
            <span>端口</span>
            <input type="number" min={1} max={65535} inputMode="numeric" value={portDraft} disabled={gatewayBusy || !gatewayPortEditable} onChange={(event) => setPortDraft(event.target.value)} />
          </label>
          <button type="button" className="btn ai-service-tool-btn" disabled={gatewayBusy || !gatewayPortEditable || !portChanged} onClick={() => void onSetGatewayPort(parsedPort)}>应用端口</button>
          {gatewayPortEditable ? null : <span className="ai-gateway-port-note">{bindingStoreUnavailable ? '绑定状态未知，端口已锁定' : '有工具走网关，端口已锁定'}</span>}
          <button type="button" className="btn ai-service-tool-btn" disabled={gatewayBusy} aria-busy={gatewayBusy} onClick={onRestartGateway}>{gatewayBusy ? <BusyIndicator size={11} /> : null}重启</button>
          <button type="button" className="btn ai-service-tool-btn" disabled={gatewayBusy || bindingStoreUnavailable || !gatewayStatus?.running} onClick={onStopGateway}>停用</button>
        </div>
        <GatewayLegacyCompatibility status={gatewayStatus?.legacy_compatibility} disabled={gatewayBusy} onRefresh={onRefresh} />
      </details>

      <section className="ai-client-section">
        <div className="ai-section-heading">
          <div><h3>工具</h3><span>展开任一工具，管理它的接入、模型与执行接线。</span></div>
          {showFilterRow ? (
            <div className="ai-binding-filter" role="group" aria-label="筛选工具">
              <button type="button" aria-pressed={filter === 'all'} onClick={() => setFilter('all')}>全部 <span>{detected.length}</span></button>
              <button type="button" aria-pressed={filter === 'attention'} onClick={() => setFilter('attention')}>待处理 <span>{attention.length}</span></button>
              <button type="button" aria-pressed={filter === 'idle'} onClick={() => setFilter('idle')}>未接入 <span>{idle.length}</span></button>
              <button type="button" aria-pressed={filter === 'unverified'} onClick={() => setFilter('unverified')}>待验证 <span>{unverified.length}</span></button>
              <button type="button" aria-pressed={filter === 'ready'} onClick={() => setFilter('ready')}>已就绪 <span>{ready.length}</span></button>
            </div>
          ) : null}
        </div>

        {pendingClientSync.length ? (
          <div className="ai-client-sync-banner" role="status">
            <div>
              <strong>{pendingClientSync.length} 个已注册工具待更新</strong>
              <span>{syncNotice || pendingClientSync.map((entry) => `${entry.target}：${syncReasonText(entry)}`).join('；')}</span>
            </div>
            {/* 有漂移项时批量同步会跳过它们（覆盖外部改动必须逐个确认），
                这里如实说明，而不是让用户以为「更新全部」已经把它们修好了。 */}
            <button type="button" className="btn btn-primary" disabled={syncAllBusy || Boolean(rowBusy)} title={pendingClientSync.some((entry) => entry.sync_state === 'conflict') ? '被外部修改的客户端会跳过，需逐个确认后更新' : undefined} onClick={() => void syncAllClients()}>
              {syncAllBusy ? <BusyIndicator size={12} /> : <RefreshCw size={14} />}{syncAllBusy ? '更新中' : '更新全部'}
            </button>
          </div>
        ) : syncNotice ? <div className="ai-client-sync-banner" role="status"><span>{syncNotice}</span></div> : null}

        <div className="ai-client-list">
          {visible.map((item) => (
            <ToolRow
              key={item.key}
              item={item}
              expanded={expanded === item.key}
              copied={copied}
              rowBusy={rowBusy === item.key || busyAction === `target:${item.key}` || busyAction === `remove:${item.key}`}
              busyAction={busyAction}
              customServices={customServices}
              managed={managed}
              managedLabel={managedLabel}
              gatewayClientSet={gatewayClientSet}
              gatewayProfile={gatewayProfileByClient.get(item.key)}
              clientStatus={clientStatusByTarget.get(item.key)}
              onSyncClient={() => syncOneClient(item.key)}
              onSourceChanged={onRefresh}
              gatewayProfiles={gatewayProfiles}
              defaultSource={defaultSource}
              sourceDraft={sourceDraft[item.key] ?? defaultSource}
              acpProfiles={acpProfiles}
              onToggle={() => toggle(item.key)}
              onApplyTarget={onApplyTarget}
              onRemoveTarget={onRemoveTarget}
              onCopyTarget={copyConfiguration}
              onOpenDirectory={onOpenDirectory}
              onImportAIClient={onImportAIClient}
              onRemoveAIClient={onRemoveAIClient}
              onOpenModelSources={onOpenModelSources}
              onSetBindingMode={onSetBindingMode}
              onSourceDraft={(value) => setSourceDraft((current) => ({ ...current, [item.key]: value }))}
              onSaveAcpProfile={onSaveAcpProfile}
              onSetAcpProfileEnabled={onSetAcpProfileEnabled}
              onRemoveAcpProfile={onRemoveAcpProfile}
              onRunRow={runRow}
              confirm={confirm}
              gatewayBusy={gatewayBusy}
            />
          ))}
          {!visible.length ? (
            <div className="ai-empty-row"><span className="ai-empty-icon">{activeFilter === 'unverified' ? <CircleDashed size={14} /> : <CircleCheck size={14} />}</span><span>{activeFilter === 'attention' ? '没有待处理的工具' : activeFilter === 'idle' ? '没有未接入的工具' : activeFilter === 'unverified' ? '没有待验证的工具' : activeFilter === 'ready' ? '还没有已就绪的工具' : '还没有检测到本机工具'}</span></div>
          ) : null}
        </div>
      </section>

      {undetected.length ? (
        <details className="ai-unavailable">
          <summary>
            <div><CircleDashed size={16} /><span><strong>未检测到的工具</strong><small>未安装或未被识别，不影响其他工具</small></span></div>
            <Pill kind="neutral">{undetected.length}</Pill>
          </summary>
          <ul className="ai-service-supported-list">
            {undetected.map((item) => (
              <li className="undetected" key={item.key}>
                <span>{item.name}</span>
                <span>{item.mcp?.detection_message || '未检测到本机安装'}</span>
              </li>
            ))}
          </ul>
        </details>
      ) : null}

      {targets.length ? (
        <details className="ai-advanced">
          <summary><Settings2 size={16} /><span><strong>连接诊断</strong><small>查看配置位置、格式和手动配置片段</small></span></summary>
          <div className="ai-diagnostic-list">
            {targets.map((target) => {
              const state = mcpState(target);
              return <div className="ai-diagnostic-item" key={target.id}>
                <div className="ai-diagnostic-heading"><strong>{target.name}</strong><Pill kind={state.kind}>{state.label}</Pill></div>
                <div className="ai-diagnostic-path"><span>配置文件</span><code title={target.config_path}>{target.config_path || '由当前会话管理'}</code></div>
                <div className="ai-diagnostic-path"><span>配置格式</span><code>{target.config_format || '--'}</code></div>
                {target.error ? <div className="ai-diagnostic-error">{target.error}</div> : null}
                {(target.config_preview || target.manual_snippet) ? <details className="ai-config-preview">
                  <summary>查看配置片段</summary>
                  <div className="ai-code-wrap"><pre>{target.config_preview || target.manual_snippet}</pre><button className="btn btn-icon" title="复制配置" aria-label={`复制 ${target.name} 配置`} onClick={() => void copyConfiguration(target)}>{copied === target.id ? <Check size={14} /> : <Copy size={14} />}</button></div>
                </details> : null}
                {target.config_directory ? <div className="ai-diagnostic-actions"><button className="btn btn-icon" title="打开配置目录" aria-label={`打开 ${target.name} 配置目录`} onClick={() => onOpenDirectory(target.config_directory)}><FolderOpen size={15} /></button></div> : null}
              </div>;
            })}
          </div>
        </details>
      ) : null}

      {targets.some((target) => target.state === 'configured') ? (
        <details className="ai-advanced ai-danger-advanced">
          <summary><Unplug size={16} /><span><strong>断开全部接入</strong><small>移除所有 AI 工具里的 HiMind MCP 注册</small></span></summary>
          <div className="ai-gateway-advanced-body">
            <button type="button" className="btn btn-danger-quiet ai-service-tool-btn" disabled={Boolean(busyAction)} onClick={() => { void confirm({ title: '断开全部 MCP 接入？', description: '会移除所有 AI 工具里的 HiMind MCP 注册。', confirmText: '全部断开' }).then((accepted) => { if (accepted) onRemoveAll(); }); }}><Unplug size={15} />全部断开</button>
            <span className="ai-danger-note">只移除 HiMind 写入的注册，各工具自己的配置保留。</span>
          </div>
        </details>
      ) : null}
    </div>
  );
}

function mcpState(target: McpTargetDescriptor): { label: string; kind: 'success' | 'warn' | 'danger' | 'neutral' } {
  if (target.id === 'himind-ai') return { label: '已就绪', kind: 'success' };
  if (target.state === 'configured') return { label: '已接入', kind: 'success' };
  if (target.state === 'needs_repair') return { label: '需更新', kind: 'warn' };
  if (target.state === 'invalid_config') return { label: '配置异常', kind: 'danger' };
  if (!target.detected) return { label: '未安装', kind: 'neutral' };
  return { label: target.supports_auto_configure ? '可接入' : '需手动', kind: 'neutral' };
}

/**
 * 主按钮用动词，不要拿状态当按钮文案：状态（可接入 / 需更新 / 配置异常）是「现在怎样」，
 * 按钮要说「点下去会做什么」。两者分开，用户才不会对着一个写着「配置异常」的按钮发懵。
 */
function mcpActionLabel(target: McpTargetDescriptor): string {
  if (target.state === 'invalid_config') return '修复';
  if (target.state === 'needs_repair') return '更新';
  return '接入';
}

function toolSummary(item: ToolConnection, services: CustomAIService[], managed: ManagedAIServiceSummary, gatewayClientSet: Set<string>): string {
  if (item.builtin) return '会话自动加载本机插件和技能';
  const parts: string[] = [];
  if (item.mcp) {
    parts.push(item.mcp.state === 'configured' && !item.mcp.restart_required
      ? 'MCP 已配置 · 运行状态未验证' : `接入 ${mcpState(item.mcp).label}`);
    if (item.mcp.restart_required) parts.push('重启客户端后生效');
  }
  if (item.model?.source) {
    parts.push(configuredSourceLabel(item.model));
  } else if (item.model && item.model.state === 'imported') {
    const mode = gatewayClientSet.has(item.key) ? '经网关' : '直连';
    parts.push(`模型 ${mode} ${modelSourceLabel(item.model.service, services, managed)}`);
  } else if (item.model && item.model.client_detected) {
    parts.push('模型 未分发');
  }
  const modelReadiness = modelReadinessLabel(item.model);
  if (modelReadiness) parts.push(modelReadiness);
  if (item.exec) parts.push(!item.exec.enabled ? '执行 已停用' : item.execStatus === 'ready' ? '执行 已验证' : '执行 已接入 · 运行状态未验证');
  else if (item.capabilities.exec) parts.push('执行 未接入');
  return parts.join(' · ') || '未检测到';
}

function ToolIcon({ item }: { item: ToolConnection }) {
  if (item.builtin) return <PlugZap size={18} />;
  if (item.key.includes('github')) return <Github size={18} />;
  if (item.key === 'codex' || item.key === 'claude-code' || item.key === 'opencode') return <Code2 size={18} />;
  if (item.key === 'vscode' || item.key === 'cursor' || item.key.startsWith('vscode')) return <MonitorDot size={18} />;
  return <PlugZap size={18} />;
}

function toolIconClass(item: ToolConnection) {
  if (item.builtin) return 'himind-ai';
  if (item.key.includes('github')) return 'github';
  if (item.key === 'codex' || item.key === 'claude-code' || item.key === 'opencode') return 'code';
  if (item.key === 'vscode' || item.key === 'cursor' || item.key.startsWith('vscode')) return 'editor';
  return 'target';
}

function ToolRow(props: {
  item: ToolConnection;
  expanded: boolean;
  copied: string | null;
  rowBusy: boolean;
  busyAction: string | null;
  customServices: CustomAIService[];
  managed: ManagedAIServiceSummary;
  managedLabel: string;
  gatewayClientSet: Set<string>;
  gatewayProfile?: NonNullable<InferenceGatewayStatus['gateway_clients']>[number];
  clientStatus?: AIProviderImportStatus;
  onSyncClient: () => void;
  onSourceChanged: () => void;
  gatewayProfiles: GatewayProfile[];
  defaultSource: string;
  sourceDraft: string;
  acpProfiles: AcpRuntimeProfileSnapshot | null;
  onToggle: () => void;
  onApplyTarget: (targetId: string, resetInvalid?: boolean) => void;
  onRemoveTarget: (targetId: string) => void;
  onCopyTarget: (target: McpTargetDescriptor) => void;
  onOpenDirectory: (path: string) => void;
  onImportAIClient: (target: string, service?: string, replace?: boolean) => Promise<void>;
  onRemoveAIClient: (target: string) => Promise<void>;
  onOpenModelSources: () => void;
  onSetBindingMode: (target: string, mode: 'gateway' | 'direct', service?: string, profileId?: string, allowDirectRisk?: boolean) => Promise<void>;
  onSourceDraft: (value: string) => void;
  onSaveAcpProfile: (input: AcpRuntimeProfileInput) => Promise<void>;
  onSetAcpProfileEnabled: (providerId: string, enabled: boolean) => Promise<void>;
  onRemoveAcpProfile: (providerId: string) => Promise<void>;
  onRunRow: (key: string, action: () => Promise<void>) => Promise<void>;
  confirm: ReturnType<typeof useConfirm>;
  gatewayBusy: boolean;
}) {
  const {
    item, expanded, rowBusy, busyAction, customServices, managed, managedLabel, gatewayClientSet,
    gatewayProfile, clientStatus, onSyncClient, onSourceChanged, gatewayProfiles, defaultSource,
    sourceDraft, acpProfiles,
    onToggle, onApplyTarget, onRemoveTarget, onCopyTarget,
    onOpenDirectory, onImportAIClient, onRemoveAIClient, onOpenModelSources, onSetBindingMode, onSourceDraft,
    onSaveAcpProfile, onSetAcpProfileEnabled, onRemoveAcpProfile, onRunRow, confirm,
  } = props;

  const mcpPending = busyAction === `target:${item.key}` || busyAction === `remove:${item.key}`;
  const modelState = item.model?.state ?? '';
  const bindingUnavailable = isBindingStoreUnavailable(clientStatus ?? item.model);
  const modelImported = modelState === 'imported' && (item.model?.source?.managed ?? true);
  const gatewayMode = gatewayClientSet.has(item.key);
  const effectiveClientStatus = clientStatus ?? item.model;
  const modelStatusLabel = modelReadinessLabel(effectiveClientStatus);
  const needsSync = item.model?.state === 'imported'
    && ['needs_update', 'blocked', 'failed', 'conflict'].includes(effectiveClientStatus?.sync_state ?? '');
  const summary = toolSummary(item, customServices, managed, gatewayClientSet);
  const activeSource = gatewayProfile?.profile_id ? `profile:${gatewayProfile.profile_id}` : (item.model?.service ?? '');
  const rowState = item.state;
  const isHarness = item.key === 'deepseek-harness';
  const [registrationIssue, setRegistrationIssue] = useState('');
  const [registrationNotice, setRegistrationNotice] = useState('');

  const sourceOptions: Array<{ value: string; label: string; disabled?: boolean }> = [
    { value: 'managed', label: managedLabel, disabled: !managed.available },
    ...customServices.map((service) => ({ value: `custom:${service.id}`, label: service.display_name })),
    ...gatewayProfiles.filter(profile => profile.enabled).map((profile) => ({ value: `profile:${profile.id}`, label: `聚合 · ${profile.name}` })),
  ];
  // 一条可用来源都没有时，这一格不能只留一个禁用下拉：说清缺什么并给出下一步。
  const hasUsableSource = sourceOptions.some((option) => !option.disabled);

  async function previewHarness(action: 'import' | 'remove', service?: string) {
    setRegistrationIssue('');
    setRegistrationNotice('');
    try {
      await onRunRow(item.key, async () => {
        const plan = await agentApi.planAIClientRegistration(item.key, action, service);
        if (plan.target !== item.key || plan.action !== action || (action === 'import' && plan.service !== service)
          || !plan.revision || !/^[a-f0-9]{64}$/.test(plan.revision)) {
          throw new Error('登记预览与选定操作不一致，请重新预览。');
        }
        if (action === 'import' && !plan.client_detected) throw new Error('请先安装官方 DeepSeek Harness。');
        const replacing = action === 'import' && (plan.already_imported || Boolean(plan.current_service));
        const title = action === 'remove' ? '移除 Harness 模型来源？'
          : replacing ? '更换 Harness 模型来源？' : '登记 Harness 模型来源？';
        const accepted = await confirm({
          title,
          description: plan.detail,
          details: <>
            {plan.current_service ? <p>当前来源：{modelSourceLabel(plan.current_service, customServices, managed)}</p> : null}
            {service ? <p>选定来源：{modelSourceLabel(service, customServices, managed)}</p> : null}
            {plan.will_write.length ? <>
              <strong>{action === 'remove' ? '将移除或更新' : '将写入'}</strong>
              <ul>{plan.will_write.map(path => <li key={path}>{path}</li>)}</ul>
            </> : <p>当前没有需要更新的配置。</p>}
            {plan.will_backup.length ? <>
              <strong>将备份的现存文件</strong>
              <ul>{plan.will_backup.map(path => <li key={path}>{path}</li>)}</ul>
            </> : null}
          </>,
          confirmText: action === 'remove' ? '确认移除' : replacing ? '确认更换' : '确认登记',
          danger: false,
        });
        if (!accepted) return;
        if (action === 'remove') await agentApi.removeAIClient(item.key, plan.revision);
        else await agentApi.importAIClient(item.key, service, replacing, plan.revision);
        setRegistrationNotice(action === 'remove' ? '模型来源已移除。' : '模型来源已登记。');
        onSourceChanged();
      });
    } catch (error) {
      setRegistrationIssue(String(error).replace(/^Error:\s*/, ''));
    }
  }

  async function changeSource(next: string) {
    if (!next || next === activeSource) return;
    if (next.startsWith('profile:')) {
      await onRunRow(item.key, () => onSetBindingMode(item.key, 'gateway', undefined, next.slice('profile:'.length)));
      return;
    }
    if (gatewayMode) {
      await onRunRow(item.key, () => onSetBindingMode(item.key, 'gateway', next));
    } else if (isHarness) {
      await previewHarness('import', next);
    } else {
      await onRunRow(item.key, () => onImportAIClient(item.key, next, true));
    }
  }

  async function switchBindingMode(nextMode: 'gateway' | 'direct') {
    const directWarning = clientStatus?.direct_warning || clientStatus?.warning;
    let allowDirectRisk = false;
    if (nextMode === 'direct' && directWarning) {
      const accepted = await confirm({
        title: `改为直连 ${item.name}？`,
        description: directWarning,
        confirmText: '使用直连',
      });
      if (!accepted) return;
      allowDirectRisk = true;
    }
    await onRunRow(item.key, () => onSetBindingMode(item.key, nextMode, undefined, undefined, allowDirectRisk));
  }
  async function distributeSource() {
    if (!sourceDraft) return;
    if (sourceDraft.startsWith('profile:')) {
      await onRunRow(item.key, () => onSetBindingMode(item.key, 'gateway', undefined, sourceDraft.slice('profile:'.length)));
    } else if (isHarness) {
      await previewHarness('import', sourceDraft);
    } else {
      await onRunRow(item.key, () => onImportAIClient(item.key, sourceDraft));
    }
  }

  return (
    <article className={`ai-client-row ai-tool-row${item.builtin ? ' builtin' : ''}${rowState === 'attention' ? ' has-attention' : ''}${expanded ? ' expanded' : ''}`}>
      <div className={`ai-client-icon ${toolIconClass(item)}`}><ToolIcon item={item} /></div>
      <div className="ai-client-copy">
        <span className="ai-tool-head">
          <strong>{item.name}</strong>
          <Pill kind={item.builtin ? 'neutral' : rowState === 'attention' ? 'warn' : rowState === 'ready' ? 'success' : 'neutral'}>
            {item.builtin ? '内置' : rowState === 'attention' ? '待处理' : rowState === 'ready' ? '已就绪' : rowState === 'unverified' ? '待验证' : '未接入'}
          </Pill>
        </span>
        <span title={summary}>{summary}</span>
      </div>
      <div className="ai-client-registration-actions">
        {item.builtin ? <span className="ai-target-managed"><ShieldCheck size={13} /> 无需配置</span>
          : <button type="button" className="btn ai-service-tool-btn" aria-expanded={expanded} onClick={onToggle}>{expanded ? '收起' : '管理'}</button>}
      </div>

      {expanded && !item.builtin ? (
        <div className="ai-service-detail ai-tool-detail">
          {item.mcp ? (
            <div className="ai-tool-wire">
              <span className="ai-tool-wire-kind">接入</span>
              <span className="ai-tool-wire-state">
                <span className={`status-dot ${item.mcp.state === 'configured' ? 'success' : item.mcp.state === 'needs_repair' || item.mcp.state === 'invalid_config' ? 'warn' : ''}`} />
                {mcpState(item.mcp).label}
                {item.mcp.supports_auto_configure ? null : <span className="muted">· 需手动粘贴配置</span>}
                {item.mcp.state === 'configured' && item.mcp.restart_required ? <span className="muted">· 重启客户端后生效</span> : null}
              </span>
              <span className="ai-tool-wire-actions">
                {!item.mcp.supports_auto_configure && item.mcp.state !== 'configured' ? <>
                  <button type="button" className="btn ai-service-tool-btn" onClick={() => void onCopyTarget(item.mcp!)}><Copy size={14} />复制配置</button>
                  {item.mcp.config_directory ? <button type="button" className="btn ai-service-tool-btn" onClick={() => onOpenDirectory(item.mcp!.config_directory)}><FolderOpen size={14} />打开目录</button> : null}
                </> : item.mcp.state === 'configured' ? (
                  <button type="button" className="btn ai-service-tool-btn" disabled={mcpPending} onClick={() => onRemoveTarget(item.mcp!.id)}><Unplug size={14} />断开</button>
                ) : (
                  <button type="button" className="btn btn-primary ai-service-tool-btn" disabled={mcpPending} onClick={() => onApplyTarget(item.mcp!.id, item.mcp!.state === 'invalid_config')}><PlugZap size={14} />{mcpPending ? '处理中' : mcpActionLabel(item.mcp!)}</button>
                )}
              </span>
            </div>
          ) : null}

          {item.capabilities.model ? (
            <div className="ai-tool-wire">
              <span className="ai-tool-wire-kind">模型</span>
              <span className="ai-tool-wire-state">
                {bindingUnavailable ? <span className="warning-text" role="alert">绑定记录不可用，当前来源未知</span> : !hasUsableSource ? <>
                  <span className="status-dot" />
                  <span className="muted">还没有 Agent 模型来源</span>
                </> : modelImported ? <>
                  <span className="status-dot success" />
                  <select className="ai-service-route-select ai-tool-source-select" aria-label={`${item.name} 的模型来源`} title={sourceOptions.some((option) => option.value === (item.model?.service ?? '')) ? undefined : '当前绑定的来源没有记录，可在这里重新选择'} value={activeSource} disabled={rowBusy} onChange={(event) => void changeSource(event.target.value)}>
                    {sourceOptions.map((option) => <option key={option.value} value={option.value} disabled={option.disabled}>{option.label}</option>)}
                    {sourceOptions.some((option) => option.value === activeSource) ? null : <option value={activeSource}>未知来源</option>}
                  </select>
                  <span className="muted">· {gatewayProfile?.profile_name ? `聚合：${gatewayProfile.profile_name}（${gatewayProfile.models.length} 个模型）` : gatewayMode ? '经本机网关' : '直连'}</span>
                  {modelStatusLabel ? <span className={modelStatusLabel === '客户端加载已验证' ? 'muted' : 'warning-text'}>{modelStatusLabel}</span> : null}
                  {isDrifted(clientStatus) ? <span className="warning-text">{clientStatus?.drift_detail || '客户端配置已被外部修改'}</span> : null}
                  {clientStatus?.warning ? <span className="warning-text" role="alert">{clientStatus.warning}</span> : null}
                </> : <>
                  <span className="status-dot" />
                  <span className="muted">未由 Agent 托管</span>
                  {modelStatusLabel ? <span className="warning-text">{modelStatusLabel}</span> : null}
                  <select className="ai-service-route-select ai-tool-source-select" aria-label={`${item.name} 的模型来源`} value={sourceDraft} disabled={rowBusy} onChange={(event) => onSourceDraft(event.target.value)}>
                    {sourceOptions.map((option) => <option key={option.value} value={option.value} disabled={option.disabled}>{option.label}</option>)}
                  </select>
                </>}
              </span>
              <span className="ai-tool-wire-actions">
                {bindingUnavailable ? <span className="muted">修复绑定记录后重试</span> : !hasUsableSource ? (
                  <button type="button" className="btn btn-primary ai-service-tool-btn" onClick={onOpenModelSources}><PlugZap size={14} />新增 AI 服务</button>
                ) : modelImported ? <>
                  {needsSync ? <button type="button" className="btn btn-primary ai-service-tool-btn" disabled={rowBusy} title={syncReasonText(effectiveClientStatus)} onClick={onSyncClient}>{rowBusy ? <BusyIndicator size={11} /> : <RefreshCw size={14} />}{isDrifted(effectiveClientStatus) ? '查看差异' : effectiveClientStatus?.sync_state === 'blocked' ? '检查同步' : '更新配置'}</button> : null}
                  {item.key !== 'antigravity' ? <button type="button" className="btn ai-service-tool-btn" disabled={rowBusy} title={gatewayMode ? '切回直连：真实地址与密钥会写回工具' : '切到网关：密钥留在 Agent'} onClick={() => void switchBindingMode(gatewayMode ? 'direct' : 'gateway')}>{rowBusy ? <BusyIndicator size={11} /> : null}{gatewayMode ? '切回直连' : '切到网关'}</button> : null}
                  <button type="button" className="btn ai-service-tool-btn" disabled={rowBusy} onClick={() => {
                    if (isHarness) {
                      void previewHarness('remove');
                      return;
                    }
                    void confirm({ title: `取消分发到 ${item.name}？`, description: '移除 Agent 配置；有快照时恢复原字段，无快照时仅清理可识别字段。恢复结果可能是其他第三方服务。', confirmText: '移除 Agent 来源' }).then((accepted) => { if (accepted) void onRunRow(item.key, () => onRemoveAIClient(item.key)); });
                  }}>{rowBusy ? <BusyIndicator size={11} /> : null}移除 Agent 来源</button>
                </> : (
                  <button type="button" className="btn btn-primary ai-service-tool-btn" disabled={rowBusy || !sourceDraft || (sourceDraft === 'managed' && !managed.available)} onClick={() => void distributeSource()}>{rowBusy ? <BusyIndicator size={11} /> : null}{isHarness ? (sourceDraft.startsWith('profile:') ? '使用聚合入口' : '预览模型来源') : item.model?.source?.capabilities.registration_effect === 'additive' ? '添加模型来源' : '使用此服务'}</button>
                )}
              </span>
              {item.key === 'antigravity' ? <small className="muted" style={{ gridColumn: '1 / -1' }}>App 2.30+：分发后与同机 agy 共用网关；Google 账号功能停用。重启选模型，撤销恢复配置。</small> : null}
            </div>
          ) : null}

          {registrationIssue ? <p className="warning-text" role="alert">{registrationIssue}</p> : null}
          {registrationNotice ? <p role="status">{registrationNotice}</p> : null}
          {modelImported && !gatewayMode && clientStatus?.direct_warning ? <details><summary>直连说明</summary><p>{clientStatus.direct_warning}</p></details> : null}
          {item.model ? <AIClientSourceControls status={clientStatus ?? item.model} disabled={rowBusy} onRun={onRunRow} onChanged={onSourceChanged} /> : null}

          {item.capabilities.exec ? <ExecWire item={item} acpProfiles={acpProfiles} rowBusy={rowBusy} onRunRow={onRunRow} onSaveAcpProfile={onSaveAcpProfile} onSetAcpProfileEnabled={onSetAcpProfileEnabled} onRemoveAcpProfile={onRemoveAcpProfile} confirm={confirm} /> : null}
        </div>
      ) : null}
    </article>
  );
}

function ExecWire({ item, acpProfiles, rowBusy, onRunRow, onSaveAcpProfile, onSetAcpProfileEnabled, onRemoveAcpProfile, confirm }: {
  item: ToolConnection;
  acpProfiles: AcpRuntimeProfileSnapshot | null;
  rowBusy: boolean;
  onRunRow: (key: string, action: () => Promise<void>) => Promise<void>;
  onSaveAcpProfile: (input: AcpRuntimeProfileInput) => Promise<void>;
  onSetAcpProfileEnabled: (providerId: string, enabled: boolean) => Promise<void>;
  onRemoveAcpProfile: (providerId: string) => Promise<void>;
  confirm: ReturnType<typeof useConfirm>;
}) {
  const preset: AcpPreset | undefined = acpPresets.find((candidate) => candidate.providerId === item.key);
  const providers = acpProfiles?.providers ?? [];
  const executables = acpProfiles?.executables ?? {};

  async function connect() {
    if (!preset) return;
    const command = presetCommand(preset, executables);
    const tokens = splitCommandLine(command) ?? [];
    if (!tokens.length) return;
    await onRunRow(item.key, () => onSaveAcpProfile({
      providerId: preset.providerId,
      displayName: preset.name,
      executable: tokens[0],
      args: tokens.slice(1),
      version: presetVersion(preset, executables),
      permissionPolicy: preset.permissionPolicy,
      enabled: true,
    }));
  }

  if (item.exec) {
    const status = acpProfileStatus(item.exec, providers.find((candidate) => candidate.provider === item.exec!.provider_id));
    return (
      <div className="ai-tool-wire">
        <span className="ai-tool-wire-kind">执行</span>
        <span className="ai-tool-wire-state"><Pill kind={status.tone}>{status.label}</Pill>{status.reason ? <span className="muted">{status.reason}</span> : <span className="muted">· 工作流 AI 步骤可选用</span>}</span>
        <span className="ai-tool-wire-actions">
          <button type="button" className="btn ai-service-tool-btn" disabled={rowBusy} onClick={() => void onRunRow(item.key, () => onSetAcpProfileEnabled(item.exec!.provider_id, !item.exec!.enabled))}>{rowBusy ? <BusyIndicator size={11} /> : null}{item.exec.enabled ? '停用' : '启用'}</button>
          <button type="button" className="btn ai-service-tool-btn" disabled={rowBusy} onClick={() => { void confirm({ title: `删除运行环境「${item.name}」？`, description: '移除后，工作流不能再选它执行。', confirmText: '删除' }).then((accepted) => { if (accepted) void onRunRow(item.key, () => onRemoveAcpProfile(item.exec!.provider_id)); }); }}>删除</button>
        </span>
      </div>
    );
  }

  if (!preset) return null;
  return (
    <div className="ai-tool-wire">
      <span className="ai-tool-wire-kind">执行</span>
      <span className="ai-tool-wire-state"><span className="status-dot" /><span className="muted">未接入</span><span className="muted">· 工作流的 AI 步骤可选它执行</span></span>
      <span className="ai-tool-wire-actions">
        <button type="button" className="btn btn-primary ai-service-tool-btn" disabled={rowBusy} onClick={() => void connect()}>{rowBusy ? <BusyIndicator size={11} /> : null}接入</button>
      </span>
    </div>
  );
}
