import { useEffect, useRef, useState, type FormEvent } from 'react';
import { ArrowLeft, BookOpen, Copy, Search } from 'lucide-react';
import ReactMarkdown from 'react-markdown';
import remarkGfm from 'remark-gfm';
import { BusyIndicator } from '../components/BusyIndicator';
import { PageHeader } from '../components/Common';
import { helpApi, type HelpDetail, type HelpRendered, type HelpSearchResult, type HelpSummary } from '../services/help';
import { HelpDraftTarget } from './HelpDraftTarget';
import { helpTemplateArguments } from './helpDraft';
import './HelpCenterPage.css';

const statusLabel = (item: HelpSummary) => item.status === 'blocked' ? '需要处理'
  : item.kind === 'task' ? '条件待检查' : '使用手册';
const subjectLabel = (item: HelpSummary) => ({ plugin: '插件', skill: '技能', workflow: '工作流',
  expert: '专家', instruction: '项目规则', asset_pack: '素材包', core: '内置帮助' }[item.subject_kind || item.source_kind]
  || (item.source_kind === 'app' ? '应用' : '扩展'));

export function HelpCenterPage({ source = '', onClearSource, onOpenConversation }: {
  source?: string;
  onClearSource: () => void;
  onOpenConversation: (projectId: string, name: string, path: string) => void;
}) {
  const [kind, setKind] = useState<'task' | 'topic'>('task');
  const [query, setQuery] = useState('');
  const [catalog, setCatalog] = useState<HelpSearchResult>();
  const [selectedId, setSelectedId] = useState('');
  const [detail, setDetail] = useState<HelpDetail>();
  const [issue, setIssue] = useState('');
  const [detailIssue, setDetailIssue] = useState('');
  const [retry, setRetry] = useState(0);
  const [detailRetry, setDetailRetry] = useState(0);
  const [args, setArgs] = useState<Record<string, string>>({});
  const [rendered, setRendered] = useState<HelpRendered>();
  const [renderIssue, setRenderIssue] = useState('');
  const [notice, setNotice] = useState('');
  const [rendering, setRendering] = useState(false);
  const [choosing, setChoosing] = useState(false);
  const [loadingMore, setLoadingMore] = useState(false);
  const [retryingSource, setRetryingSource] = useState('');
  const [detailOpen, setDetailOpen] = useState(false);
  const listRef = useRef<HTMLElement>(null);
  const titleRef = useRef<HTMLHeadingElement>(null);
  const request = useRef(0);
  const catalogRequest = useRef(0);
  useEffect(() => { setDetailOpen(false); }, [source]);
  useEffect(() => {
    if (detailOpen && detail && window.matchMedia('(max-width: 760px)').matches) titleRef.current?.focus();
  }, [detailOpen, detail]);
  useEffect(() => {
    let canceled = false;
    catalogRequest.current += 1;
    setLoadingMore(false);
    setCatalog(undefined); setDetail(undefined); setIssue('');
    const timer = setTimeout(() => {
      void helpApi.search({ query, kind, source, limit: 100 }).then(value => {
        if (canceled) return;
        setCatalog(value);
        setSelectedId(current => value.items.some(item => item.id === current) ? current : value.items[0]?.id || '');
      }).catch(() => { if (!canceled) setIssue('帮助目录读取失败，请重试。'); });
    }, 180);
    return () => { canceled = true; catalogRequest.current += 1; clearTimeout(timer); };
  }, [query, kind, source, retry]);
  const selectedKnown = Boolean(catalog?.items.some(item => item.id === selectedId));
  useEffect(() => {
    let canceled = false;
    request.current += 1;
    setDetail(undefined); setDetailIssue(''); setRendered(undefined); setRenderIssue(''); setNotice(''); setChoosing(false); setRendering(false);
    if (!selectedId || !selectedKnown) return;
    void helpApi.get(selectedId).then(value => {
      if (canceled) return;
      setDetail(value);
      setArgs(Object.fromEntries(Object.entries(value.arguments_schema.properties).map(([key, schema]) => [key,
        schema.default ?? ''])));
    }).catch(() => { if (!canceled) setDetailIssue('指南读取失败，可能已更新或移除。'); });
    return () => { canceled = true; request.current += 1; };
  }, [selectedId, catalog?.generation, detailRetry, selectedKnown]);

  function changeArgument(name: string, value: string) {
    request.current += 1;
    setRendering(false); setArgs(current => ({ ...current, [name]: value }));
    setRendered(undefined); setChoosing(false); setNotice(''); setRenderIssue('');
  }

  async function retryHelpSource(sourceId: string) {
    const revision = catalogRequest.current;
    setRetryingSource(sourceId);
    try {
      const refreshed = await helpApi.search({ query, kind, source: sourceId, limit: 100 });
      if (revision !== catalogRequest.current) return;
      if (catalog && refreshed.generation !== catalog.generation) {
        setRetry(value => value + 1);
        return;
      }
      // The service returns all source issues even for a source-filtered search.
      // Merge only the requested source or unrelated failures get duplicated.
      const refreshedIssues = refreshed.issues.filter(item => item.source_id === sourceId);
      setCatalog(current => {
        if (!current) return current;
        const items = new Map(current.items.map(item => [item.id, item]));
        for (const item of refreshed.items) items.set(item.id, item);
        return {
          ...current,
          items: [...items.values()],
          total: current.total - current.items.filter(item => item.source_id === sourceId).length
            + refreshed.total,
          issues: [
            ...current.issues.filter(item => item.source_id !== sourceId),
            ...refreshedIssues,
          ],
          next_offset: current.next_offset,
        };
      });
    } catch {
      if (revision !== catalogRequest.current) return;
      setCatalog(current => current ? {
        ...current,
        issues: current.issues.map(item => item.source_id === sourceId
          ? { ...item, message: '来源暂时无法读取，请稍后重试。' }
          : item),
      } : current);
    } finally {
      if (revision === catalogRequest.current) setRetryingSource('');
    }
  }

  async function generate(event: FormEvent) {
    event.preventDefault();
    if (!detail || rendering) return;
    const revision = ++request.current;
    setRendering(true); setRenderIssue(''); setNotice('');
    try {
      const value = await helpApi.render(detail.id, helpTemplateArguments(args, detail.arguments_schema.required), detail.content_sha256);
      if (request.current !== revision) return;
      setRendered(value); setChoosing(value.status !== 'blocked');
    } catch {
      if (request.current === revision) setRenderIssue('生成失败，请检查参数；指南更新后需重新读取。');
    } finally { if (request.current === revision) setRendering(false); }
  }

  return <section className="help-center" aria-label="帮助中心">
    <PageHeader title="帮助" actions={<div className="help-toolbar">
      <div className="help-sections" aria-label="帮助分类">
        <button type="button" aria-pressed={kind === 'task'} onClick={() => { setKind('task'); setDetailOpen(false); }}>能做什么</button>
        <button type="button" aria-pressed={kind === 'topic'} onClick={() => { setKind('topic'); setDetailOpen(false); }}>使用手册</button>
      </div>
      <label className="help-search"><Search size={16} aria-hidden="true" /><input aria-label="搜索任务或手册" value={query} onChange={event => { setQuery(event.target.value); setDetailOpen(false); }} placeholder="搜索任务或手册" /></label>
      {source ? <button type="button" className="btn" onClick={onClearSource}><ArrowLeft size={14} />全部来源</button> : null}
    </div>} />
    {issue ? <div role="alert" className="help-issue">{issue}<button type="button" className="btn" onClick={() => setRetry(value => value + 1)}>重新读取</button></div> : null}
    {catalog?.issues.length ? <details className="help-issues"><summary>部分指南未加载（{catalog.issues.length}）</summary>
      {catalog.issues.map(item => <div className="help-source-issue" key={item.source_id}><div><strong>{item.source_name}</strong><span>此来源暂时无法读取指南。</span><details><summary>查看原因</summary><p>{item.message}</p></details></div><button type="button" className="btn" disabled={Boolean(retryingSource)} onClick={() => void retryHelpSource(item.source_id)}>{retryingSource === item.source_id ? '正在读取…' : '重新读取来源'}</button></div>)}
    </details> : null}
    {!catalog && !issue ? <p role="status"><BusyIndicator />正在读取帮助…</p> : null}
    {catalog && !catalog.items.length ? <div className="help-empty" role="status">
      <BookOpen size={22} aria-hidden="true" /><p>{source ? '此来源没有匹配的指南。' : query ? '没有匹配的任务或手册。' : '当前分类没有指南。'}</p>
      {query ? <button type="button" className="btn" onClick={() => setQuery('')}>清除搜索</button> : null}
      {source ? <button type="button" className="btn" onClick={onClearSource}>查看全部来源</button> : null}
    </div> : null}
    {catalog?.items.length ? <div className={`help-workspace${detailOpen ? ' is-detail-open' : ''}`}>
      <nav className="help-list" aria-label="指南列表" ref={listRef}>
        {catalog.items.map(item => <button type="button" className={selectedId === item.id ? 'selected' : ''} key={item.id}
          aria-current={selectedId === item.id ? 'true' : undefined} onClick={() => { setSelectedId(item.id); setDetailOpen(true); }}>
          <strong>{item.title}</strong><span title={item.summary}>{item.summary}</span><small>{item.source_name} · {statusLabel(item)}</small>
        </button>)}
        {catalog.next_offset !== null ? <button type="button" disabled={loadingMore} onClick={async () => {
          const revision = catalogRequest.current;
          setLoadingMore(true);
          try {
            const next = await helpApi.search({ query, kind, source, limit: 100, offset: catalog.next_offset! });
            if (revision !== catalogRequest.current) return;
            if (next.generation !== catalog.generation) { setRetry(value => value + 1); return; }
            setCatalog(current => current?.generation === next.generation ? { ...next, items: [...new Map([...current.items, ...next.items].map(item => [item.id, item])).values()] } : current);
          } catch { if (revision === catalogRequest.current) setIssue('无法读取更多指南，请重试。'); }
          finally { if (revision === catalogRequest.current) setLoadingMore(false); }
        }}>{loadingMore ? '正在读取…' : '更多指南'}</button> : null}
      </nav>
      <article className="help-detail" aria-label="指南详情">
        <div className="help-detail-toolbar">
        <button type="button" className="btn help-back" onClick={() => {
          setDetailOpen(false);
          requestAnimationFrame(() => listRef.current?.querySelector<HTMLButtonElement>('[aria-current="true"]')?.focus());
        }}><ArrowLeft size={14} aria-hidden="true" />返回列表</button>
        {detail ? <div className="help-detail-heading">
          <h2 ref={titleRef} tabIndex={-1}>{detail.title}</h2>
          <small>{detail.source_name} · {subjectLabel(detail)} · v{detail.source_version} · {detail.source_state === 'development' ? '开发来源 · ' : ''}{statusLabel(detail)}</small>
        </div> : null}
        </div>
        {detailIssue ? <div role="alert" className="help-issue">{detailIssue}<button type="button" className="btn" onClick={() => setDetailRetry(value => value + 1)}>重新读取指南</button></div> : null}
        {!detail && !detailIssue ? <p role="status"><BusyIndicator />正在读取指南…</p> : null}
        {detail ? <>
          {detail.question ? <p className="help-detail-question">{detail.question}</p> : null}
          <p className="help-detail-summary">{detail.summary}</p>
          {detail.scenario ? <p className="help-detail-scenario">{detail.scenario}</p> : null}
          {detail.blocked_reasons.length ? <div className="help-issue" role="status"><strong>使用前需要处理</strong><ul>{detail.blocked_reasons.map(reason => <li key={reason}>{reason}</li>)}</ul></div> : null}
          {detail.kind === 'task' ? <section className="help-task" aria-label="任务模板">
            <div className="help-task-context">
              <div><h3>预期结果</h3><p>{detail.expected_result || detail.expected_output}</p></div>
              {detail.prerequisites.length ? <div><h3>前置条件</h3><ul>{detail.prerequisites.map(text => <li key={text}>{text}</li>)}</ul></div> : null}
              {detail.limitations?.length ? <div><h3>限制</h3><ul>{detail.limitations.map(text => <li key={text}>{text}</li>)}</ul></div> : null}
            </div>
            {detail.status !== 'blocked' ? <p className="help-note">已发现所需能力，运行条件与会话权限仍需检查。</p> : null}
            <form onSubmit={event => void generate(event)}>
              {Object.entries(detail.arguments_schema.properties).map(([name, schema]) => <label key={name}>
                {schema.title || name}{detail.arguments_schema.required?.includes(name) ? '（必填）' : ''}
                {schema.enum ? <select value={args[name] ?? ''} required={detail.arguments_schema.required?.includes(name)}
                  onChange={event => changeArgument(name, event.target.value)}>
                  <option value="">请选择</option>{schema.enum.map(value => <option key={value} value={value}>{value}</option>)}
                </select> : <input type={schema.format === 'date' ? 'date' : 'text'} value={args[name] ?? ''}
                  required={detail.arguments_schema.required?.includes(name)} minLength={schema.minLength} maxLength={schema.maxLength ?? 8000}
                  pattern={schema.format === 'date' ? undefined : schema.pattern}
                  onChange={event => changeArgument(name, event.target.value)} />}
              </label>)}
              <button type="submit" className="btn btn-primary" disabled={rendering}>{rendering ? '正在生成…' : '用此模板'}</button>
            </form>
            {renderIssue ? <p role="alert" className="help-issue">{renderIssue}<button type="button" className="btn" onClick={() => setDetailRetry(value => value + 1)}>重新读取指南</button></p> : null}
            {rendered ? <section className="help-preview" aria-label="提示词预览">
              <div className="help-preview-heading"><h3>提示词预览</h3>
              <div className="help-actions">
                <button type="button" className="btn" onClick={async () => {
                  try { await navigator.clipboard.writeText(rendered.text); setNotice('提示词已复制。'); }
                  catch { setNotice('复制失败，请选择上方文字手动复制。'); }
                }}><Copy size={14} />复制提示词</button>
                {!choosing && rendered.status !== 'blocked' ? <button type="button" className="btn" onClick={() => setChoosing(true)}>选择目标对话</button> : null}
              </div></div>
              <textarea aria-label="生成的提示词" value={rendered.text} readOnly rows={6} />
              {rendered.status === 'blocked' ? <p role="status">当前条件未满足，可复制提示词用于排查。</p> : null}
              {notice ? <p role="status">{notice}</p> : null}
            </section> : null}
            {rendered && choosing ? <HelpDraftTarget key={rendered.content_sha256} rendered={rendered}
              requiresExtensionWorkspace={detail.required_capabilities.some(id => id.startsWith('extension.'))}
              validate={() => helpApi.render(detail.id, helpTemplateArguments(args, detail.arguments_schema.required), detail.content_sha256)} onOpenConversation={onOpenConversation} onCancel={() => setChoosing(false)} /> : null}
          </section> : null}
          {detail.kind === 'topic' ? <div className="help-task-context">
            {detail.prerequisites.length ? <div><h3>前置条件</h3><ul>{detail.prerequisites.map(text => <li key={text}>{text}</li>)}</ul></div> : null}
            {detail.limitations?.length ? <div><h3>限制</h3><ul>{detail.limitations.map(text => <li key={text}>{text}</li>)}</ul></div> : null}
            {detail.expected_result ? <div><h3>预期结果</h3><p>{detail.expected_result}</p></div> : null}
          </div> : null}
          <section className="help-markdown" aria-label="使用说明"><h3>使用说明</h3>
            <ReactMarkdown remarkPlugins={[remarkGfm]} skipHtml components={{
              img: ({ alt }) => <span>{alt}</span>,
              a: ({ children }) => <span>{children}</span>,
            }}>{detail.content.replace(/^# [^\n]+\n/, '')}</ReactMarkdown>
          </section>
          <details className="help-technical"><summary>能力与来源</summary>
            <p>{detail.source_id} · 包 {detail.package_sha256?.slice(0, 12) || '不可用'} · 指南 {detail.content_sha256.slice(0, 12)}</p>
            <ul>{detail.required_capabilities.map(id => <li key={id}><code>{id}</code></li>)}</ul>
            <p>调用仍受原有权限与审批约束。</p>
          </details>
        </> : null}
      </article>
    </div> : null}
  </section>;
}
