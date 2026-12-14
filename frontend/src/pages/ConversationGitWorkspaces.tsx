import { useEffect, useId, useRef, useState } from 'react';
import { ArrowLeft, ChevronRight, Folder, GitBranch, GitFork, X } from 'lucide-react';
import { ConversationDetailsPopover } from './ConversationDetailsPopover';
import { ExecutorLogo } from './ConversationToolbarMenu';
import { BusyIndicator } from '../components/BusyIndicator';
import { managedSessions, type ManagedSubmoduleStep, type ManagedWorkspaceInventory, type ManagedWorkspaceObservation, type ManagedWorkspaceReview, type ManagedWorkspaceStatus } from '../services/managedSessions';
import { conversationWorkStatus, type ConversationWorkSnapshot } from '../work/conversationActions';
import type { ConversationSelection } from './ConversationProjectList';
import { useConversationDirectory } from './useConversationDirectory';
import { conversationPathKey } from './conversationWorkspaceTarget';
import { readManagedConversationUiState } from './managedConversationUiState';
import './ConversationGitWorkspaces.css';

const inventoryCache = new Map<string, { expires: number; read: Promise<ManagedWorkspaceInventory> }>();

function readInventory(project: string, revision: string) {
  const key = JSON.stringify([project, revision]);
  const existing = inventoryCache.get(key);
  if (existing && existing.expires > Date.now()) return existing.read;
  const read = managedSessions.gitWorkspaces(project);
  if (inventoryCache.size >= 24) inventoryCache.delete(inventoryCache.keys().next().value!);
  inventoryCache.set(key, { expires: Date.now() + 30_000, read });
  void read.catch(() => { if (inventoryCache.get(key)?.read === read) inventoryCache.delete(key); });
  return read;
}

function position(path: string | undefined, rows: ManagedWorkspaceObservation[]) {
  const workspace = conversationPathKey(path);
  return rows.filter(row => {
    const base = conversationPathKey(row.path);
    return workspace === base || workspace.startsWith(base + '/');
  }).sort((left, right) => right.path.length - left.path.length)[0];
}

function activity(row: ManagedWorkspaceObservation, snapshot?: ConversationWorkSnapshot | null, project?: string) {
  const statuses = snapshot?.states.filter(item => (!item.session.project_id || item.session.project_id === project)
    && conversationPathKey(item.session.workspace_ref) === conversationPathKey(row.path))
    .map(conversationWorkStatus);
  return statuses?.find(status => status.lifecycle === 'waiting' || status.lifecycle === 'running')
    ?? statuses?.find(status => status.lifecycle === 'queued' || status.lifecycle === 'unknown');
}

