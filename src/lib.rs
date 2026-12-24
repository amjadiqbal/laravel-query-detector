//! Find N+1, duplicate and slow queries in [Laravel Rust](https://laravel.com/rust) applications,
//! with query budgets, fix hints, strict mode for CI and production sampling.
//!
//! A community port of [beyondcode/laravel-query-detector](https://github.com/beyondcode/laravel-query-detector)
//! (MIT, Beyond Code GmbH). Not affiliated with Laravel or Beyond Code.
//!
//! Laravel Rust never lazy-loads relationships, so the classic `$post->author` N+1 can't happen.
//! The same cost still shows up when code queries inside a loop: `post.comments().get()` per post,
//! `User::find(id)` per row, `user.load(..)` per model, or a `db::query!` in a `for`. This crate
//! records every query a request runs (through [`laravel::db::listen`]) and reports any query that
//! ran more than `threshold` times **from the same line of code**.
//!
//! ```ignore
//! // src/app.rs
//! Application::configure()
//!     .with_providers(|providers| {
//!         providers.add(laravel_query_detector::QueryDetectorServiceProvider);
//!     })
//! ```
//!
//! The detector runs while `APP_DEBUG` is on (or `QUERY_DETECTOR_ENABLED=true`). See
//! [`QueryDetectorConfig`] for the settings and [`Output`] for where reports go.
//!
//! In tests, wrap the code under test:
//!
//! ```ignore
//! let posts = laravel_query_detector::assert_no_repeated_queries(list_posts()).await;
//! laravel_query_detector::expect_queries(..=3, list_posts()).await;
//! ```
//!
//! Queued jobs, commands and scheduled tasks run outside HTTP middleware: wrap their body in
//! [`scope`] to get the same log warning.
//!
//! Queries are tracked per Tokio task. Work moved onto another task with `tokio::spawn` is not
//! counted toward the request that spawned it.
#![cfg_attr(docsrs, feature(doc_cfg))]

mod report;

use std::future::Future;
use std::ops::RangeBounds;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use laravel::config::{Config, Env, Section};
use laravel::container::{Container, Registrar};
use laravel::db::QueryInfo;
use laravel::foundation::ServiceProvider;
use laravel::http::{Middleware, Next, Request, Response};

pub use report::{Duplicate, Query, Repeated, Report, Rules, Slow, hint, normalize_sql};

tokio::task_local! {
    static SCOPE: Arc<Mutex<Vec<Query>>>;
}

/// Record one query into the current scope, if there is one.
///
/// The service provider registers this with [`laravel::db::listen`]. Register it yourself only
/// when you don't use the provider.
pub fn record(info: &QueryInfo) {
    let _ = SCOPE.try_with(|queries| {
        let reported = info.location;
        let (file, line, column) = if location::is_dependency(reported.file()) {
            location::app_frame().unwrap_or_else(|| {
                (
                    reported.file().to_owned(),
                    reported.line(),
                    reported.column(),
                )
            })
        } else {
            (
                reported.file().to_owned(),
                reported.line(),
                reported.column(),
            )
        };
        queries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Query {
                sql: info.sql.clone(),
                connection: info.connection.clone(),
                file,
                line,
                column,
                elapsed: Duration::from(info.elapsed),
                values: info.bindings.iter().map(|b| b.value.clone()).collect(),
            });
    });
}

/// Finding the application's line when the framework reports one inside itself (some model
/// methods, such as `first`, do in laravel-rust 0.5).
mod location {
    /// Whether `file` belongs to a dependency, the standard library, or this crate.
    pub(super) fn is_dependency(file: &str) -> bool {
        let f = file.replace('\\', "/");
        f.contains("registry/src/")
            || f.contains("git/checkouts/")
            || f.starts_with("/rustc/")
            || f.contains("/library/std/")
            || f.contains("/library/core/")
            || f.contains("/library/alloc/")
            || (f.contains("laravel-query-detector") && f.ends_with("src/lib.rs"))
    }

    /// The first application frame of the current backtrace, as `(file, line, column)`.
    pub(super) fn app_frame() -> Option<(String, u32, u32)> {
        let trace = std::backtrace::Backtrace::force_capture().to_string();
        first_app_frame(&trace)
    }

