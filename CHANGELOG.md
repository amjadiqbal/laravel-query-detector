# Changelog

## 0.2.0 - 2026-12-24

Features gathered from Laravel Debugbar, Telescope, Rails Bullet, Django nplusone and silk, and Sentry's N+1 detection.

- Slow queries: `QUERY_DETECTOR_SLOW_MS`.
- Query budget per request: `QUERY_DETECTOR_BUDGET`; `expect_queries(range, fut)` for tests.
- Exact duplicates for queries whose values the app made visible (`bind_visible`).
- A fix hint for every repeated query, from the shape of its SQL.
- Strict mode (`QUERY_DETECTOR_STRICT`): findings become a `500` with the report (debug only), like Bullet's `raise`.
- New outputs: `console` (browser devtools), `timing` (`Server-Timing: db;dur=..`), and `header` now also sets `x-query-count` and `x-query-time-ms` on every inspected response.
- Production sampling: `QUERY_DETECTOR_SAMPLE_RATE`. Outside debug mode only `log`, `header` and `timing` run.
- `assert_clean`, `assert_no_slow_queries`, `detect_with(&Rules, ..)`, `rules()`.
- Breaking: `Report` gained `total_micros`, `duplicates`, `slow`, `budget`, `budget_exceeded`; `Repeated` gained `hint`; `Query` gained `values`; `DetectQueries::from_config` takes the debug flag; `x-query-detector` counts all findings.

## 0.1.0 - 2026-12-24

- First release: per-request repeated-query (N+1) detection for Laravel Rust 0.5, outputs alert, log, header and json, `assert_no_repeated_queries` for tests, `scope` for jobs and commands.
