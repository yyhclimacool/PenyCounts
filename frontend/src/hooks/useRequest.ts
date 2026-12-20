import { useEffect, useState } from 'react';

type Loader<T> = (signal: AbortSignal) => Promise<T>;

// Pass a stable service function or useCallback. A changed loader/revision
// invalidates both the displayed result and any in-flight response.
export function useRequest<T>(load: Loader<T>, revision: string | number = 0) {
  const [result, setResult] = useState<{
    load: Loader<T>;
    revision: string | number;
    data?: T;
    failed: boolean;
  }>();
  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    load(signal).then(
      (data) => {
        if (!signal.aborted) setResult({ load, revision, data, failed: false });
      },
      () => {
        if (!signal.aborted) setResult({ load, revision, failed: true });
      },
    );
    return () => controller.abort();
  }, [load, revision]);

  const current = result?.load === load && result.revision === revision ? result : undefined;
  return { data: current?.data, loading: !current, failed: current?.failed ?? false };
}
