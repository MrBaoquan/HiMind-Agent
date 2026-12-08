import React, { useState } from 'react';
import { createRoot } from 'react-dom/client';
import { Shell } from '/src/components/Shell';
import { PersonalChatWorkPage } from '/src/pages/PersonalChatWorkPage';
import { personalChatApi } from '/src/services/personalChat';
import { personalChatTarget } from '/src/work/personalChatNavigation';
import '/src/appearance/bootstrap';
import '/styles.css';
const query = new URLSearchParams(location.search);
const stats = { calls: [], configure: 0 }, controls = { empty: query.has('empty'), listFailure: query.has('list-failure'), unknownSend: false, mismatch: false };
const running = new Set();
const rows = ['private-a', 'private-b'].map((id, index) => ({ session_id: id, session_suffix: `通道会话 ${index + 1}`, execution_mode: 'chat_only', execution_provider_label: index ? 'Claude Code' : 'Codex', workspace_label: index ? '未绑定目录' : '已授权的长中文项目目录 / 工作区 / 交付路径', workspace_access: index ? '仅聊天' : '沿用原工作区授权' }));
personalChatApi.request = async action => {
  stats.calls.push(structuredClone(action));
  if (action.operation === 'list') {
    if (controls.listFailure || action.instance_id && (action.instance_id !== 'instance-a' || action.generation !== 2)) throw 'PERSONAL_CHAT_SESSION_UNAVAILABLE';
    return { sessions: controls.empty ? [] : action.instance_id ? [rows[0]] : rows };
  }
  if (!rows.some(row => row.session_id === action.session_id)) throw 'PERSONAL_CHAT_SESSION_UNAVAILABLE';
  if (action.operation === 'state') return { session: { session_id: controls.mismatch && action.session_id === 'private-a' ? 'wrong-owner' : action.session_id, execution_mode: 'chat_only' }, events: action.direction === 'latest' ? Array.from({ length: 38 }, (_, index) => ({ sequence: index + 1, event: { event_type: index % 2 ? 'message.assistant' : 'message.user', payload: { content: controls.mismatch ? 'WRONG_PRIVATE_BODY' : `${action.session_id} 原会话消息 ${index + 1}：继续核对目录与结果，保持同一份执行器绑定。` } } })) : [], cursor: `${action.session_id}:38`, previous_cursor: '', has_previous: false, has_more: false, live: true, turn_state: { active_turn: running.has(action.session_id) ? `${action.session_id}:turn` : '', outcome: running.has(action.session_id) ? '' : 'turn.completed' } };
  if (action.operation === 'text_send') {
    if (controls.unknownSend) { controls.unknownSend = false; throw 'PERSONAL_CHAT_SEND_UNCONFIRMED'; }
    running.add(action.session_id); return { accepted: true, session_id: action.session_id, request_id: action.request_id };
  }
  if (action.operation === 'interrupt') { if (action.expected_turn_id !== `${action.session_id}:turn`) throw 'PERSONAL_CHAT_TURN_NOT_ACTIVE'; running.delete(action.session_id); return { accepted: true, session_id: action.session_id, turn_id: action.expected_turn_id }; }
  throw new Error('Unexpected private owner operation');
};
const noop = () => {};
function App() {
  const [page, setPage] = useState('personal-chat'), [target, setTarget] = useState({}), [revision, setRevision] = useState(0);
  const navigate = route => { const next = typeof route === 'string' ? route : route.page; if (next === 'personal-chat') { const selected = personalChatTarget(typeof route === 'string' ? {} : route.personalChat || {}); if (!selected) throw new Error('Invalid private target'); setTarget(selected); setRevision(value => value + 1); } setPage(next); };
  window.personalWorkFixture = { stats, controls, navigate, reset: () => navigate('personal-chat') };
  return <Shell currentPage={page} onNavigate={navigate} approvalCount={0} workflowApprovalCount={0} identity={null} dashboardEnabled={false} agentVersion="fixture" updateBusy={false} currentTask={null} activeRunCount={0} quickPluginViews={[]} onOpenPluginView={noop} onOpenSettings={noop} onOpenDashboard={noop} onOpenBuiltinAi={noop} onCheckUpdate={noop} onOpenAgentDirectory={noop} onQuit={noop}>
    <div className="personal-chat-page-host" hidden={page !== 'personal-chat'}><PersonalChatWorkPage visible={page === 'personal-chat'} target={target} revision={revision} onConfigure={() => { stats.configure++; }} /></div>
    {page !== 'personal-chat' ? <section><h1>其他工作页面</h1><button className="btn" onClick={() => navigate('personal-chat')}>返回微信</button></section> : null}
  </Shell>;
}
createRoot(document.getElementById('root')).render(<App />);
