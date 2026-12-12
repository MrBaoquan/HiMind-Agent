import { useEffect, useState, type KeyboardEvent } from 'react';
import './ServiceUi.css';
import { PageHeader } from '../components/Common';
import { AI_CONNECTIONS_DESCRIPTION, AI_CONNECTIONS_TAB_LABELS, AI_CONNECTIONS_TAB_ORDER, type AiConnectionsTab } from './aiConnectionsTabs';
import { AcpProfilesPanel } from './AcpProfilesPanel';
import { AiToolsPanel } from './AiToolsPanel';
import { AiProvidersPanel } from './AiProvidersPanel';
import { AiServiceRoutesPanel } from './AiServiceRoutesPanel';
import { GatewayProfilesPanel } from './GatewayProfilesPanel';
import { GatewayObservationsPanel } from '../components/GatewayObservationsPanel';
import type {
  AIServiceProtocol,
  AIServiceBalanceSnapshot,
  AIServiceListResult,
  AIServiceTemplateListResult,
  AcpRuntimeProfileInput,
  AcpRuntimeProfileSnapshot,
  CustomAIService,
  DashboardIdentityStatus,
  McpConnectionTestResult,
  McpTargetDescriptor,
  InferenceGatewayStatus,
  GatewayProfile,
  GatewayProfileInput,
  CapabilityRouteEntry,
} from '../services/agentApi';
import type { AIServiceCapability } from './aiServiceCapabilities';

type AiConnectionsPageProps = {
  initialTab?: AiConnectionsTab;
  onTabChange?: (tab: AiConnectionsTab) => void;
  identity: DashboardIdentityStatus | null;
  dashboardEnabled: boolean;
  targets: McpTargetDescriptor[];
  testResult: McpConnectionTestResult | null;
  busyAction: string | null;
  aiServices: AIServiceListResult | null;
  aiServicesError?: string;
  aiServiceTemplates: AIServiceTemplateListResult | null;
  gatewayStatus: InferenceGatewayStatus | null;
  gatewayProfiles: GatewayProfile[];
  onSetBindingMode: (target: string, mode: 'gateway' | 'direct', service?: string, profileId?: string, allowDirectRisk?: boolean) => Promise<void>;
  onSaveGatewayProfile: (input: GatewayProfileInput) => Promise<void>;
  onRemoveGatewayProfile: (id: string) => Promise<void>;
  gatewayBusy: boolean;
  onRestartGateway: () => void;
  onStopGateway: () => void;
  onSetGatewayPort: (port: number) => Promise<void>;
  acpProfiles: AcpRuntimeProfileSnapshot | null;
  onOpenAccount: () => void;
  onRefresh: () => void;
  onApplyTarget: (targetId: string, resetInvalid?: boolean) => void;
  onApplyAll: () => void;
  onRemoveAll: () => void;
  onRemoveTarget: (targetId: string) => void;
  onOpenDirectory: (path: string) => void;
  onTest: () => void;
  onSaveAIService: (input: {
    id: string;
    display_name: string;
    base_url: string;
    protocol: AIServiceProtocol;
    model: string;
    models: string[];
    image_model: string;
    image_adapter: string;
    image_edit_model: string;
    image_edit_adapter: string;
    video_model: string;
    video_adapter: string;
    speech_model: string;
    speech_adapter: string;
    transcribe_model: string;
    transcribe_adapter: string;
    /** 视觉理解专用模型；旧配置留空时跟随对话模型，新配置受 enabled_capabilities 限制。 */
    vision_model: string;
    media_models: Record<string, string[]>;
    enabled_capabilities: AIServiceCapability[];
    balance_profile_id: string;
    balance_access_token: string;
    balance_user_id: string;
    api_key: string;
  }) => Promise<void>;
  onSetCapabilityRoutes: (capability: AIServiceCapability, entries: CapabilityRouteEntry[]) => Promise<void>;
  onRemoveAIService: (id: string) => Promise<void>;
  onCloneAIService: (id: string) => Promise<CustomAIService>;
  onImportAIClient: (target: string, service?: string, replace?: boolean) => Promise<void>;
  onRemoveAIClient: (target: string) => Promise<void>;
  onFetchModels: (input: { base_url: string; api_key: string; protocol: AIServiceProtocol }) => Promise<string[]>;
  onFetchSavedModels: (id: string, base_url: string) => Promise<string[]>;
  onFetchBalance: (id: string) => Promise<AIServiceBalanceSnapshot>;
  onSaveAcpProfile: (input: AcpRuntimeProfileInput) => Promise<void>;
  onSetAcpProfileEnabled: (providerId: string, enabled: boolean) => Promise<void>;
  onRemoveAcpProfile: (providerId: string) => Promise<void>;
};

