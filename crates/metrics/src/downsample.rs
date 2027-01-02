//! Reducing a series to a chart's width: Largest-Triangle-Three-Buckets (Steinarsson, 2013)
//! over each run of the series, where a run ends wherever the data stops for more than three
//! steps (the line breaks there, with a row of `None`s). Each kept point carries the envelope
//! (least minimum, greatest maximum) of the points it stands for.

use uniwrt_core::Timestamp;
use uniwrt_model::metric::{Point, Resolution};

/// A series as a chart draws it, in columns; a row of `None`s breaks the line.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Downsampled {
    pub at: Vec<Timestamp>,
    pub avg: Vec<Option<f64>>,
    pub min: Vec<Option<f64>>,
    pub max: Vec<Option<f64>>,
}

impl Downsampled {
    fn push(&mut self, point: Point) {
        self.at.push(point.at);
        self.avg.push(Some(round(point.avg)));
        self.min.push(Some(round(point.min)));
        self.max.push(Some(round(point.max)));
    }

    fn gap(&mut self, at: Timestamp) {
        self.at.push(at);
        self.avg.push(None);
        self.min.push(None);
        self.max.push(None);
    }
}

/// `points`, oldest first and read at `resolution`, reduced to about `width` points. The width
/// bounds the whole drawing, gap markers included; with many short runs some are sampled so
/// their points and the gap markers between them still fit. A width of 2 can't show a gap, so
/// it keeps the newest run.
pub fn downsample(points: &[Point], resolution: Resolution, width: usize) -> Downsampled {
    let max_gap = 3 * resolution.step().as_millis();
    let mut runs = Vec::new();
    let mut start = 0;
    for i in 1..points.len() {
        let gap = points[i].at.as_unix_ms() - points[i - 1].at.as_unix_ms();
        if u128::try_from(gap).unwrap_or(0) > max_gap {
            runs.push(&points[start..i]);
            start = i;
        }
    }
    if start < points.len() {
        runs.push(&points[start..]);
    }
    let width = width.max(2);
    if runs.is_empty() {
        return Downsampled::default();
    }
    // Each shown run needs a point and each break between shown runs a gap marker.
    let selected: Vec<&[Point]> = if 2 * runs.len() - 1 <= width {
        runs
    } else {
        let count = width.div_ceil(2).max(1);
        if count == 1 {
            vec![runs[runs.len() - 1]]
        } else {
            (0..count)
                .map(|i| runs[i * (runs.len() - 1) / (count - 1)])
                .collect()
        }
    };
    let budget = width.saturating_sub(selected.len() - 1).max(selected.len());
    let shares = allocate(&selected, budget);
    let mut out = Downsampled::default();
    for (index, (run, share)) in selected.iter().zip(shares).enumerate() {
        if index > 0 {
            let before = selected[index - 1][selected[index - 1].len() - 1]
                .at
                .as_unix_ms();
            let after = run[0].at.as_unix_ms();
            out.gap(Timestamp::from_unix_ms(before.midpoint(after)));
        }
        lttb(run, share, &mut out);
    }
    out
}

