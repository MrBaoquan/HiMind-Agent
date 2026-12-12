import { Check, Shield, ShieldAlert } from 'lucide-react';
import type { ManagedProvider } from '../services/managedSessions';
import { ConversationToolbarMenu } from './ConversationToolbarMenu';
import { claudeAccessScope, codexAccessScope, harnessAccessScope, opencodeAccessScope } from './ManagedConversationSettings';

const scopes = {
  'himind.builtin': codexAccessScope,
  'personal.codex': codexAccessScope,
  'personal.claude': claudeAccessScope,
  'acp.deepseek-harness': harnessAccessScope,
  'acp.opencode': opencodeAccessScope,
  'acp.workbuddy': (access?: string) => access === 'full_access'
    ? 'WorkBuddy Code 可使用原生工具读写文件并执行命令。'
    : 'WorkBuddy Code 可分析内容。宿主拒绝执行器发来的操作授权请求。',
  'acp.antigravity': () => '可读写文件和运行命令，单次授权由 HiMind 响应。',
};

const labels: Record<string, string> = {
  text_suggestions: '仅文字对话',
  conversation_only: '仅文字对话',
  selected_workspace_files: '仅指定文件',
  read_only: '只读',
  workspace_write: '工作区开发',
  full_access: '完全访问',
  approval_required: '操作需审批',
  workspace_tools: '系统沙箱',
  workspace_tools_unelevated: 'Windows 兼容沙箱',
};

const options: Record<ManagedProvider, readonly string[]> = {
  'himind.builtin': [],
  'personal.codex': ['text_suggestions', 'read_only', 'workspace_write', 'full_access', 'workspace_tools', 'workspace_tools_unelevated'],
  'personal.claude': ['selected_workspace_files', 'read_only', 'approval_required', 'full_access'],
  'acp.deepseek-harness': ['read_only', 'workspace_write', 'full_access'],
  'acp.opencode': ['read_only', 'full_access'],
  'acp.workbuddy': ['read_only', 'full_access'],
  'acp.antigravity': ['full_access'],
};

export const executionAccessLabel = (value: string) => labels[value] ?? value;
export const isConversationAccess = (provider: ManagedProvider, value: unknown): value is string =>
  typeof value === 'string' && options[provider].includes(value);

export function ConversationPermissionMenu({ provider, value, onSelect, onRemember, disabled, nextTurnOptions }: {
  provider: ManagedProvider;
  value?: string;
  onSelect?: (value: string) => void;
  onRemember?: (value: string) => void;
  disabled?: boolean;
  nextTurnOptions?: readonly string[];
}) {
  const displayAccess = value && (options[provider].includes(value)
    || provider === 'personal.claude' && ['conversation_only', 'text_suggestions'].includes(value)) ? value : undefined;
  const mode = displayAccess ? labels[displayAccess] : '权限待确认';
  const scope = (access?: string) => scopes[provider](access)
    + (provider !== 'personal.codex' ? '' : access === 'workspace_tools_unelevated'
      ? ' Windows 兼容沙箱隔离较少，需先完成安装。' : access === 'workspace_tools' ? ' 需要已就绪的系统沙箱。' : '');
  const ShieldIcon = value === 'full_access' ? ShieldAlert : Shield;
  return <ConversationToolbarMenu label="权限" value={mode} icon={<ShieldIcon size={15} aria-hidden="true" />}
    kind="permission" disabled={disabled}>
    {close => onSelect ? <>
      {(nextTurnOptions ?? options[provider]).map(option => <button key={option} type="button" data-permission={option}
        className="conversation-toolbar-option" aria-pressed={option === value} onClick={() => { onSelect(option); close(); }}>
        <span className="conversation-toolbar-option-copy">
          <strong>{labels[option]}</strong><small>{scope(option)}</small>
        </span>
        {option === value ? <Check size={14} aria-hidden="true" /> : null}
      </button>)}
      <p className="conversation-toolbar-note">{nextTurnOptions ? '下一轮生效' : '新对话创建时生效'}</p>
      {onRemember && displayAccess ? <button type="button" className="conversation-toolbar-option"
        onClick={() => { onRemember(displayAccess); close(); }}>设为项目新对话默认权限</button> : null}
    </> : <>
      <div className="conversation-toolbar-option conversation-permission-current">
        <span className="conversation-toolbar-option-copy">
          <strong>{mode}</strong><small>{scope(displayAccess)}</small>
        </span>
        {displayAccess ? <Check size={14} aria-hidden="true" /> : null}
      </div>
      <p className="conversation-toolbar-note">{nextTurnOptions?.length ? '当前暂不可更改' : '权限在创建对话时绑定'}</p>
    </>}
  </ConversationToolbarMenu>;
}