    /// Parse `at <path>:<line>:<column>` lines of a `Backtrace` and return the first outside
    /// dependencies, relative to the current directory when it is inside it.
    pub(super) fn first_app_frame(trace: &str) -> Option<(String, u32, u32)> {
        let cwd = std::env::current_dir().ok();
        trace.lines().find_map(|line| {
            let at = line.trim_start().strip_prefix("at ")?;
            let mut parts = at.rsplitn(3, ':');
            let column = parts.next()?.trim().parse().ok()?;
            let line_no = parts.next()?.trim().parse().ok()?;
            let path = parts.next()?;
            if is_dependency(path) {
                return None;
            }
            let mut path = path.replace('\\', "/");
            if let Some(stripped) = path.strip_prefix("./") {
                path = stripped.to_owned();
            }
            if let Some(cwd) = &cwd {
                let cwd = format!("{}/", cwd.display().to_string().replace('\\', "/"));
                if let Some(rel) = path.strip_prefix(&cwd) {
                    path = rel.to_owned();
                }
            }
            Some((path, line_no, column))
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn picks_the_first_application_frame() {
            let trace = "   0: std::backtrace::Backtrace::force_capture
             at /rustc/abc/library/std/src/backtrace.rs:310:9
   1: laravel_query_detector::record
             at /work/laravel-query-detector/src/lib.rs:60:20
   2: laravel_database::model::query::first_model
             at /home/u/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/laravel-rust-database-0.5.0/src/model/query.rs:738:52
   3: app::routes::qd::in_a_loop::{{closure}}
             at ./src/routes/qd.rs:16:63
   4: tokio::runtime
             at C:\\Users\\u\\.cargo\\registry\\src\\x\\tokio-1\\src\\lib.rs:1:1";
            assert_eq!(
                first_app_frame(trace),
                Some(("src/routes/qd.rs".to_owned(), 16, 63))
            );
            assert!(is_dependency(
                "C:\\Users\\u\\.cargo\\registry\\src\\x\\a.rs"
            ));
            assert!(!is_dependency("src/routes/qd.rs"));
            assert_eq!(first_app_frame("no frames"), None);
        }
    }
}

/// Run `future` and return its output with every query it ran on this task.
pub async fn collect<F: Future>(future: F) -> (F::Output, Vec<Query>) {
    let queries = Arc::new(Mutex::new(Vec::new()));
    let output = SCOPE.scope(Arc::clone(&queries), future).await;
    let queries = std::mem::take(&mut *queries.lock().unwrap_or_else(PoisonError::into_inner));
    (output, queries)
}

/// Run `future` and report queries that ran more than `threshold` times from one call site.
pub async fn detect<F: Future>(threshold: usize, future: F) -> (F::Output, Report) {
    let (output, queries) = collect(future).await;
    (output, Report::build(&queries, threshold, &[]))
}

/// Run `future` and build a report with every rule in `rules`.
pub async fn detect_with<F: Future>(rules: &Rules, future: F) -> (F::Output, Report) {
    let (output, queries) = collect(future).await;
    (output, Report::build_with(&queries, rules))
}

/// Run `future` and panic if any query ran more than once from the same call site.
///
/// Use it in tests. The panic message lists each repeated query with its count, location and a
/// suggested fix.
///
/// # Panics
///
/// When a query repeated.
pub async fn assert_no_repeated_queries<F: Future>(future: F) -> F::Output {
    let (output, report) = detect(1, future).await;
    assert!(!report.has_repeated(), "{report}");
    output
}

/// Run `future` and panic unless the number of queries it ran is in `range`: a query budget
/// for tests, such as `expect_queries(..=3, load_feed())`.
///
/// Transaction statements (`BEGIN`, `COMMIT`, savepoints) don't count.
///
/// # Panics
///
/// When the count is outside `range`. The message lists every query with its location.
pub async fn expect_queries<F: Future>(
    range: impl RangeBounds<usize> + std::fmt::Debug,
    future: F,
) -> F::Output {
    let (output, queries) = collect(future).await;
    let report = Report::build(&queries, usize::MAX, &[]);
    if !range.contains(&report.total_queries) {
        let list: Vec<String> = queries
            .iter()
            .filter(|q| !report::is_transaction_control(&q.sql))
            .map(|q| format!("  {}: {}", q.location(), normalize_sql(&q.sql)))
            .collect();
        panic!(
            "expected {range:?} queries, ran {}:\n{}",
            report.total_queries,
            list.join("\n")
        );
    }
    output
}

/// Run `future` and panic if any single query took longer than `limit`.
///
/// # Panics
///
/// When a query was slower than `limit`.
pub async fn assert_no_slow_queries<F: Future>(limit: Duration, future: F) -> F::Output {
    let rules = Rules {
        threshold: usize::MAX,
        slow: Some(limit),
        ..Rules::default()
    };
    let (output, report) = detect_with(&rules, future).await;
    assert!(report.slow.is_empty(), "{report}");
    output
}

/// Run `future` and panic on any finding under the configured rules (`QUERY_DETECTOR_THRESHOLD`,
/// `_EXCEPT`, `_SLOW_MS`, `_BUDGET`): one CI assertion for a whole request or feature.
///
/// # Panics
///
/// When the report has findings.
pub async fn assert_clean<F: Future>(future: F) -> F::Output {
    let (output, report) = detect_with(&rules(), future).await;
    assert!(!report.has_findings(), "{report}");
    output
}

/// Run `future` (a job, command or scheduled task) and log a warning for any finding, using
/// the rules the service provider read from the configuration.
pub async fn scope<F: Future>(future: F) -> F::Output {
    let (output, report) = detect_with(&rules(), future).await;
    if report.has_findings() {
        tracing::warn!(target: "query_detector", total = report.total_queries, "{report}");
    }
    output
}

static RULES: RwLock<Option<Rules>> = RwLock::new(None);

/// The rules the service provider read from the configuration (defaults before it registers).
#[must_use]
pub fn rules() -> Rules {
    RULES
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
        .unwrap_or_default()
}

/// Settings, read from the environment.
#[derive(Clone, Debug, Section)]
pub struct QueryDetectorConfig {
    /// Turn the detector on or off. Unset: on while `APP_DEBUG` is on.
    #[env("QUERY_DETECTOR_ENABLED")]
    pub enabled: Option<bool>,
    /// Report a query when it runs **more than** this many times from one call site.
    #[env("QUERY_DETECTOR_THRESHOLD", default = 1)]
    pub threshold: usize,
    /// Comma-separated outputs: `alert`, `log`, `header`, `json`, `console`, `timing`.
    #[env("QUERY_DETECTOR_OUTPUT", default = "alert,log")]
    pub output: String,
    /// `|`-separated text; a query whose SQL or `file:line` contains any of it is ignored.
    #[env("QUERY_DETECTOR_EXCEPT", separator = "|")]
    pub except: Vec<String>,
    /// Report each query slower than this many milliseconds. `0`: off.
    #[env("QUERY_DETECTOR_SLOW_MS", default = 0)]
    pub slow_ms: u64,
    /// Report a request that runs more queries than this. `0`: off.
    #[env("QUERY_DETECTOR_BUDGET", default = 0)]
    pub budget: usize,
    /// Answer any request with findings with a `500` and the report (development and tests only).
    #[env("QUERY_DETECTOR_STRICT", default = false)]
    pub strict: bool,
    /// Share of requests to inspect, from `0.0` to `1.0`.
    #[env("QUERY_DETECTOR_SAMPLE_RATE", default = 1.0)]
    pub sample_rate: f64,
}

impl QueryDetectorConfig {
    /// Whether the detector runs, given the app's debug flag.
    #[must_use]
    pub fn is_enabled(&self, debug: bool) -> bool {
        self.enabled.unwrap_or(debug)
    }

    /// The rules this configuration sets.
    #[must_use]
    pub fn rules(&self) -> Rules {
        Rules {
            threshold: self.threshold,
            except: self.except.clone(),
            slow: (self.slow_ms > 0).then(|| Duration::from_millis(self.slow_ms)),
            budget: (self.budget > 0).then_some(self.budget),
        }
    }

    /// The outputs to use. Unknown names are ignored.
    #[must_use]
    pub fn outputs(&self) -> Vec<Output> {
        self.output
            .split(',')
            .filter_map(|name| match name.trim().to_ascii_lowercase().as_str() {
                "alert" => Some(Output::Alert),
                "log" => Some(Output::Log),
                "header" => Some(Output::Header),
                "json" => Some(Output::Json),
                "console" => Some(Output::Console),
                "timing" => Some(Output::Timing),
                _ => None,
            })
            .collect()
    }
}

/// Where a request's report goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Output {
    /// A box at the bottom of HTML pages.
    Alert,
    /// A `tracing` warning (target `query_detector`).
    Log,
    /// Response headers: `x-query-count` and `x-query-time-ms` on every inspected response, and
    /// `x-query-detector` (number of findings) when something was found.
    Header,
    /// A `query_detector` field added to JSON object responses.
    Json,
    /// `console.warn` lines in the browser's devtools, on HTML pages.
    Console,
    /// A `Server-Timing: db;dur=..` header, so browser devtools show database time.
    Timing,
}

impl Output {
    /// Outputs that never change a response body, allowed outside debug mode.
    #[must_use]
    pub fn is_production_safe(self) -> bool {
        matches!(self, Self::Log | Self::Header | Self::Timing)
    }
}

/// The response header with the number of findings.
pub const HEADER: &str = "x-query-detector";
/// The response header with the number of queries.
pub const COUNT_HEADER: &str = "x-query-count";
/// The response header with total database time in milliseconds.
pub const TIME_HEADER: &str = "x-query-time-ms";

/// Registers the query listener and, when enabled, the [`DetectQueries`] global middleware.
#[derive(Clone, Copy, Debug, Default)]
pub struct QueryDetectorServiceProvider;

impl ServiceProvider for QueryDetectorServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.discover(env!("CARGO_CRATE_NAME"), env);
    }

    fn register(&self, app: &mut Registrar) {
        let debug = app.config().app.debug;
        let config = app.config().section::<QueryDetectorConfig>().clone();
        *RULES.write().unwrap_or_else(PoisonError::into_inner) = Some(config.rules());
        if config.is_enabled(debug) {
            app.middleware()
                .append(DetectQueries::from_config(&config, debug));
        }
    }

    async fn boot(&self, _app: &Container) -> laravel::Result<()> {
        laravel::db::listen(record);
        Ok(())
    }
}

