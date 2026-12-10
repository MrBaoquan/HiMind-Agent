import { useEffect, useId, useMemo, useRef, useState } from 'react';
import { Circle, CircleAlert, CircleCheck, Clock3, GitBranch, List, Minus, Play, Plus, ShieldCheck } from 'lucide-react';
import { GRAPH_NODE, layoutMissionGraph } from './missionGraphLayout';
import { missionDeliveryLeaves } from './missionView';
import { taskSpecTopology, type MissionTaskSelection, type MissionWorkbench } from './missionWorkbench';

export function MissionTaskGraph({ model, missionId, selectedId, onSelect, narrow, visible }: {
  model: MissionWorkbench; missionId: string; selectedId: string; onSelect: (value: MissionTaskSelection) => void; narrow: boolean; visible: boolean;
}) {
  const [list, setList] = useState<boolean>();
  const [expanded, setExpanded] = useState(false);
  const [openOnly, setOpenOnly] = useState(false);
  const [focusChoice, setFocusChoice] = useState('');
  const viewKey = 'himind:mission-graph:' + missionId;
  const [savedView] = useState(() => {
    try {
      const saved = JSON.parse(sessionStorage.getItem(viewKey) || 'null');
      if (saved && [saved.zoom, saved.x, saved.y].every(Number.isFinite)) {
        return { zoom: Math.min(1.6, Math.max(.5, saved.zoom)), x: Math.max(0, saved.x), y: Math.max(0, saved.y) };
      }
    } catch { /* The graph remains usable with browser storage disabled. */ }
    return { zoom: 1, x: 0, y: 0 };
  });
  const [zoom, setZoom] = useState(savedView.zoom);
  const [locating, setLocating] = useState('');
  const viewport = useRef<HTMLDivElement>(null);
  const scroll = useRef({ x: savedView.x, y: savedView.y });
  const marker = useId();
  const listMode = list ?? (narrow || model.tasks.length > 100);
  const blockers = [...model.facts.values()].filter(item => item.task.status === 'blocked' && item.upstream.length);
  const liveId = model.tasks.find(task => model.facts.get(task.spec.id)?.live)?.spec.id;
  const firstBlocked = blockers[0];
  const focusId = model.byId.has(focusChoice) ? focusChoice : '';
  // Status updates keep this string, layout, and scroll position stable.
  const topology = JSON.stringify(taskSpecTopology(model.tasks.map(task => task.spec)));
  const diagram = useMemo(() => listMode ? null : layoutMissionGraph(JSON.parse(topology), expanded, expanded ? '' : focusId), [topology, expanded, focusId, listMode]);
  const predecessorIds = new Set<string>();
  const highlightedId = selectedId || focusId || firstBlocked?.task.spec.id || liveId || '';
  const pending = highlightedId ? [highlightedId] : [];
  while (pending.length) {
    const id = pending.pop()!;
    if (predecessorIds.has(id)) continue;
    predecessorIds.add(id);
    pending.push(...(model.byId.get(id)?.spec.depends_on || []));
  }
  const groupByAttempt = new Map(model.deliveries.groups.flatMap(group => group.attempts.map(attempt => [attempt.spec.id, group] as const)));
  const listIds = useMemo(() => {
    if (!listMode || !focusId) return null;
    const children = new Map<string, string[]>();
    for (const { spec } of model.tasks) {
      for (const parent of spec.depends_on) {
        const siblings = children.get(parent) ?? [];
        siblings.push(spec.id);
        children.set(parent, siblings);
      }
    }
    const includes = new Set<string>();
    for (const adjacent of [(id: string) => model.byId.get(id)?.spec.depends_on, (id: string) => children.get(id)]) {
      const visited = new Set<string>();
      const ids = [focusId];
      while (ids.length) {
        const id = ids.pop()!;
        if (visited.has(id)) continue;
        visited.add(id);
        includes.add(id);
        ids.push(...(adjacent(id) ?? []));
      }
    }
    for (const id of [...includes]) {
      for (const attempt of groupByAttempt.get(id)?.attempts || []) includes.add(attempt.spec.id);
    }
    return includes;
  }, [listMode, focusId, model, groupByAttempt]);
  const rootId = (id: string) => expanded ? id : groupByAttempt.get(id)?.root.spec.id || id;
  const focusedRoots = listIds ? new Set([...listIds].map(rootId)) : null;
  const isVisible = (id: string) => !openOnly || (expanded ? !['completed', 'canceled'].includes(model.byId.get(id)?.status || '')
    : !(groupByAttempt.get(id)?.done ?? (model.byId.get(id)?.status === 'completed')));
  const taskName = (id: string) => model.byId.get(id)?.spec.title || id;

  useEffect(() => {
    if (listMode || !visible || !viewport.current) return;
    viewport.current.scrollLeft = scroll.current.x;
    viewport.current.scrollTop = scroll.current.y;
  }, [listMode, visible]);
  useEffect(() => {
    if (!selectedId || !visible) return;
    const element = viewport.current?.querySelector<HTMLElement>('[aria-pressed=true]');
    element?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
  }, [selectedId, visible]);
  useEffect(() => {
    if (!locating || !viewport.current?.getClientRects().length) return;
    const node = viewport.current.querySelector<HTMLElement>('[data-graph-task="' + CSS.escape(locating) + '"]');
    node?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
    node?.focus({ preventScroll: true });
    setLocating('');
  }, [diagram, locating]);

  function saveView(value: number) {
    try { sessionStorage.setItem(viewKey, JSON.stringify({ ...scroll.current, zoom: value })); }
    catch { /* The current canvas still holds local view state. */ }
  }

  function setGraphZoom(value: number) {
    setZoom(value);
    saveView(value);
  }

  function node(id: string, position?: { x: number; y: number }) {
    const group = expanded ? undefined : groupByAttempt.get(id);
    const leaves = group ? missionDeliveryLeaves(group.attempts) : [];
    const display = leaves.find(task => model.facts.get(task.spec.id)?.live)
      || leaves.find(task => task.status !== 'completed') || leaves[leaves.length - 1] || model.byId.get(id);
    if (!display) return null;
    const facts = model.facts.get(display.spec.id)!;
    const { task, label, role, upstream, live } = facts;
    const Icon = live ? (facts.verification ? ShieldCheck : Play)
      : task.status === 'completed' ? CircleCheck : task.status === 'failed' ? CircleAlert
      : task.status === 'blocked' ? GitBranch : task.status === 'running' || task.status === 'awaiting_verification' ? Clock3 : Circle;
    const lineage = groupByAttempt.get(id)?.attempts || [];
    const attemptLabel = lineage.length <= 1 ? '' : expanded
      ? '第 ' + (lineage.indexOf(task) + 1) + ' 次尝试' : lineage.length + ' 次尝试';
    const waiting = task.status === 'blocked' && upstream.length ? '等待 ' + upstream.map(taskName).join('、') : label;
    return <button key={id} type="button" className="mission-graph-node" data-graph-task={id} data-state={live ? 'live' : task.status}
      data-upstream={predecessorIds.has(display.spec.id) && id !== rootId(highlightedId)}
      data-focus-node={rootId(highlightedId) === id}
      aria-pressed={rootId(selectedId) === id}
      title={taskName(id) + ' · ' + waiting}
      style={position ? { left: position.x - GRAPH_NODE.width / 2, top: position.y - GRAPH_NODE.height / 2, ...GRAPH_NODE } : undefined}
      onClick={() => onSelect({ id: display.spec.id })}>
      <Icon size={15} aria-hidden="true" /><strong>{taskName(id)}</strong>
      <small>{waiting}</small><small>{[role, attemptLabel].filter(Boolean).join(' · ')}</small>
    </button>;
  }

  if (!model.tasks.length) return <p className="muted">计划中暂无交付任务。</p>;
  return <div className="mission-graph-panel">
    {firstBlocked ? <section className="mission-graph-blocker" aria-label="当前前置阻塞">
      <strong>{firstBlocked.task.spec.title} 正在等前置验收{blockers.length > 1 ? ' · 共 ' + blockers.length + ' 项任务等待前置' : ''}</strong>
      <div>{firstBlocked.upstream.slice(0, 3).map(id => model.byId.has(id)
        ? <button type="button" className="btn btn-quiet" key={id} onClick={() => onSelect({ id })}>{taskName(id)}</button>
        : <span className="muted" key={id}>缺少记录 {id}</span>)}
        {firstBlocked.upstream.length > 3 ? <span className="muted">另有 {firstBlocked.upstream.length - 3} 项</span> : null}
        <button type="button" className="btn" onClick={() => {
          setOpenOnly(false);
          setFocusChoice(firstBlocked.task.spec.id);
          setLocating(rootId(firstBlocked.task.spec.id));
        }}>聚焦阻塞分支</button>
      </div>
    </section> : null}
    <div className="mission-graph-tools">
      <button type="button" className="btn" onClick={() => setList(!listMode)}>{listMode ? <GitBranch size={15} /> : <List size={15} />}{listMode ? '显示任务图' : '显示列表'}</button>
      {model.deliveries.groups.some(group => group.attempts.length > 1) ? <button type="button" className="btn" aria-pressed={expanded} onClick={() => setExpanded(!expanded)}>{expanded ? '聚合交付' : '展开尝试'}</button> : null}
      <label><input type="checkbox" checked={openOnly} onChange={event => setOpenOnly(event.target.checked)} />只看未完成</label>
      <button type="button" className="btn" disabled={!liveId} onClick={() => {
        if (!liveId) return;
        setFocusChoice('');
        setOpenOnly(false);
        setLocating(rootId(liveId));
        onSelect({ id: liveId });
      }}>定位运行</button>
      {model.tasks.length > 1 ? <select aria-label="仅查看关联任务" value={focusId} onChange={event => setFocusChoice(event.target.value)}>
        <option value="">全部依赖</option>{model.tasks.map(task => <option key={task.spec.id} value={task.spec.id}>{task.spec.title}</option>)}
      </select> : null}
      {!listMode ? <div className="mission-graph-zoom">
        <button type="button" className="btn btn-icon" aria-label="缩小任务图" disabled={zoom <= .5} onClick={() => setGraphZoom(Math.max(.5, zoom - .15))}><Minus size={15} /></button>
        <output>{Math.round(zoom * 100)}%</output>
        <button type="button" className="btn btn-icon" aria-label="放大任务图" disabled={zoom >= 1.6} onClick={() => setGraphZoom(Math.min(1.6, zoom + .15))}><Plus size={15} /></button>
      </div> : null}
    </div>
    {diagram && (diagram.missing.length || diagram.cycles.length || diagram.unresolved.length || diagram.aggregationCycle) ? <details className="mission-graph-warning"><summary>查看计划依赖问题</summary>
      {diagram.missing.map(({ task, dependency }) => <div key={JSON.stringify([task, dependency])}>{taskName(task)}缺少前置任务 <code>{dependency}</code></div>)}
      {diagram.cycles.map(cycle => <div key={JSON.stringify(cycle)}>依赖成环 · {cycle.map(taskName).join('、')}</div>)}
      {diagram.unresolved.map(id => <div key={id}>返工归属待核对 · {taskName(id)}</div>)}
      {diagram.aggregationCycle ? <div>聚合交付跨多个依赖阶段，可展开尝试查看原计划关系。</div> : null}
    </details> : null}
    <div ref={viewport} className={listMode ? 'mission-graph-list' : 'mission-graph-viewport'} aria-label={listMode ? '任务列表' : '任务依赖图'}
      onScroll={event => {
        if (listMode || !visible) return;
        scroll.current = { x: event.currentTarget.scrollLeft, y: event.currentTarget.scrollTop };
        saveView(zoom);
      }}>
      {diagram ? <div className="mission-graph-bounds" style={{ width: diagram.width * zoom, height: diagram.height * zoom }}>
        <div className="mission-graph-positions" style={{ width: diagram.width, height: diagram.height, transform: 'scale(' + zoom + ')' }}>
          <svg width={diagram.width} height={diagram.height} aria-hidden="true">
            <defs><marker id={marker} markerWidth="7" markerHeight="7" refX="6" refY="3.5" orient="auto"><path d="M0 0L7 3.5L0 7z" fill="var(--text-muted)" /></marker></defs>
            {diagram.edges.filter(edge => isVisible(edge.from) && isVisible(edge.to)).map(edge =>
              <polyline key={JSON.stringify([edge.from, edge.to])} data-edge-from={edge.from} data-edge-to={edge.to}
                className={edge.dependencies.some(link => predecessorIds.has(link.from) && predecessorIds.has(link.to)) ? 'is-upstream' : undefined}
                points={edge.points.map(point => point.x + ',' + point.y).join(' ')} markerEnd={'url(#' + marker + ')'} />)}
          </svg>
          {diagram.nodes.filter(item => isVisible(item.id)).map(item => node(item.id, item))}
        </div>
      </div> : model.tasks.filter(task => rootId(task.spec.id) === task.spec.id && isVisible(task.spec.id))
        .filter(task => !focusedRoots || focusedRoots.has(task.spec.id))
        .map(task => node(task.spec.id))}
    </div>
  </div>;
}
