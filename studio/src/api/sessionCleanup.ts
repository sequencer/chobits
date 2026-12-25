const sessionCleanupListeners = new Set<() => void>();

export function registerSessionCleanup(cleanup: () => void): () => void {
  sessionCleanupListeners.add(cleanup);
  return () => {
    sessionCleanupListeners.delete(cleanup);
  };
}

export function runSessionCleanups(): void {
  for (const cleanup of sessionCleanupListeners) {
    try {
      cleanup();
    } catch {
      /* ignore cleanup errors */
    }
  }
}