/// Global middleware: collects a request's queries and reports what it finds.
#[derive(Clone, Debug)]
pub struct DetectQueries {
    rules: Rules,
    outputs: Vec<Output>,
    strict: bool,
    sampler: Sampler,
}

impl DetectQueries {
    /// Build from settings. Outside debug mode only [production-safe](Output::is_production_safe)
    /// outputs are kept and strict mode is off.
    #[must_use]
    pub fn from_config(config: &QueryDetectorConfig, debug: bool) -> Self {
        let outputs = config
            .outputs()
            .into_iter()
            .filter(|o| debug || o.is_production_safe())
            .collect();
        Self {
            rules: config.rules(),
            outputs,
            strict: config.strict && debug,
            sampler: Sampler::new(config.sample_rate),
        }
    }
}

impl Middleware for DetectQueries {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        if !self.sampler.sample() {
            return Ok(next.run(request).await);
        }
        let path = request.path().to_owned();
        let (response, queries) = collect(next.run(request)).await;
        let report = Report::build_with(&queries, &self.rules);
        output::apply(&self.outputs, self.strict, &path, &report, response).await
    }
}

/// Picks an even share of requests without a random number generator: with rate 0.25, every
/// fourth request.
#[derive(Clone, Debug)]
struct Sampler {
    rate: f64,
    seen: Arc<AtomicU64>,
}

