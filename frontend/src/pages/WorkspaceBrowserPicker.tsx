import { useEffect, useRef, useState } from 'react';
import { browserElementRegion, capturePoint, captureRegion, type BrowserCapture, type BrowserElement, type BrowserPick, type Point, type Region } from './WorkspaceBrowserCapture';

export function WorkspaceBrowserPicker({ capture, mode, inspect, onPick, onCancel }: {
  capture: BrowserCapture;
  mode: 'region' | 'element';
  inspect: (point: Point) => Promise<BrowserElement | null>;
  onPick: (pick: BrowserPick) => void;
  onCancel: () => void;
}) {
  const target = useRef<HTMLDivElement>(null);
  const drag = useRef<Point | null>(null);
  const hover = useRef<Point | undefined>(undefined);
  const pending = useRef(false);
  const current = useRef(false);
  const locking = useRef(false);
  const [region, setRegion] = useState<Region>();
  const [highlight, setHighlight] = useState<BrowserPick>();
  const [notice, setNotice] = useState('');
  const cancelRef = useRef(onCancel);
  cancelRef.current = onCancel;

  useEffect(() => {
    current.current = true;
    target.current?.focus({ preventScroll: true });
    function cancel(event: KeyboardEvent) {
      if (event.key !== 'Escape' || event.defaultPrevented) return;
      event.preventDefault();
      event.stopPropagation();
      cancelRef.current();
    }
    window.addEventListener('keydown', cancel, true);
    return () => {
      current.current = false;
      window.removeEventListener('keydown', cancel, true);
    };
  }, []);

  async function previewElement(point: Point) {
    hover.current = point;
    if (pending.current || locking.current) return;
    pending.current = true;
    try {
      while (current.current && !locking.current && hover.current) {
        const latest: Point = hover.current;
        const element = await inspect(latest).catch(() => null);
        if (!current.current || locking.current || !hover.current) break;
        const box = browserElementRegion(element);
        setHighlight(element && box ? { element, region: box } : undefined);
        if (hover.current === latest) break;
      }
    } finally { pending.current = false; }
  }

  async function pickElement(point: Point) {
    if (locking.current) return;
    locking.current = true;
    setNotice('');
    try {
      const element = await inspect(point);
      if (!current.current) return;
      const box = browserElementRegion(element);
      if (element && box) onPick({ element, region: box });
      else setNotice('此位置没有可引用的元素。');
    } catch {
      if (current.current) setNotice('页面已变化，请退出后重新选取。');
    } finally { locking.current = false; }
  }

  const rectangle = mode === 'region' ? region : highlight?.region;
  return <div className="managed-preview-picker">
    <div ref={target} className="managed-preview-pick-surface" tabIndex={-1} role="group"
      aria-label={mode === 'region' ? '框选区域画面' : '点选元素画面'}
      onPointerDown={event => {
        if (mode !== 'region' || event.button !== 0) return;
        drag.current = capturePoint(event);
        setNotice('');
        event.currentTarget.setPointerCapture(event.pointerId);
      }}
      onPointerMove={event => {
        const point = capturePoint(event);
        if (mode === 'element') void previewElement(point);
        else if (drag.current) setRegion(captureRegion(drag.current, point));
      }}
      onPointerLeave={() => {
        hover.current = undefined;
        setHighlight(undefined);
      }}
      onPointerCancel={() => { drag.current = null; setRegion(undefined); }}
      onPointerUp={event => {
        if (event.button !== 0) return;
        const point = capturePoint(event);
        if (mode === 'element') {
          void pickElement(point);
        } else if (drag.current) {
          const selected = captureRegion(drag.current, point);
          drag.current = null;
          if (selected.width >= 0.01 && selected.height >= 0.01) onPick({ region: selected });
          else { setRegion(undefined); setNotice('请拖动鼠标，框出要截取的区域。'); }
        }
      }}>
      <div className="managed-preview-picker-image">
        <img src={`data:image/png;base64,${capture.png}`} alt="当前网页可视区" draggable={false} />
        {rectangle ? <span className="conversation-browser-capture-selection" style={{
          left: `${rectangle.x * 100}%`, top: `${rectangle.y * 100}%`,
          width: `${rectangle.width * 100}%`, height: `${rectangle.height * 100}%`,
        }} /> : null}
        {highlight?.element ? <span className="managed-preview-picker-label" style={{
          left: `clamp(0px, ${highlight.region.x * 100}%, calc(100% - 8rem))`,
          top: `clamp(4px, calc(${highlight.region.y * 100}% - 26px), calc(100% - 28px))`,
        }} title={highlight.element.label}>{`<${highlight.element.tag}> ${highlight.element.label}`}</span> : null}
      </div>
    </div>
    <div className="managed-preview-picker-hint">
      <span role="status">{notice || (mode === 'region' ? '拖动框选区域' : '悬停查看元素，点击锁定')}</span>
      <button type="button" className="btn" onClick={onCancel}>退出选取 <kbd>Esc</kbd></button>
    </div>
  </div>;
}
