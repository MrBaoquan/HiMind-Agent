import { Camera, MousePointer2, ScanLine, X } from 'lucide-react';
import { useId, useLayoutEffect, useRef, useState, type PointerEvent } from 'react';
import { ModalSurface } from '../components/ModalSurface';
import type { BrowserPosition, WebComment } from './conversationReviewComments';

export type BrowserCapture = { png: string; url: string; position?: BrowserPosition };
export type BrowserElement = { tag: string; role: string; label: string; box: [number, number, number, number] };
export type BrowserCaptureMode = 'viewport' | 'region' | 'element';
export type Point = { x: number; y: number };
export type Region = { x: number; y: number; width: number; height: number };
export type BrowserPick = { region: Region; element?: BrowserElement };

export function capturePoint(event: PointerEvent<HTMLDivElement>): Point {
  const surface = event.currentTarget.getBoundingClientRect();
  const image = event.currentTarget.querySelector('img');
  const imageBox = image?.getBoundingClientRect();
  const naturalWidth = image?.naturalWidth ?? 0;
  const naturalHeight = image?.naturalHeight ?? 0;
  const scale = naturalWidth && naturalHeight && imageBox?.width && imageBox.height
    ? Math.min(imageBox.width / naturalWidth, imageBox.height / naturalHeight) : 0;
  const width = scale ? naturalWidth * scale : imageBox?.width ?? surface.width;
  const height = scale ? naturalHeight * scale : imageBox?.height ?? surface.height;
  const box = imageBox
    ? { left: imageBox.left + (imageBox.width - width) / 2, top: imageBox.top + (imageBox.height - height) / 2, width, height }
    : surface;
  const clamp = (value: number) => Math.min(1, Math.max(0, value));
  return { x: clamp((event.clientX - box.left) / box.width), y: clamp((event.clientY - box.top) / box.height) };
}

export function captureRegion(start: Point, end: Point): Region {
  return { x: Math.min(start.x, end.x), y: Math.min(start.y, end.y),
    width: Math.abs(start.x - end.x), height: Math.abs(start.y - end.y) };
}

export function browserElementRegion(found?: BrowserElement | null): Region | undefined {
  if (!found?.box?.every(Number.isFinite)) return;
  const [left, top, width, height] = found.box;
  const x = Math.max(0, left), y = Math.max(0, top);
  const right = Math.min(1, left + width), bottom = Math.min(1, top + height);
  if (right > x && bottom > y) return { x, y, width: right - x, height: bottom - y };
}

function drawCapture(canvas: HTMLCanvasElement, source: HTMLImageElement, region?: Region) {
  const area = region ?? { x: 0, y: 0, width: 1, height: 1 };
  const x = Math.round(area.x * source.naturalWidth);
  const y = Math.round(area.y * source.naturalHeight);
  canvas.width = Math.max(1, Math.round((area.x + area.width) * source.naturalWidth) - x);
  canvas.height = Math.max(1, Math.round((area.y + area.height) * source.naturalHeight) - y);
  const context = canvas.getContext('2d');
  if (!context) throw new Error('No canvas context');
  context.drawImage(source, x, y, canvas.width, canvas.height, 0, 0, canvas.width, canvas.height);
}

