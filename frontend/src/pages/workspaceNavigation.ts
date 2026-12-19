function normalize(path: string) {
  return path.replace(/\\/g, '/').toLowerCase();
}

export function reviewPaths<T extends { path: string }>(all: readonly T[], query: string, selected?: string) {
  const terms = normalize(query).split(/\s+/).filter(Boolean);
  const entries = terms.length ? all.filter(item => {
    const path = normalize(item.path);
    return terms.every(term => path.includes(term));
  }) : all;
  const index = entries.findIndex(item => item.path === selected);
  return { entries, index: index < 0 && entries.length ? 0 : index };
}
