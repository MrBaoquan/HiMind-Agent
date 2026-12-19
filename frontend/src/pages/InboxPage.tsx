import { useState } from 'react';
import { ArrowRight, CheckCircle2, CircleAlert, ClipboardCheck, Clock3, MessageCircle, RefreshCw, ShieldCheck, Workflow, XCircle } from 'lucide-react';
import { EmptyState, PageHeader, Pill } from '../components/Common';
import type { ApprovalItem, WorkflowCenterSnapshot } from '../services/agentApi';
import { executionTodoId, type MissionTodo } from './taskCenterModel';
import { buildActionCatalog, workflowActionId, type ActionCatalog } from '../work/actionCatalog';
import { formatStamp } from '../timeFormat';
import type { NavigationTarget } from '../types';
import { imSourceLabel, type ImDestination, type ImMessage, type useDesktopImInbox } from '../work/useDesktopImInbox';
import './InboxPage.css';

type WaitingRun = WorkflowCenterSnapshot['runs'][number];

function waitingLabel(item: WaitingRun) {
  const kind = item.interaction_request?.kind || item.waiting_kind;
  if (kind === 'feedback') return '等待开发反馈';
  if (kind === 'approval') return '等待工作流审批';
  if (kind === 'external_wait') return '等待外部状态';
  if (kind === 'form') return '等待填写信息';
  if (kind === 'evidence') return '等待提交证据';
  return '等待处理';
}

function actionLabel(action?: string) {
  return ({
    approve_or_reject: '批准或拒绝',
    submit_feedback: '提交反馈',
    submit_form: '填写信息',
    submit_evidence: '提交证据',
    inspect_run: '检查运行状态',
  } as Record<string, string>)[action || ''] || action || '';
}

function waitingIcon(item: WaitingRun) {
  const kind = item.interaction_request?.kind || item.waiting_kind;
  if (kind === 'feedback') return <MessageCircle size={18} />;
  if (kind === 'approval') return <ShieldCheck size={18} />;
  return <CircleAlert size={18} />;
}

type InboxView = 'messages' | 'actions';
type ImInbox = ReturnType<typeof useDesktopImInbox>;
type OpenIm = (requestId: string, destination: ImDestination) => void;

function InboxMessages({ inbox, onOpen }: { inbox: ImInbox; onOpen: OpenIm }) {
  const groups: ImMessage[][] = [];
  for (const message of inbox.messages) {
    const previous = groups[groups.length - 1];
    if (previous?.[0].conversation_key === message.conversation_key) previous.push(message);
    else groups.push([message]);
  }
  const actions = new Map<string, Map<ImDestination, string>>();
  for (const outcome of inbox.outcomes) {
    const available = actions.get(outcome.identity) || new Map<ImDestination, string>();
    if (outcome.work_item) available.set('work_item', outcome.request_id);
    if (outcome.pending) available.set('pending', outcome.request_id);
    if (outcome.reply) available.set('reply', outcome.request_id);
    actions.set(outcome.identity, available);
  }
  return <>
    {inbox.messageError ? <p role="status" className="inbox-coverage">消息暂未读取完整，请刷新重试。</p> : null}
    {groups.length === 0 && !inbox.messageError ? <div className="card inbox-empty-card">
      <EmptyState icon={MessageCircle} title="暂无消息" text="已授权的实时消息会显示在这里。" />
    </div> : null}
    {groups.map(messages => <section className="card inbox-section inbox-message-group" key={messages[0].request_id}>
      <div className="inbox-section-header">
        <strong>{imSourceLabel(messages[0])}</strong>
        {messages.length > 1 ? <Pill kind="neutral">{messages.length} 条</Pill> : null}
      </div>
      <div className="inbox-item-list">{messages.map(message => {
        const available = actions.get(message.identity);
        return <article className="inbox-item" key={message.request_id}>
          <div className="inbox-item-main">
            <strong>{message.kind === 'group' && message.preview ? message.preview : imSourceLabel(message)}</strong>
            <small>{formatStamp(new Date(message.received_at * 1000).toISOString())}{message.unread ? ' · 未读' : ''}</small>
          </div>
          <div className="inbox-item-actions inbox-message-actions">
            <button type="button" className="btn" onClick={() => onOpen(message.request_id, 'message')}>查看原消息</button>
            {available && [...available].map(([destination, request]) => <button type="button" className="btn" key={destination} onClick={() => onOpen(request, destination)}>
              {destination === 'work_item' ? <>已加入待办 <ArrowRight size={14} /></> : destination === 'pending' ? '待确认' : '审阅回复'}
            </button>)}
          </div>
        </article>;
      })}</div>
    </section>)}
    {inbox.hasMore ? <button type="button" className="btn" disabled={inbox.loading} onClick={() => void inbox.loadMore()}>加载更早消息</button> : null}
  </>;
}

