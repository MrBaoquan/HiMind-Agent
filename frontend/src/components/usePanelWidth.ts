import { useLayoutEffect, useState } from 'react';

export function usePanelWidth<T extends HTMLElement = HTMLDivElement>(key: string, limits: { initial: number; min: number; max: number; contentMin: number }) {
  const [element, setElement] = useState<T | null>(null);
  const [available, setAvailable] = useState(0);
  const [preferred, setPreferred] = useState(() => {
    try {
      const value = Number(localStorage.getItem(key));
      if (Number.isInteger(value) && value >= limits.min && value <= limits.max) return value;
    } catch { /* use the default width */ }
    return limits.initial;
  });
  useLayoutEffect(() => {
    if (!element) return;
    const observer = new ResizeObserver(() => setAvailable(element.clientWidth));
    setAvailable(element.clientWidth);
    observer.observe(element);
    return () => observer.disconnect();
  }, [element]);
  const max = Math.max(limits.min, Math.min(limits.max, available - limits.contentMin));
  return {
    host: setElement, width: Math.min(preferred, max), max, available,
    resize: setPreferred,
    save(width: number) {
      setPreferred(width);
      try { localStorage.setItem(key, String(width)); } catch { /* use window state */ }
    },
  };
}
