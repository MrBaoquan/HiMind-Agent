import { ExternalLink, Focus, PanelLeftClose, RotateCw, X } from 'lucide-react';
import { useEffect, useRef, useState, type ReactNode } from 'react';
import { pluginViewBounds, pluginViewHost, type PluginViewState } from '../services/pluginViewHost';

export function PluginViewSurface({ state, active, onState, onClosed, header }: {
  state: PluginViewState; active: boolean; onState: (state: PluginViewState) => void; onClosed: () => void; header?: ReactNode;
}) {
  const viewport = useRef<HTMLDivElement>(null);
  const current = useRef({state, active, onState}); current.current = {state, active, onState};
  const [pending, setPending] = useState(false), [error, setError] = useState('');
  useEffect(() => {
    let disposed = false, running = false, last = '';
    const sync = async () => {
      if (disposed || running) return;
      const {state: saved, active: shown} = current.current;
      if (saved.presentation !== 'embedded') return;
      const bounds = shown ? pluginViewBounds(viewport.current) : null;
      const key = JSON.stringify(bounds);
      if (key === last && saved.visible === Boolean(bounds)) return;
      running = true;
      try {
        const next = await pluginViewHost({action:'place', instance_id:saved.instance_id, bounds});
        last = key;
        if (disposed) await pluginViewHost({action:'place',instance_id:saved.instance_id,bounds:null});
        else if (current.current.state.presentation === next.presentation) current.current.onState(next);
      } catch { /* Transitions can be busy; retry the latest geometry. */ }
      finally { running = false; }
    };
    const resize = new ResizeObserver(() => { void sync(); });
    if (viewport.current) resize.observe(viewport.current);
    const mutation = new MutationObserver(() => { void sync(); });
    mutation.observe(document.body,{subtree:true,childList:true,attributes:true,attributeFilter:['open','hidden','class','style']});
    const timer = setInterval(() => { void sync(); },180);
    void sync();
    return () => { disposed = true; resize.disconnect(); mutation.disconnect(); clearInterval(timer); void pluginViewHost({action:'place',instance_id:state.instance_id,bounds:null}).catch(() => {}); };
  },[state.instance_id,state.presentation]);

  async function run(action: 'attach' | 'detach' | 'focus' | 'reload' | 'close') {
    if (pending) return;
    setPending(true); setError('');
    try {
      const next = await pluginViewHost({action,instance_id:state.instance_id});
      if (action === 'close') onClosed(); else onState(next);
    } catch (cause) {
      setError(String(cause).includes('PLUGIN_VIEW_DIRTY') ? '请先保存当前更改' : '操作未完成，请重试');
    } finally { setPending(false); }
  }
  const detached = state.presentation === 'detached';
  const buttons = <div className="plugin-view-controls" role="group" aria-label="应用视图操作">
    {state.supported.includes('embedded') ? <button type="button" title={detached ? '收回主窗口' : '在独立窗口打开'} aria-label={detached ? '收回主窗口' : '在独立窗口打开'} disabled={pending} onClick={() => { void run(detached ? 'attach' : 'detach'); }}>{detached ? <PanelLeftClose size={18} /> : <ExternalLink size={18} />}</button> : null}
    <button type="button" title="刷新应用" aria-label="刷新应用" disabled={pending || state.dirty} onClick={() => { void run('reload'); }}><RotateCw size={18} /></button>
    <button type="button" title="关闭应用" aria-label="关闭应用" disabled={pending} onClick={() => { void run('close'); }}><X size={18} /></button>
  </div>;
  return <section className="plugin-view-surface" data-presentation={state.presentation} aria-busy={pending}>
    <header className="region-content-heading">{header}<div className="plugin-view-toolbar">{state.dirty ? <span className="plugin-view-dirty" title="未保存" aria-label="未保存" /> : null}{buttons}</div></header>
    {error ? <p className="plugin-view-error" role="status">{error}</p> : null}
    <div className="plugin-view-viewport" ref={viewport} data-plugin-viewport>
      {detached ? <div className="plugin-view-detached"><button type="button" title="聚焦应用" aria-label="聚焦应用" disabled={pending} onClick={() => { void run('focus'); }}><Focus size={28} /></button></div> : null}
    </div>
  </section>;
}