export function InboxPage({ approvals: allApprovals, workflowRuns: allWorkflowRuns, missionTodos: allMissionTodos = [], catalog: sharedCatalog, missionError, view = 'actions', onViewChange, imInbox, onOpenIm, onOpenConversation, onOpenMission, onRefresh, onRespond, onOpenWorkflowRun, onOpenApprovalHistory }: {
  approvals: ApprovalItem[];
  missionTodos?: MissionTodo[];
  missionError?: string;
  catalog?: ActionCatalog;
  view?: InboxView;
  onViewChange?: (view: InboxView) => void;
  imInbox?: ImInbox;
  onOpenIm?: OpenIm;
  onOpenConversation?: (target: NavigationTarget) => void;
  onOpenMission?: (missionId: string) => void;
  workflowRuns: WaitingRun[];
  onRefresh: () => void;
  onRespond: (id: string, approved: boolean) => void;
  onOpenWorkflowRun: (runId: string) => void;
  onOpenApprovalHistory: () => void;
}) {
  const catalog = sharedCatalog || buildActionCatalog({ approvals: allApprovals, workflowRuns: allWorkflowRuns, missionTodos: allMissionTodos, issues: missionError ? [missionError] : [] });
  const { approvals, workflowRuns, missionTodos, conversationActions, imActions, total } = catalog;
  const [filter, setFilter] = useState('all');
  const categories = [
    { id: 'approval', label: '操作审批', count: approvals.length },
    { id: 'workflow', label: '工作流交互', count: workflowRuns.length },
    { id: 'mission', label: '协作任务待办', count: missionTodos.length },
    { id: 'conversation', label: '对话待处理', count: conversationActions.length },
    { id: 'messages', label: '消息待处理', count: imActions.length },
  ].filter(category => category.count > 0);
  const activeFilter = categories.length > 1 && categories.some(category => category.id === filter) ? filter : 'all';
  const show = (id: string) => activeFilter === 'all' || activeFilter === id;
  const showCounts = total > 0 && !(view === 'messages' && imInbox && onOpenIm);

  return (
    <div className="inbox-page">
      <div className={showCounts ? 'inbox-summary' : undefined}>
        <div className="inbox-title">
          <PageHeader
            title="收件箱"
            actions={<div className="page-header-actions inbox-header-actions">{view === 'actions' ? <button type="button" className="btn" onClick={onOpenApprovalHistory}><ClipboardCheck size={14} />审批记录</button> : null}<button type="button" className="btn btn-icon" title="刷新" aria-label="刷新" onClick={onRefresh}><RefreshCw size={15} aria-hidden="true" /></button></div>}
          />
          {showCounts && <span className="inbox-total">{catalog.complete ? '待处理' : '已读取'} <strong>{total}</strong></span>}
        </div>
        {showCounts && categories.length > 1 && <nav className="inbox-filters" aria-label="需要我处理摘要">
          <button type="button" aria-pressed={activeFilter === 'all'} onClick={() => setFilter('all')}>全部</button>
          {categories.map(category => <button type="button" key={category.id}
            aria-pressed={activeFilter === category.id} onClick={() => setFilter(category.id)}>
            {category.label} <strong>{category.count}</strong>
          </button>)}
        </nav>}
      </div>
      {imInbox ? <div className="inbox-views" role="group" aria-label="收件箱视图">
        <button type="button" className="btn" aria-pressed={view === 'messages'} onClick={() => onViewChange?.('messages')}>渠道消息</button>
        <button type="button" className="btn" aria-pressed={view === 'actions'} onClick={() => onViewChange?.('actions')}>待处理</button>
      </div> : null}
      {view === 'messages' && imInbox && onOpenIm ? <InboxMessages inbox={imInbox} onOpen={onOpenIm} /> : <>
      {!catalog.complete ? <p className="inbox-coverage" role="status"><CircleAlert size={15} aria-hidden="true" /><span>{catalog.issues.join('；') || '部分来源尚未读取完整。'} 当前数量仅包含已读取的事项。</span></p> : null}
      {total === 0 ? (
        <div className="card inbox-empty-card">
          <EmptyState icon={catalog.complete ? CheckCircle2 : CircleAlert} title={catalog.complete ? '当前没有待处理事项' : '暂未读取到待处理事项'} text={catalog.complete ? '新的审批、反馈和人工交互会集中显示在这里。' : '刷新后重试，或打开来源工作查看。'} />
        </div>
      ) : (
        <div className={`inbox-grid${activeFilter !== 'all' || categories.length === 1 ? ' is-single' : ''}`}>
          {show('approval') && approvals.length ? <section className="card inbox-section">
            <div className="inbox-section-header">
              <div><strong>操作审批</strong><span>需要确认的敏感操作</span></div>
            </div>
            {approvals.length ? (
              <div className="inbox-item-list">
                {approvals.map(item => (
                  <article className="inbox-item" key={item.id} data-action-id={`approval:${item.id}`} data-source-request-id={item.id} data-source-version={item.created_at || ''}>
                    <div className="inbox-item-icon approval"><ShieldCheck size={18} /></div>
                    <div className="inbox-item-main">
                      <strong>{item.title}</strong>
                      <span>{item.description}</span>
                      <small><Clock3 size={12} />{item.timeout_seconds === 0 ? '等待人工决定' : `剩余 ${item.remaining_seconds ?? item.timeout_seconds ?? 30} 秒`}</small>
                    </div>
                    <div className="inbox-item-actions">
                      <button type="button" className="btn" onClick={() => onRespond(item.id, false)}><XCircle size={14} />拒绝</button>
                      <button type="button" className="btn btn-primary" onClick={() => onRespond(item.id, true)}><CheckCircle2 size={14} />允许</button>
                    </div>
                  </article>
                ))}
              </div>
            ) : <div className="inbox-section-empty">暂无操作审批。</div>}
          </section> : null}

          {show('messages') && imActions.length && onOpenIm ? <section className="card inbox-section" aria-label="消息待处理">
            <div className="inbox-section-header"><strong>消息待处理</strong></div>
            <div className="inbox-item-list">{imActions.map(({ id, im, title, reason }) => im ? <button type="button" className="inbox-item inbox-item-button" key={id}
              onClick={() => onOpenIm(im.message.request_id, im.destination)}>
              <div className="inbox-item-icon workflow"><MessageCircle size={18} aria-hidden="true" /></div>
              <div className="inbox-item-main"><strong>{title} · {imSourceLabel(im.message)}</strong>{reason ? <span>{reason}</span> : null}</div>
              <ArrowRight size={17} aria-hidden="true" />
            </button> : null)}</div>
          </section> : null}
          {show('conversation') && conversationActions.length ? <section className="card inbox-section" aria-label="对话待处理">
            <div className="inbox-section-header"><div><strong>对话待处理</strong><span>提问、审批和待接续消息</span></div></div>
            <div className="inbox-item-list">{conversationActions.map(action => <button type="button" className="inbox-item inbox-item-button" key={action.id}
              data-action-id={action.id} data-source-request-id={action.source.id} data-source-owner-id={action.source.ownerId} data-source-version={action.source.version}
              onClick={() => onOpenConversation?.(action.target)}>
              <div className="inbox-item-icon workflow"><MessageCircle size={18} aria-hidden="true" /></div><div className="inbox-item-main"><strong>{action.title}</strong><span>{action.reason}</span><small>查看会话</small></div><ArrowRight size={17} aria-hidden="true" />
            </button>)}</div>
          </section> : null}
          {show('mission') && missionTodos.length ? <section className="card inbox-section">
            <div className="inbox-section-header"><strong>协作任务待办</strong></div>
            <div className="inbox-item-list">{missionTodos.map(todo => <button type="button" className="inbox-item inbox-item-button" data-todo-id={todo.id} data-snapshot-cursor={todo.cursor} data-wait-reason={todo.reason} data-wait-actor={todo.actor} key={todo.id} onClick={() => onOpenMission?.(todo.missionId)}>
              <div className="inbox-item-icon workflow"><ShieldCheck size={18}/></div><div className="inbox-item-main"><strong>{todo.title}</strong><span>{todo.action}</span></div><ArrowRight size={17}/>
            </button>)}</div>
          </section>:null}
          {show('workflow') && workflowRuns.length ? <section className="card inbox-section">
            <div className="inbox-section-header">
              <div><strong>工作流等待</strong><span>等待反馈、审批或填写信息</span></div>
            </div>
            {workflowRuns.length ? (
              <div className="inbox-item-list">
                {workflowRuns.map(item => (
                  <button type="button" className="inbox-item inbox-item-button" key={workflowActionId(item)} data-action-id={workflowActionId(item)} data-source-request-id={item.interaction_request?.id} data-source-version={item.interaction_request?.source_event_id || item.interaction_request?.created_at || item.run.updated_at} data-todo-id={executionTodoId(item.run.run_id, item.run.current_step_id, item.interaction_request?.kind || item.waiting_kind)} onClick={() => onOpenWorkflowRun(item.run.run_id)}>
                    <div className="inbox-item-icon workflow">{waitingIcon(item)}</div>
                    <div className="inbox-item-main">
                      <strong>{item.interaction_request?.title || item.workflow_name || item.workflow_id || '工作流运行'}</strong>
                      <span>{waitingLabel(item)}{item.current_step_title ? ` · ${item.current_step_title}` : ''}</span>
                      <small><Workflow size={12} />{item.app_id || item.project_root || item.workspace_root || '未记录项目'} · {formatStamp(item.run.updated_at)}</small>
                      {(item.interaction_request?.description || item.waiting_reason) ? <small className="inbox-item-reason">{item.interaction_request?.description || item.waiting_reason}</small> : null}
                      {(item.interaction_request?.required_action || item.required_action) ? <small className="inbox-item-action">{actionLabel(item.interaction_request?.required_action || item.required_action)}</small> : null}
                    </div>
                    <ArrowRight size={17} aria-hidden="true" />
                  </button>
                ))}
              </div>
            ) : <div className="inbox-section-empty">暂无等待中的工作流。</div>}
          </section> : null}
        </div>
      )}
      </>}
    </div>
  );
}