impl Sampler {
    fn new(rate: f64) -> Self {
        let rate = if rate.is_nan() {
            1.0
        } else {
            rate.clamp(0.0, 1.0)
        };
        Self {
            rate,
            seen: Arc::new(AtomicU64::new(0)),
        }
    }

    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    fn sample(&self) -> bool {
        if self.rate >= 1.0 {
            return true;
        }
        if self.rate <= 0.0 {
            return false;
        }
        let n = self.seen.fetch_add(1, Ordering::Relaxed);
        ((n + 1) as f64 * self.rate).floor() as u64 > (n as f64 * self.rate).floor() as u64
    }
}

#[cfg(test)]
mod sampler_tests {
    use super::Sampler;

    #[test]
    fn samples_an_even_share() {
        let quarter = Sampler::new(0.25);
        assert_eq!((0..100).filter(|_| quarter.sample()).count(), 25);
        let all = Sampler::new(1.0);
        assert!((0..10).all(|_| all.sample()));
        let none = Sampler::new(0.0);
        assert!(!(0..10).any(|_| none.sample()));
        let weird = Sampler::new(f64::NAN);
        assert!(weird.sample());
    }
}

mod output {
    use laravel::axum::body::{Body, to_bytes};
    use laravel::http::Response;

    use super::{COUNT_HEADER, HEADER, Output, Report, TIME_HEADER};

