import { ArrowRight, CheckCircle2, CircleAlert, ClipboardCheck, Clock3, MessageCircle, ShieldCheck, Workflow, XCircle } from 'lucide-react';
import { EmptyState, PageHeader, Pill } from '../components/Common';
import type { ApprovalItem, WorkflowCenterSnapshot } from '../services/agentApi';
import { executionTodoId, type MissionTodo } from './taskCenterModel';
import { buildActionCatalog, workflowActionId, type ActionCatalog } from '../work/actionCatalog';
import { formatStamp } from '../timeFormat';
import type { NavigationTarget } from '../types';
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

export function InboxPage({ approvals: allApprovals, workflowRuns: allWorkflowRuns, missionTodos: allMissionTodos = [], catalog: sharedCatalog, missionError, onOpenConversation, onOpenMission, onRefresh, onRespond, onOpenWorkflowRun, onOpenApprovalHistory }: {
  approvals: ApprovalItem[];
  missionTodos?: MissionTodo[];
  missionError?: string;
  catalog?: ActionCatalog;
  onOpenConversation?: (target: NavigationTarget) => void;
  onOpenMission?: (missionId: string) => void;
  workflowRuns: WaitingRun[];
  onRefresh: () => void;
  onRespond: (id: string, approved: boolean) => void;
  onOpenWorkflowRun: (runId: string) => void;
  onOpenApprovalHistory: () => void;
}) {
  const catalog = sharedCatalog || buildActionCatalog({ approvals: allApprovals, workflowRuns: allWorkflowRuns, missionTodos: allMissionTodos, issues: missionError ? [missionError] : [] });
  const { approvals, workflowRuns, missionTodos, conversationActions, total } = catalog;

  return (
    <div className="inbox-page">
      <PageHeader
        title="待处理"
        actions={<div className="page-header-actions"><button type="button" className="btn" onClick={onOpenApprovalHistory}><ClipboardCheck size={14} />审批记录</button><button className="btn" onClick={onRefresh}>刷新</button></div>}
      />
      {/* 全为 0 时这排统计只是三个零：空态文案已经说清这里会出现什么，
          数字没有信息量还占掉首屏。有内容时才给出分项计数。 */}
      {total > 0 ? <div className="inbox-summary" aria-label="需要我处理摘要">
        <div><strong>{total}</strong><span>{catalog.complete ? '全部事项' : '已读取事项'}</span></div>
        <div><strong>{approvals.length}</strong><span>操作审批</span></div>
        <div><strong>{workflowRuns.length}</strong><span>工作流交互</span></div>
        <div><strong>{missionTodos.length}</strong><span>协作任务待办</span></div>
        {conversationActions.length ? <div><strong>{conversationActions.length}</strong><span>对话待处理</span></div> : null}
      </div> : null}
      {!catalog.complete ? <p className="inbox-coverage" role="status"><CircleAlert size={15} aria-hidden="true" /><span>{catalog.issues.join('；') || '部分来源尚未读取完整。'} 当前数量仅包含已读取的事项。</span></p> : null}
      {total === 0 ? (
        <div className="card inbox-empty-card">
          <EmptyState icon={catalog.complete ? CheckCircle2 : CircleAlert} title={catalog.complete ? '当前没有待处理事项' : '暂未读取到待处理事项'} text={catalog.complete ? '新的审批、反馈和人工交互会集中显示在这里。' : '刷新后重试，或打开来源工作查看。'} />
        </div>
      ) : (
        <div className={`inbox-grid${[missionTodos.length, approvals.length, workflowRuns.length, conversationActions.length].filter(Boolean).length === 1 ? ' is-single' : ''}`}>
          {conversationActions.length ? <section className="card inbox-section" aria-label="对话待处理">
            <div className="inbox-section-header"><div><strong>对话待处理</strong><span>提问、审批和待接续消息</span></div><Pill kind="warn">{conversationActions.length}</Pill></div>
            <div className="inbox-item-list">{conversationActions.map(action => <button type="button" className="inbox-item inbox-item-button" key={action.id}
              data-action-id={action.id} data-source-request-id={action.source.id} data-source-owner-id={action.source.ownerId} data-source-version={action.source.version}
              onClick={() => onOpenConversation?.(action.target)}>
              <div className="inbox-item-icon workflow"><MessageCircle size={18} aria-hidden="true" /></div><div className="inbox-item-main"><strong>{action.title}</strong><span>{action.reason}</span><small>查看会话</small></div><ArrowRight size={17} aria-hidden="true" />
            </button>)}</div>
          </section> : null}
          {missionTodos.length ? <section className="card inbox-section">
            <div className="inbox-section-header"><div><strong>协作任务待办</strong><span>需要处理的协作任务</span></div><Pill kind="warn">{missionTodos.length}</Pill></div>
            <div className="inbox-item-list">{missionTodos.map(todo => <button type="button" className="inbox-item inbox-item-button" data-todo-id={todo.id} data-snapshot-cursor={todo.cursor} data-wait-reason={todo.reason} data-wait-actor={todo.actor} key={todo.id} onClick={() => onOpenMission?.(todo.missionId)}>
              <div className="inbox-item-icon workflow"><ShieldCheck size={18}/></div><div className="inbox-item-main"><strong>{todo.title}</strong><span>{todo.action}</span></div><ArrowRight size={17}/>
            </button>)}</div>
          </section>:null}
          {approvals.length ? <section className="card inbox-section">
            <div className="inbox-section-header">
              <div><strong>操作审批</strong><span>需要确认的敏感操作</span></div>
              <Pill kind={approvals.length ? 'warn' : 'neutral'}>{approvals.length}</Pill>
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

          {workflowRuns.length ? <section className="card inbox-section">
            <div className="inbox-section-header">
              <div><strong>工作流等待</strong><span>等待反馈、审批或填写信息</span></div>
              <Pill kind={workflowRuns.length ? 'warn' : 'neutral'}>{workflowRuns.length}</Pill>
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
    </div>
  );
}
