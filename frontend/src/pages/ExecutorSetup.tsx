import { useRef, useState } from 'react';
import { Download, ExternalLink, LogIn, RotateCw, Settings2 } from 'lucide-react';
import { agentApi, type ExecutorInstallation, type ExecutorDirectoryEntry, type ExecutorSetupAction, type ExecutorState } from '../services/agentApi';
import { managedProviderNames } from '../services/managedProviders';
import { executorSettingsField } from './aiConnectionsTabs';
import { ExecutorLogo } from './ConversationToolbarMenu';

export const executorStateLabel: Record<ExecutorState, string> = {
  installed: '已发现', missing: '未安装', needs_node: '需要 Node.js',
  disabled: '已停用', repair: '需修复配置', incompatible: '版本暂不支持',
  check_account: '待检查账号', sign_in: '待登录', no_models: '暂无模型', ready: '可用',
};

export const executorInstallGuide: Partial<Record<ExecutorDirectoryEntry['provider_id'], string>> = {
  'personal.codex': 'https://developers.openai.com/codex/cli',
  'personal.claude': 'https://code.claude.com/docs/en/setup',
  'acp.deepseek-harness': 'https://www.deepseek.com/harness/',
  'acp.opencode': 'https://opencode.ai/docs/',
  'acp.antigravity': 'https://antigravity.google/docs/ide/extensions/acp/',
};

const sourceLabel = { local: '本机安装', custom: '已保存配置', managed: 'HiMind 管理', desktop_update: '跟随桌面更新' };
const workBuddyGuide = 'https://www.codebuddy.cn/docs/cli/installation';

const setupFailures: Record<string, string> = {
  WORKBUDDY_SETUP_IN_PROGRESS: 'WorkBuddy 正在处理另一项设置操作。',
  WORKBUDDY_DOWNLOAD_FAILED: '下载中断。请检查网络后重试。',
  WORKBUDDY_DOWNLOAD_INVALID: '安装包校验失败，请重试。',
  WORKBUDDY_NODE_REQUIRED: 'WorkBuddy 需要 Node.js 18.20.8 或更高版本。',
  WORKBUDDY_ACP_UNSUPPORTED: '此 WorkBuddy 版本未通过 ACP 兼容性检查。',
  WORKBUDDY_RPC_TIMEOUT: 'WorkBuddy 检查超时，可以重试。',
  WORKBUDDY_INSTALL_TIMEOUT: '安装超时，可以重试。',
  WORKBUDDY_LOGIN_WINDOW_UNAVAILABLE: '无法启动 WorkBuddy 登录窗口。',
  WORKBUDDY_NPM_REQUIRED: '请安装包含 npm 的 Node.js。',
  WORKBUDDY_INSTALLATION_CHANGED: '程序或账号配置刚发生变化，请重新检查。',
  WORKBUDDY_CONFIG_DIRECTORY_UNAVAILABLE: '登录目录不可用，请检查运行配置。',
};

const discoveryReasons: Record<string, string> = {
  ...setupFailures,
  WORKBUDDY_PROFILE_UNAVAILABLE: '本机未发现 WorkBuddy Code CLI。',
  WORKBUDDY_DISABLED: '此执行器已在本机配置中停用。',
  WORKBUDDY_PROFILE_INVALID: '已保存的 WorkBuddy 配置无法读取。',
  WORKBUDDY_RUNTIME_UNAVAILABLE: '找不到配置中的 WorkBuddy 程序。',
  WORKBUDDY_RELEASE_UNSUPPORTED: '本机 WorkBuddy 版本与当前 ACP 接入不兼容。',
  OPENCODE_RUNTIME_UNAVAILABLE: '找不到此实例的 OpenCode 程序。',
  OPENCODE_PROFILE_INVALID: '此实例的配置无法读取。',
  OPENCODE_PROFILE_UNAVAILABLE: '此实例的配置已移除或当前不可用。',
  ANTIGRAVITY_RUNTIME_UNAVAILABLE: '本机未发现 Antigravity CLI。',
  ANTIGRAVITY_PROFILE_INVALID: 'Antigravity CLI 配置无法读取。',
  ANTIGRAVITY_DISABLED: '此执行器已在本机配置中停用。',
};

function ExecutorReason({ reason }: { reason?: string }) {
  return reason ? <small title={reason}>{discoveryReasons[reason] ?? reason}</small> : null;
}