    const MAX_BODY: usize = 16 * 1024 * 1024;

    fn findings(report: &Report) -> usize {
        report.repeated.len()
            + report.duplicates.len()
            + report.slow.len()
            + usize::from(report.budget_exceeded)
    }

    pub(super) async fn apply(
        outputs: &[Output],
        strict: bool,
        path: &str,
        report: &Report,
        response: Response,
    ) -> laravel::Result<Response> {
        let mut response = response;
        let ms = format!("{:.1}", report.total_micros as f64 / 1000.0);
        if outputs.contains(&Output::Header) {
            response = response
                .with_header(COUNT_HEADER, report.total_queries.to_string())
                .with_header(TIME_HEADER, ms.clone());
        }
        if outputs.contains(&Output::Timing) {
            let entry = format!("db;dur={ms};desc=\"{} queries\"", report.total_queries);
            let value = match response
                .headers()
                .get("server-timing")
                .and_then(|v| v.to_str().ok())
            {
                Some(existing) if !existing.is_empty() => format!("{existing}, {entry}"),
                _ => entry,
            };
            response = response.with_header("server-timing", value);
        }
        if !report.has_findings() {
            return Ok(response);
        }
        if outputs.contains(&Output::Log) {
            tracing::warn!(target: "query_detector", path, findings = findings(report), total = report.total_queries, "{report}");
        }
        if outputs.contains(&Output::Header) {
            response = response.with_header(HEADER, findings(report).to_string());
        }
        let content_type = response
            .headers()
            .get(http_header_content_type())
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let is_json = content_type.contains("json");
        if strict {
            let status = laravel::axum::http::StatusCode::INTERNAL_SERVER_ERROR;
            let body = if is_json {
                laravel::axum::response::IntoResponse::into_response((
                    status,
                    laravel::axum::Json(serde_json::json!({
                        "message": "Query problems found (QUERY_DETECTOR_STRICT)",
                        "query_detector": report,
                    })),
                ))
            } else {
                laravel::axum::response::IntoResponse::into_response((
                    status,
                    format!("Query problems found (QUERY_DETECTOR_STRICT)\n\n{report}\n"),
                ))
            };
            let mut strict_response = Response::from_http(body);
            for name in [HEADER, COUNT_HEADER, TIME_HEADER, "server-timing"] {
                if let Some(v) = response.headers().get(name).cloned() {
                    strict_response.headers_mut().insert(name, v);
                }
            }
            return Ok(strict_response);
        }
        let json = outputs.contains(&Output::Json) && is_json;
        let html_page = content_type.starts_with("text/html");
        let alert = outputs.contains(&Output::Alert) && html_page;
        let console = outputs.contains(&Output::Console) && html_page;
        if !json && !alert && !console {
            return Ok(response);
        }
        let (mut parts, body) = response.into_http().into_parts();
        let Ok(bytes) = to_bytes(body, MAX_BODY).await else {
            tracing::warn!(target: "query_detector", "could not read the response body to add the report");
            return Ok(Response::from_http(
                laravel::axum::http::Response::from_parts(parts, Body::empty()),
            ));
        };
        let new_body = if json {
            match serde_json::from_slice::<serde_json::Value>(&bytes) {
                Ok(serde_json::Value::Object(mut map)) => {
                    map.insert("query_detector".into(), serde_json::to_value(report)?);
                    serde_json::to_vec(&serde_json::Value::Object(map))?
                }
                _ => bytes.to_vec(),
            }
        } else {
            let mut extra = String::new();
            if alert {
                extra.push_str(&alert_html(report));
            }
            if console {
                extra.push_str(&console_script(report));
            }
            inject(&bytes, &extra)
        };
        parts
            .headers
            .remove(laravel::axum::http::header::CONTENT_LENGTH);
        Ok(Response::from_http(
            laravel::axum::http::Response::from_parts(parts, Body::from(new_body)),
        ))
    }

