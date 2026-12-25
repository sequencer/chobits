import { useCallback, useEffect, useRef, useState } from 'react';

export function useTransientValue<T>(
  defaultDurationMs: number,
): readonly [T | null, (value: T, durationMs?: number) => void, () => void] {
  const [value, setValue] = useState<T | null>(null);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const clear = useCallback(() => {
    if (timerRef.current !== null) {
      clearTimeout(timerRef.current);
      timerRef.current = null;
    }
    setValue(null);
  }, []);

  const trigger = useCallback(
    (next: T, durationMs = defaultDurationMs) => {
      if (timerRef.current !== null) clearTimeout(timerRef.current);
      setValue(next);
      timerRef.current = setTimeout(() => {
        timerRef.current = null;
        setValue(null);
      }, durationMs);
    },
    [defaultDurationMs],
  );

  useEffect(
    () => () => {
      if (timerRef.current !== null) {
        clearTimeout(timerRef.current);
        timerRef.current = null;
      }
    },
    [],
  );

  return [value, trigger, clear] as const;
}

export function useSafeTimeout(): {
  schedule: (fn: () => void, ms?: number) => void;
  clear: () => void;
} {
  const timersRef = useRef<Set<ReturnType<typeof setTimeout>>>(new Set());

  const clear = useCallback(() => {
    for (const id of timersRef.current) clearTimeout(id);
    timersRef.current.clear();
  }, []);

  const schedule = useCallback((fn: () => void, ms = 0) => {
    const id = setTimeout(() => {
      timersRef.current.delete(id);
      fn();
    }, ms);
    timersRef.current.add(id);
  }, []);

  useEffect(() => clear, [clear]);

  return { schedule, clear };
}