export function ConversationGitWorkspaceButton({ project, revision = '', label, workspace, active = true, snapshot, onSelect, menuPanel }: {
  project: string; revision?: string; label: string; workspace?: string; active?: boolean;
  snapshot?: ConversationWorkSnapshot | null; onSelect: (selection: ConversationSelection) => void;
  menuPanel?: { anchor: HTMLElement; onClose: () => void; onDismiss: () => void };
}) {
  const [inventory, setInventory] = useState<{ project: string; revision: string; value: ManagedWorkspaceInventory }>();
  const [failed, setFailed] = useState(false);
  const [retry, setRetry] = useState(0);
  const [opened, setOpened] = useState(false);
  const trigger = useRef<HTMLButtonElement>(null);
  const statusHeading = useRef<HTMLHeadingElement>(null);
  const statusTitle = useId();
  useEffect(() => { setOpened(false); }, [active, project, workspace]);
  const close = () => { setOpened(false); trigger.current?.focus({ preventScroll: true }); };
  useEffect(() => {
    if (!active || !project) return;
    let canceled = false;
    function load() {
      if (menuPanel) setFailed(false);
      void readInventory(project, revision).then(value => {
        if (!canceled) setInventory({ project, revision, value });
      }).catch(() => { if (!canceled && menuPanel) setFailed(true); });
    }
    load();
    window.addEventListener('focus', load);
    return () => { canceled = true; window.removeEventListener('focus', load); };
  }, [active, project, revision, retry, Boolean(menuPanel)]);
  const data = inventory?.project === project && inventory.revision === revision ? inventory.value : undefined;
  const rows = data?.workspaces ?? [];
  const current = position(workspace, rows);
  const hasWorkspace = Boolean(rows.length && (workspace === undefined || current));
  useEffect(() => { if (menuPanel && !hasWorkspace) statusHeading.current?.focus({ preventScroll: true }); }, [hasWorkspace, Boolean(menuPanel)]);
  if (!active) return null;
  if (menuPanel) return hasWorkspace ? <WorkspaceInventory key={project} project={project} title={label} revision={revision}
    initial={data!} current={current} anchor={menuPanel.anchor} sidebar={false} snapshot={snapshot}
    onClose={menuPanel.onClose} onDismiss={menuPanel.onDismiss} onSelect={selection => { menuPanel.onDismiss(); onSelect(selection); }} />
    : <ConversationDetailsPopover className="conversation-git-popover" anchor={menuPanel.anchor} titleId={statusTitle}
        onClose={menuPanel.onClose} onDismiss={menuPanel.onDismiss}>
      <header className="conversation-git-head">
        <h2 id={statusTitle} ref={statusHeading} tabIndex={-1}>当前工作区</h2>
        <button type="button" className="btn btn-icon" aria-label="关闭工作区" onClick={menuPanel.onClose}><X size={16} aria-hidden="true" /></button>
      </header>
      <p role="status">{failed ? '暂未读取工作区。' : data ? '未找到当前 Git 工作区。' : '正在读取工作区…'}
        {failed ? <button className="btn btn-quiet" type="button" onClick={() => setRetry(value => value + 1)}>重试</button> : null}
      </p>
    </ConversationDetailsPopover>;
  if (!hasWorkspace) return null;
  const activeStatus = current && activity(current, snapshot, project);
  const title = workspace === undefined ? '工作区 · ' + label
    : ['当前工作区', current?.branch, current?.target_branch && '目标 ' + current.target_branch, activeStatus?.statusLabel].filter(Boolean).join(' · ');
  return <>
    <button ref={trigger} className={workspace === undefined ? 'conversation-project-icon conversation-git-trigger' : 'btn btn-icon conversation-git-trigger'}
      type="button" aria-label={workspace === undefined ? title + '（' + rows.length + '）' : title} title={title}
      aria-haspopup="dialog" aria-expanded={opened} onClick={() => setOpened(value => !value)}>
      <GitFork size={15} aria-hidden="true" />
      {workspace === undefined ? <span>{rows.length}{data?.incomplete ? '+' : ''}</span> : null}
      {activeStatus ? <span className="conversation-git-activity" aria-hidden="true" /> : null}
    </button>
    {opened ? <WorkspaceInventory key={project} project={project} title={label} revision={revision} initial={data!} current={current}
      anchor={trigger.current} sidebar={workspace === undefined} snapshot={snapshot} onClose={close} onDismiss={() => setOpened(false)}
      onSelect={selection => { setOpened(false); onSelect(selection); }} /> : null}
  </>;
}

