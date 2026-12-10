import { Camera, MousePointer2, ScanLine, X } from 'lucide-react';
import { useId, useRef, useState, type PointerEvent } from 'react';
import { ModalSurface } from '../components/ModalSurface';
import type { BrowserPosition, WebComment } from './conversationReviewComments';

export type BrowserCapture = { png: string; url: string; position?: BrowserPosition };
export type BrowserElement = { tag: string; role: string; label: string; box: [number, number, number, number] };
type Point = { x: number; y: number };
type Region = { x: number; y: number; width: number; height: number };

function position(event: PointerEvent<HTMLDivElement>): Point {
  const box = event.currentTarget.getBoundingClientRect();
  const clamp = (value: number) => Math.min(1, Math.max(0, value));
  return { x: clamp((event.clientX - box.left) / box.width), y: clamp((event.clientY - box.top) / box.height) };
}

function between(start: Point, end: Point): Region {
  return { x: Math.min(start.x, end.x), y: Math.min(start.y, end.y),
    width: Math.abs(start.x - end.x), height: Math.abs(start.y - end.y) };
}

export function WorkspaceBrowserCapture({ capture, onClose, onElement, onAttach, onComment }: {
  capture: BrowserCapture;
  onClose: () => void;
  onElement: (point: Point) => Promise<BrowserElement | null>;
  onAttach?: (image: File) => Promise<boolean>;
  onComment?: (value: Omit<WebComment, 'id'>) => boolean;
}) {
  const heading = useId();
  const image = useRef<HTMLImageElement>(null);
  const drag = useRef<Point | null>(null);
  const [mode, setMode] = useState<'viewport' | 'region' | 'element'>('viewport');
  const [region, setRegion] = useState<Region>();
  const [element, setElement] = useState<BrowserElement>();
  const [text, setText] = useState('');
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState('');
  const [withImage, setWithImage] = useState(Boolean(onAttach));

  function choose(next: typeof mode) {
    setMode(next); setRegion(undefined); setElement(undefined); setNotice('');
  }

  async function add() {
    if ((mode === 'region' || mode === 'element') && !region) return;
    const source = image.current;
    if (!source || !source.complete) return;
    setBusy(true); setNotice('');
    try {
      if (withImage && onAttach) {
        const area = region ?? { x: 0, y: 0, width: 1, height: 1 };
        const w = Math.max(1, Math.round(area.width * source.naturalWidth));
        const h = Math.max(1, Math.round(area.height * source.naturalHeight));
        const canvas = document.createElement('canvas');
        canvas.width = w; canvas.height = h;
        const context = canvas.getContext('2d');
        if (!context) throw new Error('No canvas context');
        context.drawImage(source, Math.round(area.x * source.naturalWidth), Math.round(area.y * source.naturalHeight),
          w, h, 0, 0, w, h);
        const blob = await new Promise<Blob | null>(resolve => canvas.toBlob(resolve, 'image/png'));
        if (!blob || !await onAttach(new File([blob], '网页批注.png', { type: 'image/png' }))) {
          setNotice('截图未能加入草稿。');
          return;
        }
      }
      if (onComment && !onComment({ url: capture.url, text: text.trim() || '请查看截图所示位置。', region, position: capture.position,
        ...(element ? { element: { tag: element.tag, role: element.role, label: element.label } } : {}) })) return;
      onClose();
    } catch {
      setNotice('无法处理这次网页截图。');
    } finally {
      setBusy(false);
    }
  }

  return <ModalSurface className="conversation-browser-capture" titleId={heading} onClose={onClose}>
    <header><h3 id={heading}>网页批注</h3><button type="button" className="btn btn-icon" aria-label="关闭" title="关闭" onClick={onClose}><X size={16} aria-hidden="true" /></button></header>
    <p className="conversation-browser-capture-address" title={capture.url}>{capture.url}</p>
    <div role="group" aria-label="标注方式" className="conversation-browser-capture-options">
      <button type="button" className="btn" aria-pressed={mode === 'viewport'} onClick={() => choose('viewport')}><Camera size={14} />可视区</button>
      <button type="button" className="btn" aria-pressed={mode === 'element'} onClick={() => choose('element')}><MousePointer2 size={14} />点选元素</button>
      <button type="button" className="btn" aria-pressed={mode === 'region'} onClick={() => choose('region')}><ScanLine size={14} />框选区域</button>
    </div>
    <div className="conversation-browser-capture-image" data-select={mode !== 'viewport'}
      onPointerDown={event => {
        if (busy || event.button !== 0 || mode !== 'region') return;
        drag.current = position(event); setRegion(undefined);
        event.currentTarget.setPointerCapture(event.pointerId);
      }}
      onPointerMove={event => { if (drag.current) setRegion(between(drag.current, position(event))); }}
      onPointerCancel={() => { drag.current = null; setRegion(undefined); }}
      onPointerUp={async event => {
        if (busy || event.button !== 0) return;
        if (drag.current) {
          const selected = between(drag.current, position(event));
          drag.current = null;
          setRegion(selected.width >= 0.01 && selected.height >= 0.01 ? selected : undefined);
          return;
        }
        if (mode !== 'element') return;
        setBusy(true); setNotice('');
        try {
          const found = await onElement(position(event));
          if (!found?.box?.every(Number.isFinite)) { setNotice('此位置没有可引用的元素。'); return; }
          const [left, top, width, height] = found.box;
          const x = Math.max(0, left), y = Math.max(0, top);
          const right = Math.min(1, left + width), bottom = Math.min(1, top + height);
          if (right <= x || bottom <= y) return;
          setElement(found); setRegion({ x, y, width: right - x, height: bottom - y });
        } catch { setNotice('页面已变化，请重新截图选择。'); }
        finally { setBusy(false); }
      }}>
      <img ref={image} src={'data:image/png;base64,' + capture.png} alt="当前网页可视区" draggable={false} />
      {region ? <span className="conversation-browser-capture-selection" aria-hidden="true" style={{
        left: `${region.x * 100}%`, top: `${region.y * 100}%`, width: `${region.width * 100}%`, height: `${region.height * 100}%`,
      }} /> : null}
    </div>
    {element ? <p className="conversation-browser-capture-address">&lt;{element.tag}&gt; {element.label}</p> : null}
    <textarea aria-label="网页批注内容" placeholder="描述要调整的问题" rows={2} value={text} maxLength={1200}
      onChange={event => setText(event.target.value)} />
    {notice ? <p role="status">{notice}</p> : null}
    <footer>
      {onAttach ? <label><input type="checkbox" checked={withImage} onChange={event => setWithImage(event.target.checked)} />随消息附上截图</label> : null}
      <button type="button" className="btn btn-primary" disabled={busy || (!withImage && !text.trim()) || mode !== 'viewport' && !region}
        onClick={() => void add()}>加入对话草稿</button>
    </footer>
  </ModalSurface>;
}
