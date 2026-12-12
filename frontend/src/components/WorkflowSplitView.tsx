import { ArrowLeft } from 'lucide-react';
import { useId, useLayoutEffect, useRef, type CSSProperties, type ReactNode } from 'react';
import { PanelSplitter } from './PanelSplitter';
import { usePanelWidth } from './usePanelWidth';

export function WorkflowSplitView({ children, detailRequested, onReturnToList }: {
  children: [ReactNode, ReactNode];
  detailRequested: boolean;
  onReturnToList: () => void;
}) {
  const listId = useId();
  const pane = usePanelWidth('himind.automation-list.width', { initial: 300, min: 220, max: 440, contentMin: 500 });
  const compact = pane.available > 0 && pane.available < 740;
  const showingDetail = compact && detailRequested;
  const listTrigger = useRef<HTMLElement | null>(null);
  const back = useRef<HTMLButtonElement>(null);
  useLayoutEffect(() => {
    if (showingDetail && listTrigger.current) back.current?.focus({ preventScroll: true });
  }, [showingDetail]);
  const returnToList = () => {
    onReturnToList();
    requestAnimationFrame(() => listTrigger.current?.focus({ preventScroll: true }));
  };
  return <div ref={pane.host} className={`workflow-layout automation-split-view${compact ? ' is-compact' : ''}`}
    style={{ '--automation-list-width': `${pane.width}px` } as CSSProperties}>
    <div id={listId} hidden={showingDetail} className="automation-list-column" onFocusCapture={event => {
      if (event.target instanceof HTMLElement) listTrigger.current = event.target;
    }}>{children[0]}</div>
    {!compact ? <PanelSplitter label="调整自动化列表宽度" controls={listId} width={pane.width} min={220} max={pane.max} defaultWidth={300}
      side="left" onResize={pane.resize} onSave={pane.save} /> : null}
    <div className="automation-detail-column" hidden={compact && !showingDetail} onKeyDown={event => {
      if (showingDetail && event.target === back.current && event.key === 'Escape') returnToList();
    }}>
      {showingDetail ? <button type="button" ref={back} className="btn automation-list-return" onClick={returnToList}>
        <ArrowLeft size={15} aria-hidden="true" />返回列表
      </button> : null}
      {children[1]}
    </div>
  </div>;
}