function WorkspaceInventory({ project, title, revision, initial, current, anchor, sidebar, snapshot, onClose, onDismiss, onSelect }: {
  project: string; title: string; revision: string; initial: ManagedWorkspaceInventory; current?: ManagedWorkspaceObservation;
  anchor: HTMLElement | null; sidebar: boolean; snapshot?: ConversationWorkSnapshot | null;
  onClose: () => void; onDismiss: () => void; onSelect: (selection: ConversationSelection) => void;
}) {
  const id = useId();
  const [selected, setSelected] = useState(current?.path);
  const [inventory, setInventory] = useState(initial);
  const row = inventory.workspaces.find(item => item.path === selected);
  const [refresh, setRefresh] = useState(0);
  const [error, setError] = useState(false);
  const [lifecycleIssue, setLifecycleIssue] = useState('');
  const [working, setWorking] = useState(false);
  const [workspaceName, setWorkspaceName] = useState('');
  const [confirmReclaim, setConfirmReclaim] = useState(false);
  const headingRef = useRef<HTMLButtonElement>(null);
  useEffect(() => { headingRef.current?.focus({ preventScroll: true }); }, [selected]);
  const source = inventory.workspaces.find(item => item.main && !item.external);
  async function manage(action: 'create' | 'reclaim' | 'restore' | 'finish-create', workspaceId?: string) {
    setWorking(true);
    setLifecycleIssue('');
    try {
      const ui = readManagedConversationUiState(project);
      const drafts = new Set([...Object.keys(ui.drafts), ...Object.keys(ui.draftFiles || {}),
        ...Object.keys(ui.draftSkills || {}), ...Object.keys(ui.draftDiffComments || {}), ...Object.keys(ui.draftWebComments || {})]);
      const result = action === 'create' && source
        ? await managedSessions.createGitWorkspace(project, source.path, workspaceName.trim())
        : await managedSessions.manageGitWorkspace(action as Exclude<typeof action, 'create'>, project, workspaceId!, [...drafts]);
      setConfirmReclaim(false);
      setWorkspaceName('');
      setSelected(result.state === 'active' ? result.path : undefined);
    } catch (reason) {
      const code = String(reason);
      setLifecycleIssue(code.includes('UNINTEGRATED') ? '工作区还有待合入的提交。'
        : code.includes('OPEN_SESSIONS') ? '工作区仍有关联对话。请先收尾并归档。'
        : code.includes('OCCUPIED') ? '工作区仍有运行、待核对的消息、终端或草稿。'
        : code.includes('SOURCE_DIRTY') ? '工作区还有未提交改动。'
        : code.includes('SUBMODULE_FLOW') ? '含子模块的工作区由子模块流程管理。'
        : '工作区操作未完成。请核对状态后重试。');
    } finally {
      setRefresh(value => value + 1);
      setWorking(false);
    }
  }
  useEffect(() => {
    let canceled = false;
    void managedSessions.gitWorkspaces(project).then(value => {
      if (canceled) return;
      inventoryCache.set(JSON.stringify([project, revision]), { expires: Date.now() + 30_000, read: Promise.resolve(value) });
      setInventory(value);
      setError(false);
    }).catch(() => { if (!canceled) setError(true); });
    return () => { canceled = true; };
  }, [project, revision, refresh]);
  const heading = row ? row.main ? '主工作区' : '独立工作区' : '工作区';
  return <ConversationDetailsPopover className="conversation-git-popover" anchor={anchor} align={sidebar ? 'anchor' : 'header'}
    titleId={id} onClose={onClose} onDismiss={onDismiss}>
    <header>
      {row ? <button ref={headingRef} className="btn btn-icon" type="button" aria-label="返回工作区列表" title="返回工作区列表" onClick={() => { setSelected(undefined); setConfirmReclaim(false); }}><ArrowLeft size={16} aria-hidden="true" /></button> : null}
      <h2 id={id}>{heading}<small>{title}</small></h2>
      <button ref={!row ? headingRef : undefined} className="btn btn-icon" type="button" aria-label="关闭工作区" title="关闭工作区" onClick={onClose}><X size={16} aria-hidden="true" /></button>
    </header>
    <div className="conversation-git-content" aria-busy={working}>
      {error || inventory.incomplete ? <p role="status">部分工作区暂未读取。 <button className="btn btn-quiet" onClick={() => setRefresh(value => value + 1)}>重新读取</button></p> : null}
      {lifecycleIssue ? <p role="alert">{lifecycleIssue}</p> : null}
      {row ? <WorkspaceDetails key={row.path + refresh} project={project} row={row} snapshot={snapshot} onSelect={onSelect} />
        : inventory.workspaces.length ? <ul className="conversation-git-rows">{inventory.workspaces.map(item => {
          const status = activity(item, snapshot, project);
          return <li key={item.path}><button type="button" aria-current={current?.path === item.path ? 'location' : undefined} onClick={() => setSelected(item.path)}>
            {item.main ? <GitBranch size={16} aria-hidden="true" /> : <GitFork size={16} aria-hidden="true" />}
            <span><strong>{item.main ? '主工作区' : item.branch || item.path.split('/').pop()}</strong><small>{item.main && item.branch ? item.branch : item.path}</small></span>
            {status ? <small>{status.statusLabel}</small> : null}<ChevronRight size={14} aria-hidden="true" />
          </button></li>;
        })}</ul> : <p>当前项目没有可读取的 Git 工作区。</p>}
      {!row && source ? <form className="conversation-git-merge-actions" onSubmit={event => { event.preventDefault(); void manage('create'); }}>
        <label>独立工作区名称 <input value={workspaceName} maxLength={60} pattern="[a-zA-Z0-9][a-zA-Z0-9_-]*"
          disabled={working} onChange={event => setWorkspaceName(event.target.value)} /></label>
        <button className="btn" disabled={working || !workspaceName.trim()}>新建工作区</button>
      </form> : null}
      {row?.managed_id && !row.independent_clone ? <section aria-label="回收工作区">
        {confirmReclaim ? <>
          <p>工作区将移入恢复目录，已归档的对话可继续查看。</p>
          <button type="button" className="btn" disabled={working} onClick={() => void manage('reclaim', row.managed_id!)}>确认回收</button>
          <button type="button" className="btn" disabled={working} onClick={() => setConfirmReclaim(false)}>取消</button>
        </> : <button type="button" className="btn" disabled={working} onClick={() => setConfirmReclaim(true)}>回收工作区</button>}
      </section> : null}
      {!row && inventory.recovery?.length ? <section aria-label="工作区恢复">
        <h3>工作区恢复</h3>
        <ul className="conversation-git-rows">{inventory.recovery.map(item => <li key={item.id}>
          <span>{item.branch}</span> <button className="btn" type="button" disabled={working} onClick={() => void manage(
            item.state === 'reclaiming' ? 'reclaim' : item.state === 'creating' ? 'finish-create' : 'restore', item.id)}>
            {item.state === 'reclaiming' ? '继续回收' : item.state === 'creating' ? '核对创建' : '恢复工作区'}
          </button>
        </li>)}</ul>
      </section> : null}
    </div>
  </ConversationDetailsPopover>;
}