/**
 * AI 连接按「用户要做什么」分三个 tab，而不是按 HiMind 的内部子系统分。
 * 同一个工具只在「工具接入」里出现一次：展开即见它的接入（MCP）、模型、执行三条接线。
 * 模型「来源」单独成页只管定义与对话默认；运行环境保留原样。
 * tab id 保持稳定，外部脚本与深链依赖它（initialTab 的 mcp / services / acp 键不变）；
 * 第一个 tab 对外叫「工具接入」，避开左栏「本机工具与技能」的同词撞车。
 * 标签与页头说明放在 aiConnectionsTabs：页签、说明和对话页的指路文案共用一份，
 * 同一个入口才不会在报错里换个名字。
 */
const TAB_ORDER = AI_CONNECTIONS_TAB_ORDER;
const TAB_LABELS = AI_CONNECTIONS_TAB_LABELS;

export function AiConnectionsPage({
  initialTab = 'mcp',
  onTabChange,
  identity,
  dashboardEnabled,
  targets,
  testResult,
  busyAction,
  aiServices,
  aiServicesError,
  aiServiceTemplates,
  gatewayStatus,
  gatewayProfiles,
  onSaveGatewayProfile,
  onRemoveGatewayProfile,
  onSetBindingMode,
  gatewayBusy,
  onRestartGateway,
  onStopGateway,
  onSetGatewayPort,
  acpProfiles,
  onOpenAccount,
  onRefresh,
  onApplyTarget,
  onApplyAll,
  onRemoveAll,
  onRemoveTarget,
  onOpenDirectory,
  onTest,
  onSaveAIService,
  onSetCapabilityRoutes,
  onRemoveAIService,
  onCloneAIService,
  onImportAIClient,
  onRemoveAIClient,
  onFetchModels,
  onFetchSavedModels,
  onFetchBalance,
  onSaveAcpProfile,
  onSetAcpProfileEnabled,
  onRemoveAcpProfile,
}: AiConnectionsPageProps) {
  const [fallbackTab, setFallbackTab] = useState<AiConnectionsTab>(initialTab);
  const activeTab = onTabChange ? initialTab : fallbackTab;
  const setActiveTab = (next: AiConnectionsTab) => { setFallbackTab(next); onTabChange?.(next); };

  useEffect(() => {
    setFallbackTab(initialTab);
  }, [initialTab]);

  // WAI-ARIA tabs 键盘约定：左右/上下键循环、Home/End 跳首尾，焦点跟着切换走。
  const selectTab = (index: number) => {
    const next = TAB_ORDER[(index + TAB_ORDER.length) % TAB_ORDER.length];
    setActiveTab(next);
    requestAnimationFrame(() => document.getElementById(`ai-tab-${next}`)?.focus());
  };
  const onTabKeyDown = (event: KeyboardEvent<HTMLButtonElement>, index: number) => {
    if (event.key === 'ArrowRight' || event.key === 'ArrowDown') { event.preventDefault(); selectTab(index + 1); }
    else if (event.key === 'ArrowLeft' || event.key === 'ArrowUp') { event.preventDefault(); selectTab(index - 1); }
    else if (event.key === 'Home') { event.preventDefault(); selectTab(0); }
    else if (event.key === 'End') { event.preventDefault(); selectTab(TAB_ORDER.length - 1); }
  };

  return (
    <div className="ai-page">
      <div className="settings-page-heading">
      <PageHeader title="AI 与执行器" description={AI_CONNECTIONS_DESCRIPTION} />

      <div className="ai-tabs" role="tablist" aria-label="AI 连接分类">
        {TAB_ORDER.map((tab, index) => (
          <button
            key={tab}
            type="button"
            id={`ai-tab-${tab}`}
            role="tab"
            aria-selected={activeTab === tab}
            aria-controls={`ai-panel-${tab}`}
            tabIndex={activeTab === tab ? 0 : -1}
            className={`ai-tab${activeTab === tab ? ' active' : ''}`}
            onClick={() => setActiveTab(tab)}
            onKeyDown={(event) => onTabKeyDown(event, index)}
          >{TAB_LABELS[tab]}</button>
        ))}
      </div>
      </div>

      {TAB_ORDER.filter(tab => tab !== activeTab).map(tab => <div key={tab} id={`ai-panel-${tab}`} role="tabpanel" aria-labelledby={`ai-tab-${tab}`} hidden />)}
      {activeTab === 'acp' ? (
        <div id="ai-panel-acp" role="tabpanel" aria-labelledby="ai-tab-acp" data-setting="model-runtime">
          <AcpProfilesPanel
            snapshot={acpProfiles}
            busyAction={busyAction}
            onSave={onSaveAcpProfile}
            onSetEnabled={onSetAcpProfileEnabled}
            onRemove={onRemoveAcpProfile}
          />
        </div>
      ) : activeTab === 'services' ? (
        <div id="ai-panel-services" role="tabpanel" aria-labelledby="ai-tab-services" data-setting="model-services">
          <AiProvidersPanel
            aiServices={aiServices}
            loadError={aiServicesError}
            templates={aiServiceTemplates}
            onRefresh={onRefresh}
            onSaveAIService={onSaveAIService}
            onRemoveAIService={onRemoveAIService}
            onCloneAIService={onCloneAIService}
            onOpenAccount={onOpenAccount}
            onOpenRoutes={() => setActiveTab('routes')}
            onFetchModels={onFetchModels}
            onFetchSavedModels={onFetchSavedModels}
            onFetchBalance={onFetchBalance}
          />
        </div>
      ) : activeTab === 'gateway' ? (
        <div id="ai-panel-gateway" role="tabpanel" aria-labelledby="ai-tab-gateway" data-setting="model-gateway">
          <GatewayProfilesPanel
            profiles={gatewayProfiles}
            aiServices={aiServices}
            busy={Boolean(busyAction)}
            onSave={onSaveGatewayProfile}
            onRemove={onRemoveGatewayProfile}
          />
          {/* 能力观测曾放在首页用量面板里，那是运维事实而非用量，归到理解网关
              实际行为的地方。没有观测时不渲染，避免空表占位。 */}
          {gatewayStatus?.capability_observations?.length
            ? <GatewayObservationsPanel observations={gatewayStatus.capability_observations} />
            : null}
        </div>
      ) : activeTab === 'routes' ? (
        <div id="ai-panel-routes" role="tabpanel" aria-labelledby="ai-tab-routes" data-setting="model-routes">
          <AiServiceRoutesPanel
            aiServices={aiServices}
            onOpenServices={() => setActiveTab('services')}
            onSetCapabilityRoutes={onSetCapabilityRoutes}
          />
        </div>
      ) : (
        <div id="ai-panel-mcp" role="tabpanel" aria-labelledby="ai-tab-mcp" data-setting="model-tools">
          <AiToolsPanel
            targets={targets}
            aiServices={aiServices}
            acpProfiles={acpProfiles}
            gatewayStatus={gatewayStatus}
            gatewayProfiles={gatewayProfiles}
            busyAction={busyAction}
            testResult={testResult}
            dashboardEnabled={dashboardEnabled}
            identity={identity}
            onRefresh={onRefresh}
            onApplyTarget={onApplyTarget}
            onApplyAll={onApplyAll}
            onRemoveAll={onRemoveAll}
            onRemoveTarget={onRemoveTarget}
            onOpenDirectory={onOpenDirectory}
            onTest={onTest}
            onOpenAccount={onOpenAccount}
            onImportAIClient={onImportAIClient}
            onRemoveAIClient={onRemoveAIClient}
            onOpenModelSources={() => setActiveTab('services')}
            onSetBindingMode={onSetBindingMode}
            gatewayBusy={gatewayBusy}
            onRestartGateway={onRestartGateway}
            onStopGateway={onStopGateway}
            onSetGatewayPort={onSetGatewayPort}
            onSaveAcpProfile={onSaveAcpProfile}
            onSetAcpProfileEnabled={onSetAcpProfileEnabled}
            onRemoveAcpProfile={onRemoveAcpProfile}
          />
        </div>
      )}
    </div>
  );
}