export function WorkBuddySetup({ installation, onChanged, onManage }: {
  installation: ExecutorInstallation;
  onChanged: (result?: ExecutorDirectoryEntry) => void;
  onManage?: () => void;
}) {
  const [pending, setPending] = useState<ExecutorSetupAction>();
  const [loginOpened, setLoginOpened] = useState(false);
  const [error, setError] = useState('');
  const inflight = useRef(false);
  const state = loginOpened && installation.state === 'sign_in' ? 'check_account' : installation.state;
  const action = state === 'missing' ? 'install' : state === 'sign_in' ? 'login'
    : state === 'check_account' || state === 'no_models' ? 'check' : undefined;
  const Icon = action === 'install' ? Download : action === 'login' ? LogIn : RotateCw;

  async function run(next: ExecutorSetupAction) {
    if (inflight.current) return;
    inflight.current = true;
    setError('');
    setPending(next);
    try {
      const result = await agentApi.setupWorkBuddy(next);
      setLoginOpened(next === 'login');
      onChanged(result);
    } catch (reason) {
      const code = String(reason);
      setError(setupFailures[code] ?? (next === 'install' ? 'WorkBuddy 安装未完成，请重试。' : 'WorkBuddy 检查未完成，请重试。'));
      onChanged();
    } finally {
      setPending(undefined);
      inflight.current = false;
    }
  }

  return <div className="executor-setup-actions">
    {action ? <button type="button" className="btn" disabled={Boolean(pending)} onClick={() => void run(action)}>
      <Icon size={14} aria-hidden="true" />
      {pending === 'install' ? '安装中…' : pending ? '检查中…'
        : action === 'install' ? '安装' : action === 'login' ? '登录 CLI' : '检查账号'}
    </button> : state === 'needs_node' ? <button type="button" className="btn" onClick={() => {
      void agentApi.openExternalUrl('https://nodejs.org/download').catch(() => setError('无法打开 Node.js 下载页。'));
    }}><ExternalLink size={14} aria-hidden="true" />获取 Node.js</button>
      : onManage && ['disabled', 'repair', 'incompatible'].includes(state) ? <button type="button" className="btn" onClick={onManage}>
        <Settings2 size={14} aria-hidden="true" />管理配置
      </button> : null}
    {loginOpened && state === 'check_account' && !pending ? <small role="status">在 CLI 打开的登录页面完成后，回来检查账号。</small> : null}
    {error ? <small role="alert">{error}</small> : null}
  </div>;
}

export function ExecutorDirectoryRow({ entry, onChanged, onManage }: {
  entry: ExecutorDirectoryEntry;
  onChanged: () => void;
  onManage: (instance?: string) => void;
}) {
  const [failed, setFailed] = useState(false);
  const guide = executorInstallGuide[entry.provider_id];
  const details = entry.instances?.length ? entry.instances : [];
  const workBuddy = entry.provider_id === 'acp.workbuddy';
  const antigravity = entry.provider_id === 'acp.antigravity';
  const status = entry.state === 'ready' ? '可对话'
    : entry.state === 'installed' ? '已发现 · 对话状态待确认'
    : workBuddy && entry.state === 'sign_in' ? 'CLI 待登录' : executorStateLabel[entry.state];
  const stateReason = entry.reason && entry.state !== 'installed' && entry.state !== 'ready' ? entry.reason : '';
  return <article className="executor-directory-row" data-setting={executorSettingsField(entry.provider_id)}>
    <div className="executor-directory-mark"><ExecutorLogo provider={entry.provider_id} /></div>
    <div className="executor-directory-copy">
      <strong>{managedProviderNames[entry.provider_id]}</strong>
      <small>{[status, entry.source && sourceLabel[entry.source], entry.version].filter(Boolean).join(' · ')}</small>
      <ExecutorReason reason={stateReason} />
      {workBuddy ? <details className="executor-instance-details">
        <summary>命令行说明</summary>
        <div>
          <small>终端命令 <code>codebuddy</code></small>
          <small>CLI 单独登录，或选用已注册的兼容 AI 服务。</small>
          <button type="button" className="btn" onClick={() => {
            void agentApi.openExternalUrl(workBuddyGuide).catch(() => setFailed(true));
          }}><ExternalLink size={14} aria-hidden="true" />官方文档</button>
        </div>
      </details> : null}
      {antigravity ? <details className="executor-instance-details">
        <summary>CLI 登录与权限说明</summary>
        <div>
          <small>需要登录时，在终端运行 <code>agy acp --login</code>。</small>
          <small>完全访问允许读写文件和运行命令，HiMind 响应当前会话的单次授权。</small>
          <button type="button" className="btn" onClick={() => {
            void agentApi.openExternalUrl(executorInstallGuide['acp.antigravity']!).catch(() => setFailed(true));
          }}><ExternalLink size={14} aria-hidden="true" />官方 ACP 文档</button>
        </div>
      </details> : null}
      {details.length ? <details className="executor-instance-details">
        <summary>配置详情</summary>
        {details.map(item => <div key={item.instance_id} data-setting={executorSettingsField(entry.provider_id, item.instance_id)}>
          <strong>{item.label} · {executorStateLabel[item.state]}</strong>
          {item.resolved_executable ? <small title={item.resolved_executable}>{item.resolved_executable}</small> : null}
          {item.configured_executable && item.configured_executable !== item.resolved_executable
            ? <small title={item.configured_executable}>配置路径　{item.configured_executable}</small> : null}
          {item.configured_version ? <small>配置版本　{item.configured_version}</small> : null}
          <ExecutorReason reason={item.reason} />
          {['repair', 'disabled', 'missing'].includes(item.state) ? <button type="button" className="btn" onClick={() => onManage(item.instance_id)}>
            <Settings2 size={14} aria-hidden="true" />运行配置
          </button> : null}
        </div>)}
      </details> : null}
    </div>
    {workBuddy
      ? <WorkBuddySetup installation={entry} onChanged={onChanged} onManage={onManage} />
      : entry.state === 'missing' && guide ? <button type="button" className="btn" onClick={() => {
        void agentApi.openExternalUrl(guide).catch(() => setFailed(true));
      }}><ExternalLink size={14} aria-hidden="true" />安装指南</button>
        : ['repair', 'disabled', 'incompatible'].includes(entry.state) ? <button type="button" className="btn" onClick={() => onManage()}>
          <Settings2 size={14} aria-hidden="true" />管理配置
        </button> : null}
    {failed ? <small role="alert">无法打开安装指南。</small> : null}
  </article>;
}
