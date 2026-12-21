//! Shared by the isolated workspace and integration timing fixtures.
use std::time::Duration;

pub struct ResultRow {
    pub median: Duration,
    pub max: Duration,
    pub over: bool,
}

pub fn assess<const N: usize>(mut times: [Duration; N], limit: Duration) -> ResultRow {
    const { assert!(N >= 3 && N % 2 == 1) };
    times.sort_unstable();
    let median = times[N / 2];
    ResultRow {
        median,
        max: times[N - 1],
        over: median > limit,
    }
}

/// Opt in only for serial release runs. Shared runners report overruns for
/// review. A dedicated machine can enforce its limits separately from tests.
pub fn report<const N: usize>(name: &str, times: [Duration; N], windows_ms: u64, mac_ms: u64) {
    let Some(mode) = std::env::var_os("RUSTIDE_EDITOR_BUDGETS") else {
        return;
    };
    assert!(
        mode == "report" || mode == "check",
        "expected report or check"
    );
    if cfg!(debug_assertions) {
        panic!("measure release builds only");
    }
    let (host, limit) = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => ("windows-x64", windows_ms),
        ("macos", "aarch64") => ("macos-arm64", mac_ms),
        _ => panic!("no editor baseline for this platform"),
    };
    let row = assess(times, Duration::from_millis(limit));
    let status = if row.over { "review" } else { "pass" };
    eprintln!(
        "editor_budget host={host} metric={name} n={N} median_ns={} max_ns={} limit_ms={limit} status={status}",
        row.median.as_nanos(),
        row.max.as_nanos(),
    );
    if row.over {
        eprintln!(
            "::warning::{name} median {:?} exceeded {limit} ms on {host}",
            row.median
        );
        assert!(mode != "check", "editor budget exceeded for {name}");
    }
}
