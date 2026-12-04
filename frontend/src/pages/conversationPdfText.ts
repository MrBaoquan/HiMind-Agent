import { getDocument, PDFWorker } from 'pdfjs-dist/legacy/build/pdf.mjs';
import workerUrl from 'pdfjs-dist/legacy/build/pdf.worker.min.mjs?url';

export async function readPdfText(file: File, maxLength: number) {
  const data = new Uint8Array(await file.arrayBuffer());
  const port = new Worker(workerUrl, { type: 'module', name: 'conversation-document-text' });
  let worker: PDFWorker | undefined;
  let loading: ReturnType<typeof getDocument> | undefined;
  let timeout: ReturnType<typeof setTimeout> | undefined;
  try {
    worker = PDFWorker.create({ port });
    loading = getDocument({ data, worker, useWasm: false, enableXfa: false, useWorkerFetch: false,
      isOffscreenCanvasSupported: false, stopAtErrors: true, maxImageSize: 24_000_000 });
    const read = async () => {
      const pdf = await loading!.promise.catch(() => { throw new Error('无法读取 PDF，请检查文件是否加密或损坏。'); });
      if (pdf.numPages > 40) throw new Error('一次最多导入 40 页，请先拆分 PDF。');
      const pages: string[] = [];
      let size = 0;
      for (let index = 1; index <= pdf.numPages; index += 1) {
        const page = await pdf.getPage(index);
        try {
          const { items } = await page.getTextContent();
          const text = items.map(item => 'str' in item ? item.str + (item.hasEOL ? '\n' : ' ') : '').join('').trim();
          if (!text) continue;
          const excerpt = `第 ${index} 页\n${text}`;
          size += excerpt.length + 2;
          if (size > maxLength) throw new Error('文档文本超过 12000 字，请分段导入。');
          pages.push(excerpt);
        } finally {
          page.cleanup();
        }
      }
      return { pages: pdf.numPages, text: pages.join('\n\n') };
    };
    return await Promise.race([read(), new Promise<never>((_, reject) => {
      timeout = setTimeout(() => reject(new Error('读取 PDF 超时，请缩小文件后重试。')), 15_000);
    })]);
  } finally {
    clearTimeout(timeout);
    await Promise.race([loading?.destroy().catch(() => undefined), new Promise(resolve => setTimeout(resolve, 250))]);
    worker?.destroy();
    port.terminate();
  }
}
