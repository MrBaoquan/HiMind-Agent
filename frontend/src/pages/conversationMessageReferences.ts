export type MessageReference = { session_id: string; sequence: number };

export function messageReferenceToken({ session_id, sequence }: MessageReference) {
  return `[消息引用 #${sequence}](himind-message:${session_id}:${sequence})`;
}

export function messageReferences(text: string): Array<MessageReference & { start: number; end: number }> {
  const references = [];
  const pattern = /\[消息引用 #(\d{1,15})\]\(himind-message:(managed:[A-Za-z0-9._-]{1,48}):(\d{1,15})\)/g;
  for (const match of text.matchAll(pattern)) {
    const sequence = Number(match[1]);
    if (match[1] !== match[3] || !Number.isSafeInteger(sequence) || sequence < 1) continue;
    references.push({ session_id: match[2], sequence, start: match.index, end: match.index + match[0].length });
  }
  return references;
}