    /// `console.warn` calls, one per line of the report. JSON string encoding plus `<` escaping
    /// keeps SQL from closing the script tag.
    pub(super) fn console_script(report: &Report) -> String {
        let mut script = String::from("<script>");
        for line in report.to_string().lines() {
            let encoded = serde_json::to_string(&format!("[query detector] {line}"))
                .unwrap_or_default()
                .replace('<', "\\u003c");
            script.push_str(&format!("console.warn({encoded});"));
        }
        script.push_str("</script>");
        script
    }

    fn http_header_content_type() -> laravel::axum::http::HeaderName {
        laravel::axum::http::header::CONTENT_TYPE
    }

    fn escape(text: &str) -> String {
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    }

    pub(super) fn alert_html(report: &Report) -> String {
        let mut items = String::new();
        for r in &report.repeated {
            items.push_str(&format!(
                "<li><strong>{}&times; repeated</strong> <code>{}</code><br><small>{}</small><br><em>{}</em></li>",
                r.count,
                escape(&r.location),
                escape(&r.sql),
                escape(&r.hint)
            ));
        }
        for d in &report.duplicates {
            items.push_str(&format!(
                "<li><strong>{}&times; duplicate</strong> <code>{}</code><br><small>{} ({})</small></li>",
                d.count,
                escape(&d.location),
                escape(&d.sql),
                escape(&d.values.join(", "))
            ));
        }
        for sl in &report.slow {
            items.push_str(&format!(
                "<li><strong>slow, {} ms</strong> <code>{}</code><br><small>{}</small></li>",
                sl.micros / 1000,
                escape(&sl.location),
                escape(&sl.sql)
            ));
        }
        if report.budget_exceeded {
            items.push_str(&format!(
                "<li><strong>budget exceeded</strong>: {} queries, budget {}</li>",
                report.total_queries,
                report.budget.unwrap_or_default()
            ));
        }
        format!(
            "<div id=\"laravel-query-detector\" role=\"alert\" style=\"position:fixed;z-index:2147483647;\
left:16px;right:16px;bottom:16px;max-height:40vh;overflow:auto;padding:12px 16px;border:2px solid #dc2626;\
border-radius:8px;background:#ffffff;color:#111827;font:14px/1.45 system-ui,sans-serif;\
box-shadow:0 8px 24px rgba(0,0,0,.18)\"><strong>Query problems ({} queries, {:.1} ms)</strong> \
<button type=\"button\" onclick=\"this.parentNode.remove()\" style=\"float:right;min-width:44px;min-height:32px\" \
aria-label=\"Close\">Close</button><ul style=\"margin:8px 0 0;padding-left:20px\">{items}</ul></div>",
            report.total_queries,
            report.total_micros as f64 / 1000.0
        )
    }

    fn inject(bytes: &[u8], extra: &str) -> Vec<u8> {
        let page = String::from_utf8_lossy(bytes);
        let lower = page.to_ascii_lowercase();
        match lower.rfind("</body>") {
            Some(at) => format!("{}{extra}{}", &page[..at], &page[at..]).into_bytes(),
            None => format!("{page}{extra}").into_bytes(),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::Repeated;

        #[test]
        fn alert_is_escaped_and_injected_before_body_end() {
            let report = Report {
                total_queries: 3,
                repeated: vec![Repeated {
                    location: "src/a.rs:1:1".into(),
                    sql: "SELECT * FROM t WHERE a < ?".into(),
                    connection: "primary".into(),
                    count: 3,
                    total_micros: 1,
                    hint: "load once".into(),
                }],
                ..Report::default()
            };
            let out = String::from_utf8(inject(
                b"<html><BODY>hi</BODY></html>",
                &alert_html(&report),
            ))
            .unwrap();
            let script = console_script(&report);
            assert!(script.contains("console.warn("));
            assert!(!script.contains("a < ?"));
            assert!(script.contains("\\u003c"));
            assert!(out.contains("a &lt; ?"));
            let alert_at = out.find("laravel-query-detector").unwrap();
            assert!(alert_at < out.find("</BODY>").unwrap());
            assert!(out.ends_with("</BODY></html>"));
        }
    }
}
