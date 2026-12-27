import { ApiError } from "./api";

/**
 * A query's retry policy: never retry a 4xx (an `ApiError`; a 400/401/403/404/409/422 says the
 * same thing again), retry other failures up to the library's usual three times.
 */
export function shouldRetry(failureCount: number, error: unknown): boolean {
  if (error instanceof ApiError && error.status >= 400 && error.status < 500) return false;
  return failureCount < 3;
}
