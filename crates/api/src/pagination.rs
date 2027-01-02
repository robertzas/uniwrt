//! Shared pagination helpers: one range check for every `limit` query parameter, and a page
//! helper that asks the store for one extra row so `next` is only emitted when another row
//! actually follows. A page that fills `limit` exactly ends with `next: null`.

use crate::{ApiError, ApiResult};

/// A `limit` from `requested`, or `default` when left out, checked to be `1..=max`.
pub(crate) fn limit(requested: Option<usize>, default: usize, max: usize) -> ApiResult<usize> {
    let limit = requested.unwrap_or(default);
    if !(1..=max).contains(&limit) {
        return Err(ApiError::BadRequest(format!("`limit` is from 1 to {max}")));
    }
    Ok(limit)
}

/// The number of rows to ask the store for: one more than the page, to know whether a further
/// row exists.
pub(crate) fn fetch_limit(limit: usize) -> usize {
    limit.saturating_add(1)
}

/// Cuts `rows` (fetched with [`fetch_limit`]) down to `limit` and builds `next` from the last
/// row kept, only when there is at least one further row.
pub(crate) fn page<T>(
    mut rows: Vec<T>,
    limit: usize,
    cursor: impl FnOnce(&T) -> String,
) -> (Vec<T>, Option<String>) {
    let more = rows.len() > limit;
    rows.truncate(limit);
    let next = if more { rows.last().map(cursor) } else { None };
    (rows, next)
}

#[cfg(test)]
mod tests {
    use super::{fetch_limit, limit, page};

    #[test]
    fn a_full_page_without_a_further_row_has_no_next() {
        // Exactly `limit` rows: no `next` even though the page is full.
        let rows = vec![1, 2, 3];
        let (kept, next) = page(rows, 3, |last| format!("after-{last}"));
        assert_eq!(kept, vec![1, 2, 3]);
        assert_eq!(next, None);

        // One further row: the extra row is dropped and `next` names the last row kept.
        let rows = vec![1, 2, 3, 4];
        let (kept, next) = page(rows, 3, |last| format!("after-{last}"));
        assert_eq!(kept, vec![1, 2, 3]);
        assert_eq!(next.as_deref(), Some("after-3"));

        // Empty page.
        let (kept, next) = page(Vec::<i32>::new(), 3, ToString::to_string);
        assert_eq!(kept, [] as [i32; 0]);
        assert_eq!(next, None);
    }

    #[test]
    fn limits_are_checked_against_one_range() {
        assert_eq!(limit(None, 50, 200).unwrap(), 50);
        assert_eq!(limit(Some(1), 50, 200).unwrap(), 1);
        assert_eq!(limit(Some(200), 50, 200).unwrap(), 200);
        for bad in [0, 201] {
            let err = limit(Some(bad), 50, 200).unwrap_err();
            assert!(matches!(err, crate::ApiError::BadRequest(_)));
        }
        assert_eq!(fetch_limit(1_000), 1_001);
    }
}
