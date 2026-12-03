import { useRef } from 'react';
import './PanelSplitter.css';

export function PanelSplitter({ label, controls, width, min, max, defaultWidth, side, onResize, onSave }: {
  label: string;
  controls: string;
  width: number;
  min: number;
  max: number;
  defaultWidth: number;
  side: 'left' | 'right';
  onResize: (width: number) => void;
  onSave: (width: number) => void;
}) {
  const drag = useRef<{ pointer: number; x: number; initial: number; current: number } | null>(null);
  const direction = side === 'left' ? 1 : -1;
  const constrain = (value: number) => Math.max(min, Math.min(max, Math.round(value)));
  return <div className="panel-splitter" role="separator" aria-label={label} aria-controls={controls}
    aria-orientation="vertical" aria-valuemin={min} aria-valuemax={max} aria-valuenow={width}
    aria-valuetext={`${width} 像素`} tabIndex={0} title="拖动调整宽度，双击恢复默认"
    onPointerDown={event => {
      if (event.button !== 0 || drag.current) return;
      event.preventDefault();
      event.currentTarget.focus({ preventScroll: true });
      event.currentTarget.setPointerCapture(event.pointerId);
      event.currentTarget.dataset.dragging = '';
      drag.current = { pointer: event.pointerId, x: event.clientX, initial: width, current: width };
    }}
    onPointerMove={event => {
      const current = drag.current;
      if (!current || current.pointer !== event.pointerId) return;
      current.current = constrain(current.initial + direction * (event.clientX - current.x));
      onResize(current.current);
    }}
    onPointerUp={event => {
      const current = drag.current;
      if (!current || current.pointer !== event.pointerId) return;
      drag.current = null;
      delete event.currentTarget.dataset.dragging;
      if (current.current !== current.initial) onSave(current.current);
    }}
    onLostPointerCapture={event => {
      const current = drag.current;
      if (!current || current.pointer !== event.pointerId) return;
      drag.current = null;
      delete event.currentTarget.dataset.dragging;
      onResize(current.initial);
    }}
    onDoubleClick={() => onSave(constrain(defaultWidth))}
    onKeyDown={event => {
      const current = drag.current;
      if (event.key === 'Escape' && current) {
        event.preventDefault();
        event.stopPropagation();
        event.currentTarget.releasePointerCapture(current.pointer);
        return;
      }
      const step = event.shiftKey ? 32 : 12;
      const value = {
        ArrowLeft: width - direction * step, ArrowRight: width + direction * step,
        Home: min, End: max, Enter: defaultWidth,
      }[event.key];
      if (value === undefined || current) return;
      event.preventDefault();
      onSave(constrain(value));
    }} />;
}
