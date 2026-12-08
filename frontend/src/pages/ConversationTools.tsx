
import { useEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { BookOpen, Link2, RotateCw, X } from 'lucide-react';
import { BusyIndicator } from '../components/BusyIndicator';
import { ExtensionSearch, matchesExtensionSearch } from '../components/ExtensionSearch';
import { agentApi } from '../services/agentApi';
import { managedSessions, type ManagedConversationTools, type ManagedMcpProbe } from '../services/managedSessions';

const skillDiscovery = {
  discovered: 'Codex 已发现', missing: 'Codex 尚未发现', unknown: '待确认', disabled: '已禁用',
};
const origin: Record<string, string> = { repo: '工作区', user: '用户', system: '内置', admin: '管理员' };
const connection: Record<string, string> = {
  notStarted: '等待加载', starting: '连接中', connected: '已连接', authenticationRequired: '需连接授权',
  failed: '连接失败', cancelled: '已取消', disabled: '已禁用', unknown: '待确认',
};

export function ConversationTools({ sessionId, onManageSkills }: { sessionId: string; onManageSkills?: () => void }) {
  const details = useRef<HTMLDetailsElement>(null);
  const revision = useRef(0);
  const focus = useRef<HTMLElement>(null);
  const panel = useRef<HTMLElement>(null);
  const [report, setReport] = useState<ManagedConversationTools>();
  const [tab, setTab] = useState<'skills' | 'tools'>('skills');
  const [loading, setLoading] = useState(false);
  const [warning, setWarning] = useState('');
  const [target, setTarget] = useState('');
  const [query, setQuery] = useState('');
  const [open, setOpen] = useState(false);
  const [probes, setProbes] = useState<Record<string, ManagedMcpProbe>>({});
  const [checking, setChecking] = useState('');
  const downstream = report?.downstream ?? [];
  const servers = report?.servers ?? [];
  const failed = new Set(servers.filter(server => server.authentication_required || server.state === 'failed').map(server => server.name));
  for (const row of Object.values(probes)) if (row.state === 'failed') failed.add(row.id);
  const pending = (report?.skills.filter(skill => skill.discovery === 'missing').length ?? 0) + failed.size;
  const skills = [...(report?.skills ?? [])].filter(skill =>
    matchesExtensionSearch(query, skill.name, skill.source, origin[skill.scope], skillDiscovery[skill.discovery], ...skill.dependencies))
    .sort((left, right) => Number(right.discovery === 'missing') - Number(left.discovery === 'missing'));
  const visibleServers = servers.filter(server => (!target || server.name === target) &&
    matchesExtensionSearch(query, server.name, connection[server.state], server.recent_call?.tool))
    .sort((left, right) => Number(failed.has(right.name)) - Number(failed.has(left.name)));
  const visibleDownstream = downstream.filter(row => (!target || row.id === target) &&
    matchesExtensionSearch(query, row.id, row.name, connection[probes[row.id]?.state ?? 'unknown']))
    .sort((left, right) => Number(failed.has(right.id)) - Number(failed.has(left.id)));

  useEffect(() => {
    if (open) panel.current?.querySelector('input')?.focus({ preventScroll: true });
  }, [open]);

  useEffect(() => {
    const dismiss = (event: PointerEvent) => {
      if (event.target instanceof Node && !details.current?.contains(event.target) && !panel.current?.contains(event.target) && details.current) {
        details.current.open = false;
        setOpen(false);
      }
    };
    document.addEventListener('pointerdown', dismiss, true);
    return () => {
      revision.current += 1;
      document.removeEventListener('pointerdown', dismiss, true);
    };
  }, []);

  function close() {
    if (details.current) details.current.open = false;
    setOpen(false);
    focus.current?.focus({ preventScroll: true });
  }

  async function read() {
    const request = ++revision.current;
    setLoading(true);
    setWarning('');
    try {
      const value = await managedSessions.conversationTools(sessionId);
      if (revision.current === request) setReport(value);
    } catch {
      if (revision.current === request) {
        setReport(undefined);
        setWarning('无法读取当前执行器，请重试。');
      }
    } finally {
      if (revision.current === request) setLoading(false);
    }
  }

  async function probe(id: string) {
    const request = revision.current;
    setChecking(id);
    setWarning('');
    try {
      const value = await managedSessions.probeConversationTool(sessionId, id);
      if (revision.current === request) setProbes(previous => ({ ...previous, [id]: value }));
    } catch {
      if (revision.current === request) setWarning('未取得本次连接检查结果。');
    } finally {
      setChecking('');
    }
  }

  function openSettings(view: 'skills' | 'tools') {
    if (view === 'skills' && onManageSkills) {
      close();
      onManageSkills();
      return;
    }
    void (view === 'skills'
      ? agentApi.openSettingsWindow('settings', 'tooling', 'skills', undefined, 'skill-sync')
      : agentApi.openSettingsWindow('ai', undefined, undefined, 'mcp'))
      .catch(() => setWarning('无法打开连接管理。'));
  }

  const renderDownstream = (row: ManagedConversationTools['downstream'][number]) => <article key={row.id}>
    <strong>{row.name}</strong><span>{row.enabled ? connection[probes[row.id]?.state ?? 'unknown'] : '已禁用'}</span>
    <small>HiMind 已注册 · 依照工具审批{probes[row.id]?.state === 'connected' ? ` · 探测到 ${probes[row.id].tool_count} 个工具` : ''}</small>
    {row.enabled ? <button className="btn" type="button" disabled={Boolean(checking)} onClick={() => void probe(row.id)}>{checking === row.id ? '正在检查' : '检查连接'}</button> : null}
  </article>;

  return <details ref={details} className="conversation-tools" onToggle={event => {
    setOpen(event.currentTarget.open);
    if (event.currentTarget.open) void read();
  }} onKeyDown={event => {
    if (event.key !== 'Escape' || event.nativeEvent.isComposing || !details.current?.open) return;
    event.stopPropagation();
    event.preventDefault();
    close();
  }}>
    <summary ref={focus} className="btn btn-icon" aria-label="技能与工具" aria-description={pending ? `${pending} 项待处理` : undefined} title="技能与工具">
      <BookOpen size={16} aria-hidden="true" />
      {pending ? <span className="conversation-tools-badge" aria-hidden="true">{Math.min(99, pending)}</span> : null}
    </summary>
    {open ? createPortal(<section className="conversation-tools-panel" ref={panel} aria-label="技能与工具详情">
      <header>
        <strong>技能与工具</strong>
        <button className="btn btn-icon" type="button" aria-label="重新核对" title="重新核对" disabled={loading || Boolean(checking)} onClick={() => void read()}><RotateCw size={14} aria-hidden="true" /></button>
        <button className="btn btn-icon" type="button" aria-label="关闭技能与工具" onClick={close}><X size={14} aria-hidden="true" /></button>
      </header>
      {report ? <div className="conversation-tools-scope">
        <span>Codex{report.executor?.version ? ` · ${report.executor.version}` : ''}{report.executor?.instance ? ` · ${report.executor.instance}` : ''}</span>
        <span title={report.workspace}>{report.workspace}</span>
      </div> : null}
      <ExtensionSearch query={query} onQueryChange={setQuery} label="搜索技能与工具" placeholder="搜索名称、来源或状态" />
      <div className="conversation-tools-tabs segmented-control" role="group" aria-label="核对内容">
        <button className="btn" type="button" aria-pressed={tab === 'skills'} onClick={() => setTab('skills')}>技能</button>
        <button className="btn" type="button" aria-pressed={tab === 'tools'} onClick={() => { setTarget(''); setTab('tools'); }}>MCP 工具</button>
      </div>
      <div className="conversation-tools-results">
      {loading ? <p role="status"><BusyIndicator size={14} />正在核对…</p> : null}
      {warning ? <p role="alert">{warning}</p> : null}
      {tab === 'skills' && report ? <>
        {!report.skills_observed ? <p>当前发现状态待确认。</p> : !report.skills.length ? <p>Codex 在此工作目录未发现可用技能。</p> : null}
        {query.trim() && !skills.length ? <p role="status">没有匹配的技能</p> : null}
        {skills.map((skill, index) => <article key={skill.scope + ':' + skill.name + ':' + index}>
          <strong>{skill.name}</strong><span>{skillDiscovery[skill.discovery]}</span>
          <small title={skill.source ?? undefined}>{[origin[skill.scope] ?? skill.scope, skill.version && `v${skill.version}`, skill.source].filter(Boolean).join(' · ')}</small>
          {skill.dependencies.map(id => <button className="btn" key={id} type="button" onClick={() => { setTarget(id); setQuery(''); setTab('tools'); }}>
            <Link2 size={12} aria-hidden="true" />{downstream.find(row => row.id === id)?.name ?? id}
          </button>)}
        </article>)}
      </> : null}
      {tab === 'tools' && report ? <>
        <p>{report.native_permission === 'restricted' ? '当前会话权限限制原生 MCP 使用。' : '工具权限沿用执行器和连接授权。'}</p>
        {!report.mcp_observed ? <p>会话加载状态待确认。</p> : null}
        {!report.registered_observed ? <p>连接目录读取失败。</p> : null}
        {query.trim() && !visibleServers.length && !visibleDownstream.length ? <p role="status">没有匹配的工具连接</p> : null}
        {target ? <button className="btn btn-quiet" type="button" onClick={() => setTarget('')}>查看全部连接</button> : null}
        {visibleDownstream.filter(row => failed.has(row.id)).map(renderDownstream)}
        {visibleServers.map(server => <article key={server.name}>
          <strong>{server.name}</strong><span>{connection[server.state] ?? '待确认'}</span>
          <small>{server.registration === 'configured' ? '已注册' : '执行器已报告'}
            {server.authentication_required ? ' · 需授权' : ''}
            {server.state === 'connected' && server.tools != null ? ` · 已发现 ${server.tools} 个工具` : ''}</small>
          {server.recent_call ? <small>最近调用 {server.recent_call.tool} · {server.recent_call.state === 'completed' ? '成功' : '失败'}</small> : null}
        </article>)}
        {visibleDownstream.filter(row => !failed.has(row.id)).map(renderDownstream)}
        {target && !servers.some(row => row.name === target) && !downstream.some(row => row.id === target)
          ? <p>{target} · 当前目录未找到，打开连接管理核对。</p> : null}
      </> : null}
      </div>
      <footer><button className="btn btn-quiet" type="button" onClick={() => openSettings(tab)}>{tab === 'skills' ? '管理技能' : '打开连接管理'}</button></footer>
    </section>, document.body) : null}
  </details>;
}

