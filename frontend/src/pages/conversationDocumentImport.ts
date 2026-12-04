const maxDocumentBytes = 4 * 1024 * 1024;
const maxTextLength = 12_000;

export function isConversationDocument(file: File) {
  return /\.(pdf|txt|md|log|csv)$/i.test(file.name);
}

export async function readConversationDocument(file: File): Promise<string> {
  if (!isConversationDocument(file)) throw new Error('请选择 PDF 或纯文本文件。');
  if (!file.size) throw new Error('文件为空。');
  if (file.size > maxDocumentBytes) throw new Error('文件需小于 4 MiB。');
  const name = file.name.replace(/[\r\n\u0000-\u001f]/g, ' ').slice(0, 160);
  const pdf = /\.pdf$/i.test(file.name);
  const { text, pages } = pdf
    ? await import('./conversationPdfText').then(module => module.readPdfText(file, maxTextLength))
    : { text: await readPlainText(file), pages: undefined };
  const content = text.trim();
  if (!content) throw new Error(pdf ? 'PDF 中没有可读取的文本。' : '文件中没有文本。');
  if (content.length > maxTextLength) throw new Error('文档文本超过 12000 字，请分段导入。');
  return ['附件摘录 · ' + name + (pages ? ` · ${pages} 页` : ''), content].join('\n');
}

async function readPlainText(file: File) {
  try {
    const text = new TextDecoder('utf-8', { fatal: true }).decode(await file.arrayBuffer());
    if (text.includes('\0')) throw new Error('Binary file');
    return text;
  } catch {
    throw new Error('无法读取文件内容，请选择 UTF-8 纯文本。');
  }
}