/// Splits `budget` points across `runs`: one each at least, the rest proportional to each run's
/// extra points up to its length.
fn allocate(runs: &[&[Point]], budget: usize) -> Vec<usize> {
    let mut shares = vec![1usize; runs.len()];
    let capacities: Vec<usize> = runs.iter().map(|run| run.len().saturating_sub(1)).collect();
    let total: usize = capacities.iter().sum();
    let remaining = budget.saturating_sub(shares.len()).min(total);
    if remaining == 0 || total == 0 {
        return shares;
    }
    let mut fractional: Vec<(usize, u128)> = capacities
        .iter()
        .enumerate()
        .map(|(i, &capacity)| {
            let part = remaining as u128 * capacity as u128;
            let whole = usize::try_from(part / total as u128).unwrap_or(capacity);
            shares[i] += whole;
            (i, part % total as u128)
        })
        .collect();
    let assigned: usize = shares.iter().sum::<usize>() - runs.len();
    let leftover = remaining - assigned;
    fractional.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    for &(i, _) in fractional.iter().take(leftover) {
        shares[i] += 1;
    }
    shares
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "bucket bounds: non-negative and within the slice"
)]
fn lttb(points: &[Point], threshold: usize, out: &mut Downsampled) {
    if points.is_empty() || threshold == 0 {
        return;
    }
    if points.len() <= threshold {
        for &point in points {
            out.push(point);
        }
        return;
    }
    if threshold == 1 {
        // One column stands for the whole run: keep its newest point with the whole envelope.
        let (mut min, mut max) = (f64::INFINITY, f64::NEG_INFINITY);
        for point in points {
            min = min.min(point.min);
            max = max.max(point.max);
        }
        let last = points[points.len() - 1];
        out.push(Point {
            min: min.min(last.avg),
            max: max.max(last.avg),
            at: last.at,
            avg: last.avg,
        });
        return;
    }
    if threshold == 2 {
        // Two columns stand for the run's two halves, each keeping its whole envelope.
        let mid = points.len() / 2;
        let envelope = |slice: &[Point]| {
            let mut min = f64::INFINITY;
            let mut max = f64::NEG_INFINITY;
            for point in slice {
                min = min.min(point.min);
                max = max.max(point.max);
            }
            (min, max)
        };
        let first = points[0];
        let (min, max) = envelope(&points[..mid]);
        out.push(Point {
            min: min.min(first.avg),
            max: max.max(first.avg),
            ..first
        });
        let last = points[points.len() - 1];
        let (min, max) = envelope(&points[mid..]);
        out.push(Point {
            min: min.min(last.avg),
            max: max.max(last.avg),
            ..last
        });
        return;
    }
    let x = |point: &Point| point.at.as_unix_ms() as f64;
    let last = points.len() - 1;
    // The points between the ends fall into `threshold - 2` buckets of equal size.
    let size = (points.len() - 2) as f64 / (threshold - 2) as f64;
    let bounds = |bucket: usize| {
        let from = (bucket as f64 * size) as usize + 1;
        let to = (((bucket + 1) as f64 * size) as usize + 1).min(last);
        from..to.max(from + 1)
    };
    out.push(points[0]);
    let mut previous = points[0];
    for bucket in 0..threshold - 2 {
        let range = bounds(bucket);
        // The average of the next bucket (the last point, after the last bucket).
        let next = if bucket + 1 < threshold - 2 {
            &points[bounds(bucket + 1)]
        } else {
            &points[last..]
        };
        let n = next.len() as f64;
        let (next_x, next_y) = (
            next.iter().map(x).sum::<f64>() / n,
            next.iter().map(|point| point.avg).sum::<f64>() / n,
        );
        let mut best = range.start;
        let mut best_area = f64::NEG_INFINITY;
        let (mut min, mut max) = (f64::INFINITY, f64::NEG_INFINITY);
        for i in range {
            let point = &points[i];
            min = min.min(point.min);
            max = max.max(point.max);
            let area = ((x(&previous) - next_x) * (point.avg - previous.avg)
                - (x(&previous) - x(point)) * (next_y - previous.avg))
                .abs();
            if area > best_area {
                best_area = area;
                best = i;
            }
        }
        let kept = Point {
            min,
            max,
            ..points[best]
        };
        out.push(kept);
        previous = points[best];
    }
    out.push(points[last]);
}

