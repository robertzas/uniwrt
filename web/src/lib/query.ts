import { ApiError } from "./api";

/**
 * A query's data once it succeeded, `undefined` while pending or after an error. Solid Query 6's
 * `query.data` getter throws for an errored query with no data (the usual first-load failure), so
 * read query results through this helper so pages and cards reach their error fallback instead of
 * an <Errored> boundary.
 */
export function safeData<T>(query: {
  readonly isSuccess: boolean;
  readonly data: T | undefined;
}): T | undefined {
  return query.isSuccess ? query.data : undefined;
}

/**
 * A query's retry policy: never retry a 4xx (an `ApiError`; a 400/401/403/404/409/422 says the
 * same thing again), retry other failures up to the library's usual three times.
 */
export function shouldRetry(failureCount: number, error: unknown): boolean {
  if (error instanceof ApiError && error.status >= 400 && error.status < 500) return false;
  return failureCount < 3;
}
