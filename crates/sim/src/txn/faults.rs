//! Injectable faults and timing for the simulated transaction tool. The default is the happy
//! path the other tests were written against: an apply is `applied` at once and `check` takes
//! any staged file (the sim has no real `uci` to parse it with). Tests opt in to the realistic
//! states and refusals below.

/// Faults and delays for a [`Tool`](super::Tool); all fields default to the permissive happy
/// path (`Default`), except the explicit opt-ins a test sets.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Faults {
    /// Another process holds the tool's lock: every mutating command fails with `busy` and this
    /// message (`status` and the reads still answer).
    pub busy: Option<String>,
    /// Seconds an `apply` spends in `applying` before it starts reloading.
    pub applying_s: u64,
    /// Seconds an `apply` spends in `reloading` before it is `applied`.
    pub reloading_s: u64,
    /// A scheduled `apply +<ms>` stays `reloading` until its countdown ends (and its timer
    /// counts from then, as the real tool does). Off by default so that tests that advance no
    /// node clock still see a scheduled apply reach `applied` at once.
    pub hold_wait: bool,
    /// `check` parses the staged packages with the UCI parser, as the real tool's `uci` does;
    /// by default any staged text is accepted.
    pub validate: bool,
    /// `check` refuses with this message (`invalid`), e.g. a broken configuration.
    pub check: Option<String>,
    /// `apply` fails installing with this message (`failed`), changing nothing.
    pub install: Option<String>,
    /// The reload fails with this message, rolling the transaction back with reason `invalid`
    /// (`invalid` from an immediate `apply`; otherwise the rollback is seen on `status` or
    /// [`Tool::tick`](super::Tool::tick) once the reload is due).
    pub reload: Option<String>,
}
