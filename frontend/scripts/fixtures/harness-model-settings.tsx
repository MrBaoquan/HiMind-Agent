import { useState } from 'react';
import { createRoot } from 'react-dom/client';
import '../../styles.css';
import '../../src/pages/WorkspaceConversationPanel.css';
import { ManagedConversationSettings } from '../../src/pages/ManagedConversationSettings';
import { managedSessions, type ManagedSession, type ManagedSettings } from '../../src/services/managedSessions';

const query = new URLSearchParams(location.search);
const calls: Array<{ operation: string; session: string; model?: string }> = [];
const options = [
  { id: 'account:official', label: 'DeepSeek 官方账号 · 官方会话模型', provider: '官方账号', model: 'official-model' },
  { id: 'service:api', label: 'DeepSeek API 服务 · deepseek-chat', provider: 'API 服务', model: 'deepseek-chat' },
];
let current = query.has('unknown-current') ? null : 'service:api';
let applyMode = 'success';
let resolvePending: ((value: ManagedSettings) => void) | undefined;
const settings = (session: string): ManagedSettings => ({
  session_id: session,
  runtime_provider: query.has('codex') ? 'personal.codex' : 'acp.deepseek-harness',
  state: 'ready',
  current_model: current ? { provider: current === 'account:official' ? '官方账号' : 'API 服务', model: current === 'account:official' ? 'official-model' : 'deepseek-chat' } : null,
  current_source: 'session_selection',
  last_used_model: null,
  new_conversation_default: { provider: 'API 服务', model: 'deepseek-chat' },
  can_change_model: !query.has('read-only'),
  available_models: query.has('no-models') ? [] : options,
  current_model_id: current,
  execution_access: query.has('codex') ? 'text_suggestions' : 'read_only',
  observed_at: '1795017600',
});
managedSessions.settings = async session => {
  calls.push({ operation: 'settings', session });
  if (query.has('fail-settings')) throw new Error('fixture settings unavailable');
  return settings(session);
};
managedSessions.setModel = async (session, model) => {
  calls.push({ operation: 'setModel', session, model });
  if (applyMode === 'failed') throw new Error('fixture mutation failed');
  if (applyMode === 'pending') return new Promise<ManagedSettings>(resolve => { resolvePending = resolve; });
  if (applyMode === 'mismatched-model') return settings(session);
  current = model;
  const result = settings(session);
  if (applyMode === 'mismatched-session') result.session_id = 'different-session';
  if (applyMode === 'mismatched-provider') result.runtime_provider = 'personal.claude';
  return result;
};
function Fixture() {
  const [sessionId, setSessionId] = useState('harness-session-one');
  (window as any).modelFixture = {
    calls,
    mode: (value: string) => { applyMode = value; },
    switchSession: () => setSessionId('harness-session-two'),
    settle: () => { current = 'account:official'; resolvePending?.(settings('harness-session-one')); },
  };
  const session = { session_id: sessionId, runtime_provider: query.has('codex') ? 'personal.codex' : 'acp.deepseek-harness', workspace_ref: 'C:/workspace/project' } as ManagedSession;
  return <div className="model-fixture-shell" style={{ display: 'grid', gridTemplateColumns: '184px minmax(0, 1fr)', height: '100dvh' }}>
    <style>{'@media(max-width:720px){.model-fixture-shell{grid-template-columns:minmax(0,1fr)!important}.model-fixture-shell>aside{display:none}}'}</style>
    <aside style={{ padding: 20, background: 'var(--surface-muted)', borderRight: '1px solid var(--border)' }}>HiMind</aside>
    <main className="workspace-conversations" style={{ minWidth: 0, minHeight: 0 }}>
      <header className="workspace-conversations-toolbar"><strong>项目对话</strong><span>{sessionId}</span></header>
      <div className="workspace-conversation-stage" style={{ flex: 1 }}>
      <div className="workspace-conversation-stage-grid has-session-settings">
      <ManagedConversationSettings id="fixture-settings" session={session}
        capabilities={{ execution_access: query.has('codex') ? 'text_suggestions' : 'read_only', supports_turn_interrupt: true }}
        onClose={() => {}} />
      <section className="workspace-conversation">
        <div className="workspace-conversation-content">
          <div className="workspace-conversation-messages"><div className="workspace-conversation-transcript"><p>选择当前对话使用的模型与来源。</p></div></div>
        </div>
        <form className="workspace-conversation-compose"><div className="workspace-conversation-composer-card"><textarea aria-label="消息" defaultValue="保留的草稿" rows={1} /><button type="button" className="btn btn-primary">发送</button></div></form>
      </section>
      </div>
      </div>
    </main>
  </div>;
}
createRoot(document.getElementById('root')!).render(<Fixture />);
