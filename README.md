# laravel-query-detector

[![crates.io](https://img.shields.io/crates/v/laravel-query-detector.svg)](https://crates.io/crates/laravel-query-detector)
[![docs.rs](https://docs.rs/laravel-query-detector/badge.svg)](https://docs.rs/laravel-query-detector)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE-MIT)

Find N+1 queries in [Laravel Rust](https://laravel.com/rust) apps. The detector reports any query
that runs again and again **from the same line of code** in one request, job or test.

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
```

## Configuration

| Variable | Default | Meaning |
|---|---|---|
| `QUERY_DETECTOR_ENABLED` | the value of `APP_DEBUG` | `true` or `false` |
| `QUERY_DETECTOR_THRESHOLD` | `1` | Report a query when it runs **more than** this many times from one call site |
| `QUERY_DETECTOR_OUTPUT` | `alert,log` | Any of `alert` (box on HTML pages), `log` (`tracing` warning, target `query_detector`), `header` (`x-query-detector: <count>`), `json` (a `query_detector` field in JSON object responses) |
| `QUERY_DETECTOR_EXCEPT` | none | `\|`-separated text. A query is ignored when its SQL or its `file:line` contains any of it, e.g. `src/reports/export.rs\|FROM "settings"` |

Keep it off in production. It is a development tool.

## In tests

```rust
use laravel_query_detector::{assert_no_repeated_queries, detect};

#[laravel::test(app = app::testing::create)]
async fn the_feed_does_not_query_in_a_loop(_app: Application) {
    let feed = assert_no_repeated_queries(load_feed()).await; // panics with the report

    let (_, report) = detect(3, load_feed()).await; // or inspect it yourself
    assert!(!report.has_repeated());
}
```

The provider must be registered in the test app (it is if `src/app.rs` registers it). The HTTP
middleware isn't needed for the test helpers.

## Jobs, commands and scheduled tasks

These run outside HTTP middleware. Wrap the body in `scope` to get the same log warning:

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

## Compared with the PHP original

| | beyondcode/laravel-query-detector (PHP) | laravel-query-detector (Rust) |
|---|---|---|
| What it detects | Lazy-loaded relations resolved more than the threshold (Eloquent's `$model->relation`) | The same SQL from the same call site more than the threshold. This covers relation queries, `find` and raw `db::query!` in loops |
| How it finds the source | `debug_backtrace()` | `db::listen`'s `location` (exact file, line and column) |
| Enabled by default | `app.debug` | `APP_DEBUG` |
| Threshold | `threshold` (default 1) | `QUERY_DETECTOR_THRESHOLD` (default 1) |
| Ignore list | `except`: model + relation pairs | `QUERY_DETECTOR_EXCEPT`: SQL or `file:line` fragments |
| Alert on HTML pages | yes | yes |
| Log | yes (log channel) | yes (`tracing`, target `query_detector`) |
| Browser console output | yes | no |
| JSON response field | yes | yes |
| Response header | no | yes |
| Debugbar / Clockwork output | yes | no |
| Test helper that fails a test | no | yes (`assert_no_repeated_queries`) |
| Queued jobs and commands | request only | `scope(..)` |
| Licence | MIT | MIT |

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
