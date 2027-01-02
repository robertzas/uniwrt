/**
 * Runs `fn` every `ms` while the page is visible; no timer runs while it is hidden, and becoming
 * visible again runs `fn` at once. Returns the cleanup that stops it.
 */
export function visibleInterval(
  fn: () => void,
  ms: number,
  options?: { immediate?: boolean },
): () => void {
  let timer: ReturnType<typeof setInterval> | undefined;
  const start = () => {
    clearInterval(timer);
    timer = undefined;
    if (document.hidden) return;
    timer = setInterval(() => {
      if (!document.hidden) fn();
    }, ms);
  };
  const onVisibility = () => {
    if (document.hidden) {
      clearInterval(timer);
      timer = undefined;
    } else {
      fn();
      start();
    }
  };
  if (!document.hidden) {
    if (options?.immediate) fn();
    start();
  }
  document.addEventListener("visibilitychange", onVisibility);
  return () => {
    clearInterval(timer);
    document.removeEventListener("visibilitychange", onVisibility);
  };
}