function WorkspaceDetails({ project, row, snapshot, onSelect }: {
  project: string; row: ManagedWorkspaceObservation; snapshot?: ConversationWorkSnapshot | null; onSelect: (selection: ConversationSelection) => void;
}) {
  const [observation, setObservation] = useState<ManagedWorkspaceStatus | null>();
  const [retryStatus, setRetryStatus] = useState(0);
  useEffect(() => {
    let canceled = false;
    void managedSessions.gitWorkspaceStatus(project, row.path).then(value => {
      if (!canceled) setObservation(value);
    }).catch(() => { if (!canceled) setObservation(null); });
    return () => { canceled = true; };
  }, [project, row.path, retryStatus]);
  const { catalog, loading, failed, retry, more } = useConversationDirectory({ enabled: true, revision: 0, projectId: project, workspace: row.path, archived: null, limit: 12 });
  const activeStatus = activity(row, snapshot, project);
  return <>
    <div className="conversation-git-path" title={row.path}><Folder size={15} aria-hidden="true" /><span>{row.path}</span></div>
    <dl className="conversation-git-details">
      <dt>分支</dt><dd>{row.branch || '游离 HEAD'}</dd>
      {!row.main ? <><dt>合入目标</dt><dd title={row.target_path ?? undefined}>{row.target_branch ? row.target_branch + ' · 主工作区' : '待确定'}</dd></> : null}
      {row.external || row.locked || row.independent_clone ? <><dt>目录</dt><dd>{[row.independent_clone && '独立克隆', row.external && '外部工作区', row.locked && 'Git 已锁定'].filter(Boolean).join(' · ')}</dd></> : null}
      {activeStatus ? <><dt>对话状态</dt><dd>{activeStatus.statusLabel}</dd></> : null}
      <dt>Git 状态</dt><dd>{observation === undefined ? <span role="status" className="conversation-git-loading"><BusyIndicator size={12} />正在读取…</span> : observation === null ? <>暂未读取 <button type="button" className="btn btn-quiet" onClick={() => { setObservation(undefined); setRetryStatus(value => value + 1); }}>重试</button></>
        : [observation.ahead ? '领先 ' + observation.ahead : '', observation.behind ? '落后 ' + observation.behind : '',
          observation.has_local_changes ? '有未提交改动' : '无普通文件改动', observation.has_submodules ? '含子模块' : '',
          observation.has_submodules === null ? '子模块待核对' : ''].filter(Boolean).join(' · ')}</dd>
    </dl>
    {observation?.has_submodules ? <SubmoduleFlow project={project} workspace={row.path} /> : null}
    {!row.main && row.target_branch ? <WorkspaceIntegration project={project} row={row} /> : null}
    <section className="conversation-git-sessions">
      <h3>关联对话{catalog ? '（' + catalog.total + '）' : ''}</h3>
      {loading && !catalog ? <p role="status">正在读取对话…</p> : null}
      {failed ? <button type="button" className="btn" onClick={retry}>重试读取对话</button> : null}
      {catalog && !catalog.sessions.length && !failed ? <p>暂无关联对话。</p> : null}
      <ul className="conversation-git-rows">{catalog?.sessions.map(session => {
        const summary = catalog.summaries[session.session_id];
        return <li key={session.session_id}><button type="button" onClick={() => onSelect({ session, summary, fromProject: true })}>
          <ExecutorLogo provider={session.runtime_provider} /><span title={summary?.title || '新对话'}>{summary?.title || '新对话'}</span>{summary?.archived ? <small>已归档</small> : null}<ChevronRight size={14} aria-hidden="true" />
        </button></li>;
      })}</ul>
      {catalog?.next_cursor ? <button type="button" className="btn" onClick={more} disabled={loading}>加载更多</button> : null}
    </section>
  </>;
}