/// Four significant digits: what a chart can show, in a fraction of the JSON.
#[expect(clippy::cast_possible_truncation, reason = "a decimal exponent")]
fn round(value: f64) -> f64 {
    if value == 0.0 || !value.is_finite() {
        return value;
    }
    let digits = 3 - value.abs().log10().floor() as i32;
    if digits >= 0 {
        let scale = 10f64.powi(digits);
        (value * scale).round() / scale
    } else {
        let scale = 10f64.powi(-digits);
        (value / scale).round() * scale
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use uniwrt_core::Timestamp;
    use uniwrt_model::metric::{Point, Resolution};

    use super::{downsample, round};

    fn series(values: &[f64], every_ms: i64) -> Vec<Point> {
        values
            .iter()
            .enumerate()
            .map(|(i, &value)| {
                Point::raw(
                    Timestamp::from_unix_ms(i64::try_from(i).unwrap() * every_ms),
                    value,
                )
            })
            .collect()
    }

    #[test]
    fn short_series_pass_through() {
        let points = series(&[1.0, 2.0, 3.0], 15_000);
        let out = downsample(&points, Resolution::Raw, 100);
        assert_eq!(out.avg, [Some(1.0), Some(2.0), Some(3.0)]);
        assert_eq!(out.at.len(), 3);
    }

    #[test]
    fn peaks_survive_and_envelopes_cover_what_was_dropped() {
        let mut values = vec![10.0; 1_000];
        values[500] = 90.0;
        values[250] = 1.0;
        let points = series(&values, 15_000);
        let out = downsample(&points, Resolution::Raw, 50);
        assert!(out.at.len() <= 50, "{}", out.at.len());
        assert!(out.avg.contains(&Some(90.0)));
        assert_eq!(
            out.min
                .iter()
                .flatten()
                .copied()
                .fold(f64::INFINITY, f64::min),
            1.0
        );
        assert_eq!(out.at.first(), points.first().map(|point| &point.at));
        assert_eq!(out.at.last(), points.last().map(|point| &point.at));
    }

    #[test]
    fn the_line_breaks_where_the_data_stops() {
        let mut points = series(&[1.0, 2.0, 3.0], 15_000);
        // Ten minutes without data, then two more windows.
        let later = |ms: i64, value| Point::raw(Timestamp::from_unix_ms(630_000 + ms), value);
        points.extend([later(0, 4.0), later(15_000, 5.0)]);
        let out = downsample(&points, Resolution::Raw, 100);
        assert_eq!(
            out.avg,
            [Some(1.0), Some(2.0), Some(3.0), None, Some(4.0), Some(5.0)]
        );
        assert_eq!(out.at[3], Timestamp::from_unix_ms(330_000));
        // Missing a window or two is not a gap.
        let points = series(&[1.0, 2.0], 45_000);
        assert_eq!(downsample(&points, Resolution::Raw, 100).avg.len(), 2);
    }

    #[test]
    fn many_short_runs_share_the_width_with_their_gap_markers() {
        // 100 single-point runs 150 s apart: without budgeting, every run got two points and
        // the chords ignored the gaps.
        let points: Vec<Point> = (0..100_i32)
            .map(|i| {
                Point::raw(
                    Timestamp::from_unix_ms(i64::from(i) * 150_000),
                    f64::from(i),
                )
            })
            .collect();
        let out = downsample(&points, Resolution::Raw, 20);
        assert!(out.at.len() <= 20, "{}", out.at.len());
        assert!(out.avg.contains(&None), "gap markers stay");
        assert_eq!(out.at.len(), out.avg.len());
    }

    #[test]
    fn two_columns_keep_the_envelope_of_both_halves() {
        let points = [
            Point {
                at: Timestamp::from_unix_ms(0),
                min: 8.0,
                avg: 10.0,
                max: 12.0,
            },
            Point {
                at: Timestamp::from_unix_ms(15_000),
                min: 85.0,
                avg: 90.0,
                max: 95.0,
            },
            Point {
                at: Timestamp::from_unix_ms(30_000),
                min: 9.0,
                avg: 10.0,
                max: 11.0,
            },
            Point {
                at: Timestamp::from_unix_ms(45_000),
                min: 2.0,
                avg: 3.0,
                max: 4.0,
            },
        ];
        let out = downsample(&points, Resolution::Raw, 2);
        assert_eq!(out.at.len(), 2);
        assert_eq!(out.max[0], Some(95.0), "the interior peak is kept");
        assert_eq!(out.min[0], Some(8.0));
        assert_eq!(out.min[1], Some(2.0));
        assert_eq!(out.max[1], Some(11.0));
    }

    #[test]
    fn width_two_with_separate_runs_keeps_the_newest_run() {
        let mut points = series(&[1.0, 2.0], 15_000);
        let later = |ms: i64, value| Point::raw(Timestamp::from_unix_ms(630_000 + ms), value);
        points.extend([later(0, 4.0), later(15_000, 5.0)]);
        let out = downsample(&points, Resolution::Raw, 2);
        assert_eq!(out.at.len(), 2);
        assert_eq!(out.avg, [Some(4.0), Some(5.0)]);
        assert_eq!(out.at[0], Timestamp::from_unix_ms(630_000));
        assert_eq!(out.at[1], Timestamp::from_unix_ms(645_000));
    }

    #[test]
    fn values_keep_four_significant_digits() {
        assert_eq!(round(23.333_333), 23.33);
        assert_eq!(round(-92.0), -92.0);
        assert_eq!(round(123_456_789.0), 123_500_000.0);
        assert_eq!(round(0.012_345), 0.012_35);
        assert_eq!(round(0.0), 0.0);
    }

    proptest! {
        #[test]
        fn output_stays_within_the_width_and_in_order(
            values in prop::collection::vec(-1e6f64..1e6, 0..2_000),
            width in 2usize..500,
        ) {
            let points = series(&values, 15_000);
            let out = downsample(&points, Resolution::Raw, width);
            prop_assert!(out.at.len() <= width.max(2));
            prop_assert!(out.at.windows(2).all(|pair| pair[0] < pair[1]));
            prop_assert_eq!(out.at.len(), out.avg.len());
            for ((min, avg), max) in out.min.iter().zip(&out.avg).zip(&out.max) {
                if let (Some(min), Some(avg), Some(max)) = (min, avg, max) {
                    prop_assert!(min <= avg && avg <= max);
                }
            }
        }

        #[test]
        fn many_runs_and_gap_markers_stay_within_the_width(
            runs in prop::collection::vec(prop::collection::vec(-1e6f64..1e6, 1..30), 1..40),
            width in 2usize..200,
        ) {
            let mut points = Vec::new();
            let mut t = 0i64;
            for (index, values) in runs.iter().enumerate() {
                if index > 0 {
                    t += 10 * 15_000;
                }
                for &value in values {
                    points.push(Point::raw(Timestamp::from_unix_ms(t), value));
                    t += 15_000;
                }
            }
            let out = downsample(&points, Resolution::Raw, width);
            prop_assert!(out.at.len() <= width, "{} > {width}", out.at.len());
            prop_assert!(out.at.windows(2).all(|pair| pair[0] < pair[1]));
            prop_assert_eq!(out.at.len(), out.avg.len());
            prop_assert_eq!(out.avg.len(), out.min.len());
            prop_assert_eq!(out.min.len(), out.max.len());
            for ((min, avg), max) in out.min.iter().zip(&out.avg).zip(&out.max) {
                match (min, avg, max) {
                    (Some(min), Some(avg), Some(max)) => {
                        prop_assert!(min <= avg && avg <= max);
                    }
                    (None, None, None) => {}
                    _ => prop_assert!(false, "a gap marker has no value"),
                }
            }
            // When more than one run can be shown, a gap marker separates runs.
            if width >= 3 && runs.len() >= 2 {
                prop_assert!(out.avg.iter().any(Option::is_none));
            }
        }
    }
}
