# laravel-query-detector

[![crates.io](https://img.shields.io/crates/v/laravel-query-detector.svg)](https://crates.io/crates/laravel-query-detector)
[![docs.rs](https://docs.rs/laravel-query-detector/badge.svg)](https://docs.rs/laravel-query-detector)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE-MIT)

Find N+1, duplicate and slow queries in [Laravel Rust](https://laravel.com/rust) apps. The detector
reports any query that runs again and again **from the same line of code** in one request, job or
test, tells you how to fix it, and can fail your tests or CI when a page goes over its query budget.

This is a community port of [beyondcode/laravel-query-detector](https://github.com/beyondcode/laravel-query-detector)
by Beyond Code (MIT). It is not affiliated with Laravel or Beyond Code.

## Why you still need it in Laravel Rust

Laravel Rust never lazy-loads relationships, so `$post->author` style N+1 can't happen there. The
same cost still appears when code queries inside a loop:

- `post.comments().get()` for each post;
- `User::query().filter(User::id.eq(id)).first()` for each row;
- `user.load(..)` for each model;
- a `db::query!` inside a `for`.

The framework doesn't warn about any of these. The detector does.

## Install

```sh
cargo add laravel-query-detector                                   # PostgreSQL (the skeleton default)
cargo add laravel-query-detector --no-default-features -F sqlite   # or -F mysql
```

Pick the feature for your database driver: `postgres` (default), `mysql` (MySQL and MariaDB) or `sqlite`.
Laravel Rust needs at least one driver turned on.

```rust
// src/app.rs
Application::configure()
    .with_providers(|providers| {
        providers.add(laravel_query_detector::QueryDetectorServiceProvider);
    })
```

That's all. The detector runs while `APP_DEBUG=true`. When a page runs the same query more than
once from one place, a box at the bottom of the page lists it, and a warning goes to the log:

```text
1 repeated query found (6 queries in total):
  5x at src/http/handlers/posts.rs:21:14: SELECT * FROM "users" WHERE "id" = ?
    fix: Each row looks up one `users` by id: collect the ids and load them in one query
         (`filter(..id.is_in(ids))`), or eager load the relation with `.with(..)`.
```

## Configuration

| Variable | Default | Meaning |
|---|---|---|
| `QUERY_DETECTOR_ENABLED` | the value of `APP_DEBUG` | `true` or `false` |
| `QUERY_DETECTOR_THRESHOLD` | `1` | Report a query when it runs **more than** this many times from one call site |
| `QUERY_DETECTOR_SLOW_MS` | `0` (off) | Report each query slower than this many milliseconds |
| `QUERY_DETECTOR_BUDGET` | `0` (off) | Report a request that runs more queries than this |
| `QUERY_DETECTOR_OUTPUT` | `alert,log` | Any of `alert` (box on HTML pages), `log` (`tracing` warning, target `query_detector`), `header` (`x-query-count`, `x-query-time-ms`, and `x-query-detector: <findings>`), `json` (a `query_detector` field in JSON object responses), `console` (`console.warn` in browser devtools), `timing` (`Server-Timing: db;dur=..`) |
| `QUERY_DETECTOR_STRICT` | `false` | Answer any request with findings with a `500` and the report, so a test or a click-through fails loudly (debug mode only) |
| `QUERY_DETECTOR_SAMPLE_RATE` | `1.0` | Share of requests to inspect, `0.0` to `1.0` |
| `QUERY_DETECTOR_EXCEPT` | none | `\|`-separated text. A query is ignored when its SQL or its `file:line` contains any of it, e.g. `src/reports/export.rs\|FROM "settings"` |

What the detector reports:

- **Repeated queries (N+1):** the same SQL from the same call site more than `THRESHOLD` times, each with a fix hint.
- **Exact duplicates:** the same SQL with the same values. Only for queries whose values the app
  bound with `bind_visible`; the detector never reads hidden values.
- **Slow queries:** slower than `SLOW_MS`.
- **Budget:** more than `BUDGET` queries in one request.

### In production

Set `QUERY_DETECTOR_ENABLED=true` with `APP_DEBUG=false` to watch production traffic. Outside debug
mode the detector never changes a response body: only `log`, `header` and `timing` run, and strict
mode is off. Use `QUERY_DETECTOR_SAMPLE_RATE=0.05` to inspect one request in twenty.


## In tests and CI

```rust
use laravel_query_detector::{assert_clean, assert_no_repeated_queries, expect_queries};

#[laravel::test(app = app::testing::create)]
async fn the_feed_stays_fast(_app: Application) {
    assert_no_repeated_queries(load_feed()).await; // fails on any N+1, with fix hints
    expect_queries(..=3, load_feed()).await;       // a query budget for this code path
    assert_clean(load_feed()).await;               // every configured rule at once
}
```

Also available: `assert_no_slow_queries(limit, fut)`, `detect(threshold, fut)` and
`detect_with(&Rules { .. }, fut)` to inspect the `Report` yourself, and `collect(fut)` for the raw
queries. For whole-request checks, set `QUERY_DETECTOR_STRICT=true` in `src/testing.rs`: every
HTTP test that hits an N+1 then gets a `500` with the report.

The provider must be registered in the test app (it is if `src/app.rs` registers it).

## Jobs, commands and scheduled tasks

These run outside HTTP middleware. Wrap the body in `scope` to log the same findings:

```rust
laravel_query_detector::scope(async {
    send_digest_emails().await
}).await
```

Queries are counted per Tokio task. Work moved to another task with `tokio::spawn` doesn't count
toward the request that spawned it.

## How it works

The provider registers a listener with `db::listen`. Each query's `location` is the line that
built it. While a request runs, the middleware collects its queries. It then groups them by call
site and SQL (whitespace collapsed, `IN (?, ?, ?)` folded to `IN (?)`, `$1` shown as `?`). A group
bigger than the threshold is reported. `BEGIN`, `COMMIT` and savepoints are left out. Bound values
are never read, so passwords and tokens stay out of reports.

## Compared with the PHP original and other tools

v0.2 takes the useful parts of the best-known query tools. The full matrix is in the
repository's research notes.

| | beyondcode/laravel-query-detector (PHP) | Others that have it | laravel-query-detector (Rust) |
|---|---|---|---|
| N+1 detection | lazy-loaded relations | Bullet, nplusone, Sentry | same SQL from the same call site, so it covers relations, `find` and raw `db::query!` in loops |
| Exact duplicates | no | Laravel Debugbar | yes (values the app made visible) |
| Slow queries | no | Telescope, silk, Debugbar | `QUERY_DETECTOR_SLOW_MS` |
| Query budget | no | django `assertNumQueries` | `QUERY_DETECTOR_BUDGET`, `expect_queries(..=n, fut)` |
| Fix hint | generic | Bullet ("add includes") | per query, from the SQL shape |
| Fail tests / CI | no | Bullet `raise`, nplusone raise | `assert_*` helpers and `QUERY_DETECTOR_STRICT` |
| HTML alert / log / JSON field | yes | Bullet, Debugbar | yes |
| Browser console | yes | Bullet | `console` output |
| Headers / Server-Timing | no | — | `x-query-count`, `x-query-time-ms`, `Server-Timing` |
| Production sampling | no | Sentry, silk | `QUERY_DETECTOR_SAMPLE_RATE`, body-safe outputs only |
| Jobs and commands | no | Telescope, Sentry | `scope(..)` |
| Source location | `debug_backtrace()` | stack traces | `db::listen` location, with a backtrace fallback |
| Secrets in reports | n/a | Debugbar and Telescope show bindings | bound values are never read unless the app made them visible |
| Unused eager loads | no | Bullet, nplusone | no: SQL alone can't show which loaded fields were read |
| Debugbar / Clockwork panels | yes | — | not yet (no standard Laravel Rust debugbar) |
| Licence | MIT | | MIT |

## Requirements

- Rust 1.99 or newer (what Laravel Rust 0.5 needs).
- `laravel-rust` 0.5. This crate turns on its `database` feature and the driver you pick.

Laravel Rust is in beta, so expect a release of this crate for each breaking framework release.

## Support

### Custom Development
[Hire me on Upwork](https://www.upwork.com/freelancers/amjadkhatri) for:
- Package integration
- Custom feature development
- Technical consultation
- Project implementation

### Community Support
- [Discord Community](https://discord.com/channels/1352854772859932702/1352854916690874388)
- [GitHub Issues](https://github.com/amjadiqbal/laravel-query-detector/issues)

For priority support and enterprise solutions, please reach out via Upwork for direct assistance.

## Credits

- [Beyond Code](https://github.com/beyondcode) for the original
  [laravel-query-detector](https://github.com/beyondcode/laravel-query-detector) (MIT). This crate is
  a separate Rust implementation of the same idea; no PHP code was copied.
- [Amjad Iqbal](https://github.com/amjadiqbal)

## License

MIT. See [LICENSE-MIT](LICENSE-MIT), which keeps Beyond Code's copyright notice.