const submoduleLabels: Record<ManagedSubmoduleStep['state'], string> = {
  uninitialized: '未初始化', unchanged: '引用未变', staged: '最终提交已暂存到父仓库',
  verified: '已核对发布，待暂存', waiting_for_child: '先处理下级子模块',
  dirty: '子仓库有未提交的改动', publication_required: '待核对发布',
};

function SubmoduleFlow({ project, workspace }: { project: string; workspace: string }) {
  const [steps, setSteps] = useState<ManagedSubmoduleStep[]>();
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  async function load(step?: ManagedSubmoduleStep) {
    setBusy(true);
    setError('');
    try {
      const result = step?.head
        ? await managedSessions.stageGitSubmodule(project, workspace, step.path, step.head)
        : await managedSessions.gitSubmodules(project, workspace);
      setSteps(result.steps);
    } catch (reason) {
      const code = String(reason);
      setError(code.includes('NOT_PUBLISHED') ? '上游分支尚未包含此子仓库提交。'
        : code.includes('BRANCH_REQUIRED') ? '请先切换到跟踪目标分支的子仓库分支。'
        : code.includes('REMOTE') || code.includes('PR_HTTP') ? '暂时无法读取子仓库远端，请核对仓库地址和访问权限。'
        : code.includes('NOT_READY') || code.includes('CHANGED') ? '子模块状态已变化。请重新读取依赖。'
        : '子模块操作未完成。请核对当前状态。');
    } finally { setBusy(false); }
  }
  return <section className="conversation-git-integration" aria-label="子模块依赖">
    <button type="button" className="btn" disabled={busy} onClick={() => void load()}>{steps ? '刷新子模块依赖' : '查看子模块依赖'}</button>
    {error ? <p role="alert">{error}</p> : null}
    {steps?.map(step => <div key={step.path}>
      <code>{step.path}</code>
      <p>{submoduleLabels[step.state]}{step.head ? ' · ' + step.head.slice(0, 12) : ''}</p>
      {step.state === 'verified' || step.state === 'publication_required' ? <button type="button" className="btn"
        disabled={busy} onClick={() => void load(step)}>核对发布并暂存父引用</button> : null}
    </div>)}
  </section>;
}

