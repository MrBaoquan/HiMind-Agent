import { useEffect, useRef, useState } from 'react';

/** Local presentation preferences only; never writes project or execution data. */
export function useNavigationPreference<T>(key: string, normalize: (value: unknown) => T) {
  const read = () => { try { return normalize(JSON.parse(localStorage.getItem(key) || 'null')); } catch { return normalize(null); } };
  const [value, setValue] = useState(read);
  const [error, setError] = useState('');
  const current = useRef(value); current.current = value;
  useEffect(() => {
    const receive = (event: Event) => {
      if (event instanceof StorageEvent && event.key !== key && event.key !== null) return;
      if (event instanceof CustomEvent && event.detail !== key) return;
      const next = read(); current.current = next; setValue(next);
    };
    window.addEventListener('storage', receive);
    window.addEventListener('himind:navigation-preference', receive);
    return () => { window.removeEventListener('storage', receive); window.removeEventListener('himind:navigation-preference', receive); };
  }, [key, normalize]);
  function update(change: T | ((previous: T) => T)) {
    const next = normalize(typeof change === 'function' ? (change as (previous: T) => T)(current.current) : change);
    current.current = next; setValue(next);
    try {
      localStorage.setItem(key, JSON.stringify(next)); setError('');
      window.dispatchEvent(new CustomEvent('himind:navigation-preference', { detail: key }));
    } catch { setError('更改已应用，暂时无法保存本机导航偏好。'); }
  }
  return { value, update, error };
}