export function WorkspaceBrowserCapture({ capture, selection, onReselect, onClose, onElement, onAttach, onComment }: {
  capture: BrowserCapture;
  selection?: { mode: BrowserCaptureMode; pick?: BrowserPick };
  onReselect?: () => void;
  onClose: () => void;
  onElement: (point: Point) => Promise<BrowserElement | null>;
  onAttach?: (image: File) => Promise<boolean>;
  onComment?: (value: Omit<WebComment, 'id'>) => boolean;
}) {
  const heading = useId();
  const inlinePanel = useRef<HTMLElement>(null);
  const closeRef = useRef(onClose);
  closeRef.current = onClose;
  const image = useRef<HTMLImageElement>(null);
  const crop = useRef<HTMLCanvasElement>(null);
  const drag = useRef<Point | null>(null);
  const [mode, setMode] = useState<BrowserCaptureMode>(selection?.mode ?? 'viewport');
  const [region, setRegion] = useState<Region | undefined>(selection?.pick?.region);
  const [element, setElement] = useState<BrowserElement | undefined>(selection?.pick?.element);
  const [text, setText] = useState('');
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState('');
  const [withImage, setWithImage] = useState(Boolean(onAttach));
  const [imageReady, setImageReady] = useState(false);
  const inline = Boolean(selection);
  const showCrop = inline && Boolean(region);

  useLayoutEffect(() => {
    if (!inline) return;
    inlinePanel.current?.focus({ preventScroll: true });
    const cancel = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || event.defaultPrevented || event.isComposing) return;
      event.preventDefault();
      event.stopPropagation();
      closeRef.current();
    };
    window.addEventListener('keydown', cancel, true);
    return () => window.removeEventListener('keydown', cancel, true);
  }, [inline]);

  function choose(next: typeof mode) {
    setMode(next); setRegion(undefined); setElement(undefined); setNotice('');
  }

  async function add() {
    if ((mode === 'region' || mode === 'element') && !region) return;
    const source = image.current;
    if (!source || !imageReady) return;
    setBusy(true); setNotice('');
    try {
      if (withImage && onAttach) {
        const canvas = crop.current ?? document.createElement('canvas');
        if (!crop.current) drawCapture(canvas, source, region);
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

  const content = <>
    <header><h3 id={heading}>网页批注</h3><button type="button" className="btn btn-icon" aria-label="关闭" title="关闭" onClick={onClose}><X size={16} aria-hidden="true" /></button></header>
    {!selection ? <p className="conversation-browser-capture-address" title={capture.url}>{capture.url}</p> : null}
    {!selection ? <div role="group" aria-label="标注方式" className="conversation-browser-capture-options">
      <button type="button" className="btn" aria-pressed={mode === 'viewport'} onClick={() => choose('viewport')}><Camera size={14} />可视区</button>
      <button type="button" className="btn" aria-pressed={mode === 'element'} onClick={() => choose('element')}><MousePointer2 size={14} />点选元素</button>
      <button type="button" className="btn" aria-pressed={mode === 'region'} onClick={() => choose('region')}><ScanLine size={14} />框选区域</button>
    </div> : onReselect ? <button type="button" className="btn" disabled={busy} onClick={onReselect}>
      {mode === 'region' ? '重新框选' : '重新点选'}</button> : null}
    <div className="conversation-browser-capture-image" data-select={!selection && mode !== 'viewport'}
      onPointerDown={event => {
        if (selection || busy || event.button !== 0 || mode !== 'region') return;
        drag.current = capturePoint(event); setRegion(undefined);
        event.currentTarget.setPointerCapture(event.pointerId);
      }}
      onPointerMove={event => { if (drag.current) setRegion(captureRegion(drag.current, capturePoint(event))); }}
      onPointerCancel={() => { drag.current = null; setRegion(undefined); }}
      onPointerUp={async event => {
        if (selection || busy || event.button !== 0) return;
        if (drag.current) {
          const selected = captureRegion(drag.current, capturePoint(event));
          drag.current = null;
          setRegion(selected.width >= 0.01 && selected.height >= 0.01 ? selected : undefined);
          return;
        }
        if (mode !== 'element') return;
        setBusy(true); setNotice('');
        try {
          const found = await onElement(capturePoint(event));
          const selected = browserElementRegion(found);
          if (!found || !selected) { setNotice('此位置没有可引用的元素。'); return; }
          setElement(found); setRegion(selected);
        } catch { setNotice('页面已变化，请重新截图选择。'); }
        finally { setBusy(false); }
      }}>
      <img ref={image} src={'data:image/png;base64,' + capture.png} alt="当前网页可视区" draggable={false}
        hidden={showCrop} onLoad={event => {
          try {
            if (crop.current) drawCapture(crop.current, event.currentTarget, region);
            setImageReady(true);
          } catch { setNotice('无法预览所选区域。'); }
        }} onError={() => setNotice('无法读取网页截图。')} />
      {showCrop ? <canvas ref={crop} role="img" aria-label="所选区域截图" /> : null}
      {region && !inline ? <span className="conversation-browser-capture-selection" aria-hidden="true" style={{
        left: `${region.x * 100}%`, top: `${region.y * 100}%`, width: `${region.width * 100}%`, height: `${region.height * 100}%`,
      }} /> : null}
    </div>
    {element ? <p className="conversation-browser-capture-address">{`<${element.tag}> ${element.label}`}</p> : null}
    <textarea aria-label="网页批注内容" placeholder="描述要调整的问题" rows={2} value={text} maxLength={1200}
      onChange={event => setText(event.target.value)} />
    {notice ? <p role="status">{notice}</p> : null}
    <footer>
      {onAttach ? <label><input type="checkbox" checked={withImage} onChange={event => setWithImage(event.target.checked)} />随消息附上截图</label> : null}
      <button type="button" className="btn btn-primary" disabled={busy || !imageReady || (!withImage && !text.trim()) || mode !== 'viewport' && !region}
        onClick={() => void add()}>加入对话草稿</button>
    </footer>
  </>;
  return inline ? <section ref={inlinePanel} className="conversation-browser-capture managed-preview-capture"
    tabIndex={-1} aria-labelledby={heading}>{content}</section>
    : <ModalSurface className="conversation-browser-capture" titleId={heading} onClose={onClose}>{content}</ModalSurface>;
}
