/** Source timestamps support ISO, unix seconds and explicit unix milliseconds. */
export function workTimestamp(value: string) {
  if (/^\d+(\.\d+)?$/.test(value)) return Number(value) * (value.length < 13 ? 1000 : 1);
  if (value.startsWith('unix-ms:')) return Number(value.slice(8)) || 0;
  return Date.parse(value) || 0;
}
