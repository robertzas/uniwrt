import { createSignal, onSettled } from "solid-js";

/** The time now, in milliseconds, moving on every `intervalMs` while the calling component lives. */
export function createNow(intervalMs = 15_000): () => number {
  const [now, setNow] = createSignal(Date.now());
  onSettled(() => {
    const timer = setInterval(() => setNow(Date.now()), intervalMs);
    return () => clearInterval(timer);
  });
  return now;
}