function WorkspaceIntegration({ project, row }: { project: string; row: ManagedWorkspaceObservation }) {
  const [review, setReview] = useState<ManagedWorkspaceReview>();
  const [method, setMethod] = useState<'squash' | 'merge'>('squash');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [pullTitle, setPullTitle] = useState<string | null>(null);
  const integration = review?.integration;
  const sameSource = integration?.source_head === review?.source_head;
  const partial = Boolean(review && review.reviewed_commit !== review.source_head);
  const integrated = integration?.state === 'integrated' && sameSource
    && (!integration.through_commit || integration.through_commit === review?.reviewed_commit);
  const pending = integration && !['integrated', 'remote_closed'].includes(integration.state);
  const targetChanged = Boolean(pending && !integration.pull_request && review
    && integration.target_head !== review.target_head && integration.prepared !== review.target_head);
  async function act(action: 'review' | 'integrate' | 'resume' | 'reprepare' | 'create-pr' | 'refresh-pr' | 'sync-pr', through?: string) {
    setBusy(true);
    setError('');
    try {
      if (action === 'review') {
        const next = await managedSessions.reviewGitWorkspace(project, row.path, through);
        if (through) setMethod('squash');
        setReview(next);
      }
      else if (review) {
        const next = await (() => {
          switch (action) {
            case 'integrate': return managedSessions.integrateGitWorkspace(project, row.path,
              review.source_head, review.target_head, partial ? 'squash' : method, partial ? review.reviewed_commit : undefined);
            case 'create-pr': return managedSessions.createWorkspacePullRequest(project, row.path,
              review.source_head, review.target_head, pullTitle?.trim() || '');
            case 'refresh-pr': return managedSessions.refreshWorkspacePullRequest(project, row.path);
            case 'sync-pr': return managedSessions.synchronizeWorkspacePullRequest(project, row.path);
            case 'resume': return managedSessions.resumeGitWorkspace(project, row.path);
            case 'reprepare': return managedSessions.reprepareGitWorkspace(project, row.path,
              review.source_head, review.target_head, partial ? 'squash' : method, integration?.through_commit);
          }
        })();
        if (action === 'create-pr') setPullTitle(null);
        setReview(next.state === 'integrated'
          ? await managedSessions.reviewGitWorkspace(project, row.path, next.through_commit)
          : { ...review, integration: next });
      }
    } catch (reason) {
      const code = String(reason);
      setError(code.includes('REVIEW_CHANGED') || code.includes('TARGET_CHANGED') ? '来源或目标分支已变化，请重新审阅。'
        : code.includes('OCCUPIED') ? '工作区仍被占用，待当前操作结束后再继续。'
        : code.includes('RESOLUTION_NOT_STAGED') || code.includes('CONFLICT_REMAINS') ? '请先在冲突目录处理并暂存冲突文件。'
        : code.includes('SUBMODULE_FLOW_REQUIRED') ? '此仓库含子模块，请先处理子仓库。'
        : code.includes('SUBMODULE_NOT_VERIFIED') ? '请先核对变更的子模块并暂存最终发布的提交。'
        : code.includes('PR_SOURCE_NOT_PUBLISHED') ? '请先将审阅的来源提交推送到相同的 GitHub 仓库。'
        : code.includes('PR_AUTH_REQUIRED') ? '请先在设置中授权可访问此仓库的 GitHub 账号。'
        : code.includes('PR_IDENTITY_CHANGED') ? 'GitHub PR 的来源或目标已变化，请核对此 PR。'
        : code.includes('TARGET_PENDING') ? '该目标已有待处理的合入。'
        : 'Git 操作未完成。' + (code.includes('PROJECT_GIT_') ? ' ' + code.split('PROJECT_GIT_').slice(-1)[0] : ''));
    } finally { setBusy(false); }
  }
  return <section className="conversation-git-integration" aria-label="合入审阅">
    <button type="button" className="btn" disabled={busy} onClick={() => void act('review', pending ? integration.through_commit : undefined)}>{review ? '重新审阅差异' : '审阅合入差异'}</button>
    {error ? <p role="alert">{error}</p> : null}
    {review ? <>
      <p>{row.branch || '游离 HEAD'} → {review.target_branch}</p>
      {review.source_dirty ? <p>来源有未提交改动。提交这批改动后可继续合入。</p> : null}
      {review.target_dirty ? <p>目标有本地改动。Git 会保留这些改动，重叠时等待同步。</p> : null}
      {integration?.state === 'integrated' && sameSource
        ? <p role="status">{integration.through_commit ? '部分合入 · 截至 ' + integration.through_commit.slice(0, 12) : '全部合入'} · {integration.prepared?.slice(0, 12)}</p>
        : null}
      {integration?.state === 'integrated' && !sameSource ? <p>此前快照已合入，当前还有新增提交。</p> : null}
      {integration?.state === 'conflict' ? <><p role="status">合入有冲突。请在以下目录解决并暂存冲突。</p><code>{integration.checkout}</code></> : null}
      {integration?.state === 'pending_sync' ? <p role="status">合入提交已生成，主工作区待同步。</p> : null}
      {integration?.state === 'submodules_pending_sync' ? <p role="status">父仓库已合入。请在主工作区同步已初始化的子模块，再核对。</p> : null}
      {integration?.state === 'remote_open' ? <p role="status">PR 待合入</p> : null}
      {integration?.state === 'remote_closed' ? <p role="status">PR 已关闭</p> : null}
      {integration?.state === 'remote_pending_sync' ? <p role="status">PR 已合入 · 主工作区待同步</p> : null}
      {integration?.pull_request ? <a href={integration.pull_request.url} target="_blank" rel="noreferrer">打开 PR #{integration.pull_request.number}</a> : null}
      {integration?.state === 'preparing' || integration?.state === 'needs_commit' ? <p role="status">合入准备中。继续后将核对已有处理结果。</p> : null}
      {!pending && !(!partial && integrated) && review.source_commits.some(commit => commit !== review.source_head) ? <label>合入范围 <select
        disabled={busy} value={partial ? review.reviewed_commit : ''} onChange={event => void act('review', event.target.value || undefined)}>
        <option value="">全部提交</option>
        {review.source_commits.filter(commit => commit !== review.source_head).map(commit =>
          <option key={commit} value={commit}>截至 {commit.slice(0, 12)}</option>)}
      </select></label> : null}
      <pre tabIndex={0} aria-label="Git 差异">{review.diff || '没有文件差异。'}</pre>
      {review.truncated ? <p>差异过长，当前显示前 192 KiB。</p> : null}
      {pending && integration.pull_request ? <div className="conversation-git-merge-actions">
        <button type="button" className="btn" disabled={busy} onClick={() => void act('refresh-pr')}>核对 PR 状态</button>
        {integration.state === 'remote_pending_sync' ? <button type="button" className="btn btn-primary" disabled={busy}
          onClick={() => void act('sync-pr')}>同步主工作区</button> : null}
      </div> : targetChanged ? <button type="button" className="btn btn-primary" disabled={busy || review.truncated || review.source_dirty}
        onClick={() => void act('reprepare')}>按新的目标重新准备</button> : pending ? <button type="button" className="btn btn-primary" disabled={busy} onClick={() => void act('resume')}>
        {integration.state === 'submodules_pending_sync' ? '核对子模块同步' : integration.state === 'pending_sync' ? '同步主工作区' : '继续合入'}
      </button> : !integrated && !review.source_dirty && !review.truncated ? <div className="conversation-git-merge-actions">
        <label>方式 <select disabled={partial} value={partial ? 'squash' : method} onChange={event => setMethod(event.target.value === 'merge' ? 'merge' : 'squash')}>
          <option value="squash">Squash · 归为一次提交</option>
          <option value="merge">Merge · 保留提交记录</option>
        </select></label>
        <button type="button" className="btn btn-primary" disabled={busy} onClick={() => void act('integrate')}>合入 → {review.target_branch}</button>
        {!partial && review.pull_requests && pullTitle === null ? <button type="button" className="btn" disabled={busy}
          onClick={() => setPullTitle(row.branch || '')}>创建草稿 PR</button> : null}
      </div> : null}
      {!pending && !partial && pullTitle !== null ? <div className="conversation-git-merge-actions">
        <label>PR 标题 <input value={pullTitle} maxLength={200} disabled={busy} onChange={event => setPullTitle(event.target.value)} /></label>
        <button type="button" className="btn btn-primary" disabled={busy || !pullTitle.trim()}
          onClick={() => void act('create-pr')}>提交草稿 PR</button>
        <button type="button" className="btn" disabled={busy} onClick={() => setPullTitle(null)}>取消</button>
      </div> : null}
    </> : null}
  </section>;
}

