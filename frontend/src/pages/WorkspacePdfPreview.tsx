/// <reference types="vite/client" />
// The desktop WebView still supports older Chromium releases. Use the matched legacy client and worker.
import { getDocument, PDFWorker, type PDFDocumentProxy, type RenderTask } from 'pdfjs-dist/legacy/build/pdf.mjs';
import workerUrl from 'pdfjs-dist/legacy/build/pdf.worker.min.mjs?url';
import { ChevronLeft, ChevronRight } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';

export default function WorkspacePdfPreview({ base64 }: { base64: string }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const [document, setDocument] = useState<PDFDocumentProxy>();
  const [page, setPage] = useState(1);
  const [renderedPage, setRenderedPage] = useState(0);
  const [issue, setIssue] = useState('');
  useEffect(() => {
    let current = true;
    let port: Worker | undefined;
    let worker: PDFWorker | undefined;
    let loading: ReturnType<typeof getDocument> | undefined;
    const fail = () => {
      if (!current) return;
      setIssue('无法打开此 PDF。');
      port?.terminate();
    };
    try {
      port = new Worker(workerUrl, { type: 'module', name: 'conversation-artifact-preview' });
      port.addEventListener('error', fail);
      port.addEventListener('messageerror', fail);
      worker = PDFWorker.create({ port });
      const data = Uint8Array.from(atob(base64), char => char.charCodeAt(0));
      loading = getDocument({
        data, worker, enableXfa: false, useWasm: false, useWorkerFetch: false,
        isOffscreenCanvasSupported: false, stopAtErrors: true, maxImageSize: 24_000_000,
      });
      void loading.promise.then(value => { if (current) setDocument(value); }, fail);
    } catch {
      fail();
    }
    return () => {
      current = false;
      port?.removeEventListener('error', fail);
      port?.removeEventListener('messageerror', fail);
      const dispose = () => {
        worker?.destroy();
        port?.terminate();
      };
      if (loading) {
        // Also terminate when a failed worker can no longer answer teardown.
        const timer = window.setTimeout(dispose, 1000);
        void loading.destroy().catch(() => undefined).finally(() => {
          clearTimeout(timer);
          dispose();
        });
      } else dispose();
    };
  }, [base64]);

  useEffect(() => {
    if (!document || !canvas.current) return;
    const surface = canvas.current;
    let current = true;
    let render: RenderTask | undefined;
    void document.getPage(page).then(async entry => {
      if (!current) return;
      const size = entry.getViewport({ scale: 1 });
      const longestSide = Math.max(size.width, size.height);
      if (!Number.isFinite(longestSide) || longestSide <= 0) throw new Error('Invalid page size');
      const viewport = entry.getViewport({ scale: Math.min(2, 1600 / longestSide) });
      surface.width = Math.max(1, Math.ceil(viewport.width));
      surface.height = Math.max(1, Math.ceil(viewport.height));
      render = entry.render({ canvas: surface, viewport });
      await render.promise;
      if (current) setRenderedPage(page);
    }).catch(() => { if (current) setIssue('无法显示这一页。'); });
    return () => {
      current = false;
      render?.cancel();
    };
  }, [document, page]);

  function navigate(next: number) {
    setIssue('');
    setPage(next);
  }

  return <div className="conversation-workspace-pdf">
    {document ? <div className="conversation-workspace-pdf-controls" aria-label="PDF 页码">
      <button type="button" className="btn btn-icon" aria-label="上一页" title="上一页" disabled={page === 1} onClick={() => navigate(page - 1)}><ChevronLeft size={15} /></button>
      <span>{page} / {document.numPages}</span>
      <button type="button" className="btn btn-icon" aria-label="下一页" title="下一页" disabled={page === document.numPages} onClick={() => navigate(page + 1)}><ChevronRight size={15} /></button>
    </div> : null}
    {issue || renderedPage !== page ? <p className="conversation-workspace-notice" role="status">{issue || '正在读取 PDF…'}</p> : null}
    <canvas hidden={Boolean(issue) || renderedPage !== page} ref={canvas} role="img" aria-label={'PDF 第 ' + page + ' 页'} />
  </div>;
}
