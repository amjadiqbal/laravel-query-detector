//! Find N+1 queries in [Laravel Rust](https://laravel.com/rust) applications.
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
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use laravel::config::{Config, Env, Section};
use laravel::container::{Container, Registrar};
use laravel::db::QueryInfo;
use laravel::foundation::ServiceProvider;
use laravel::http::{Middleware, Next, Request, Response};

pub use report::{Query, Repeated, Report, normalize_sql};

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
                elapsed: std::time::Duration::from(info.elapsed),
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

/// Run `future` and panic if any query ran more than once from the same call site.
///
/// Use it in tests. The panic message lists each repeated query with its count and location.
///
/// # Panics
///
/// When a query repeated.
pub async fn assert_no_repeated_queries<F: Future>(future: F) -> F::Output {
    let (output, report) = detect(1, future).await;
    assert!(!report.has_repeated(), "{report}");
    output
}

/// Run `future` (a job, command or scheduled task) and log a warning for repeated queries,
/// using the threshold and exceptions the service provider read from the configuration.
pub async fn scope<F: Future>(future: F) -> F::Output {
    let settings = settings();
    let (output, queries) = collect(future).await;
    let report = Report::build(&queries, settings.threshold, &settings.except);
    if report.has_repeated() {
        tracing::warn!(target: "query_detector", repeated = report.repeated.len(), "{report}");
    }
    output
}

#[derive(Clone, Debug)]
struct Settings {
    threshold: usize,
    except: Vec<String>,
}

static SETTINGS: RwLock<Settings> = RwLock::new(Settings {
    threshold: 1,
    except: Vec::new(),
});

fn settings() -> Settings {
    SETTINGS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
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
    /// Comma-separated outputs: `alert`, `log`, `header`, `json`.
    #[env("QUERY_DETECTOR_OUTPUT", default = "alert,log")]
    pub output: String,
    /// `|`-separated text; a query whose SQL or `file:line` contains any of it is ignored.
    #[env("QUERY_DETECTOR_EXCEPT", separator = "|")]
    pub except: Vec<String>,
}

impl QueryDetectorConfig {
    /// Whether the detector runs, given the app's debug flag.
    #[must_use]
    pub fn is_enabled(&self, debug: bool) -> bool {
        self.enabled.unwrap_or(debug)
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
    /// An `x-query-detector` response header with the number of repeated queries.
    Header,
    /// A `query_detector` field added to JSON object responses.
    Json,
}

/// The response header [`Output::Header`] sets.
pub const HEADER: &str = "x-query-detector";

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
        *SETTINGS.write().unwrap_or_else(PoisonError::into_inner) = Settings {
            threshold: config.threshold,
            except: config.except.clone(),
        };
        if config.is_enabled(debug) {
            app.middleware().append(DetectQueries::from_config(&config));
        }
    }

    async fn boot(&self, _app: &Container) -> laravel::Result<()> {
        laravel::db::listen(record);
        Ok(())
    }
}

/// Global middleware: collects a request's queries and reports repeated ones.
#[derive(Clone, Debug)]
pub struct DetectQueries {
    threshold: usize,
    except: Vec<String>,
    outputs: Vec<Output>,
}

impl DetectQueries {
    /// Build from settings.
    #[must_use]
    pub fn from_config(config: &QueryDetectorConfig) -> Self {
        Self {
            threshold: config.threshold,
            except: config.except.clone(),
            outputs: config.outputs(),
        }
    }
}

impl Middleware for DetectQueries {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let path = request.path().to_owned();
        let (response, queries) = collect(next.run(request)).await;
        let report = Report::build(&queries, self.threshold, &self.except);
        if !report.has_repeated() {
            return Ok(response);
        }
        output::apply(&self.outputs, &path, &report, response).await
    }
}

mod output {
    use laravel::axum::body::{Body, to_bytes};
    use laravel::http::Response;

    use super::{HEADER, Output, Report};

    const MAX_BODY: usize = 16 * 1024 * 1024;

    pub(super) async fn apply(
        outputs: &[Output],
        path: &str,
        report: &Report,
        response: Response,
    ) -> laravel::Result<Response> {
        let mut response = response;
        if outputs.contains(&Output::Log) {
            tracing::warn!(target: "query_detector", path, repeated = report.repeated.len(), "{report}");
        }
        if outputs.contains(&Output::Header) {
            response = response.with_header(HEADER, report.repeated.len().to_string());
        }
        let content_type = response
            .headers()
            .get(http_header_content_type())
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let json = outputs.contains(&Output::Json) && content_type.contains("json");
        let html = outputs.contains(&Output::Alert) && content_type.starts_with("text/html");
        if !json && !html {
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
            inject_alert(&bytes, report)
        };
        parts
            .headers
            .remove(laravel::axum::http::header::CONTENT_LENGTH);
        Ok(Response::from_http(
            laravel::axum::http::Response::from_parts(parts, Body::from(new_body)),
        ))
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
                "<li><strong>{}&times;</strong> <code>{}</code><br><small>{}</small></li>",
                r.count,
                escape(&r.location),
                escape(&r.sql)
            ));
        }
        format!(
            "<div id=\"laravel-query-detector\" role=\"alert\" style=\"position:fixed;z-index:2147483647;\
left:16px;right:16px;bottom:16px;max-height:40vh;overflow:auto;padding:12px 16px;border:2px solid #dc2626;\
border-radius:8px;background:#ffffff;color:#111827;font:14px/1.45 system-ui,sans-serif;\
box-shadow:0 8px 24px rgba(0,0,0,.18)\"><strong>Repeated queries (N+1)</strong> \
<button type=\"button\" onclick=\"this.parentNode.remove()\" style=\"float:right;min-width:44px;min-height:32px\" \
aria-label=\"Close\">Close</button><ul style=\"margin:8px 0 0;padding-left:20px\">{items}</ul></div>"
        )
    }

    fn inject_alert(bytes: &[u8], report: &Report) -> Vec<u8> {
        let page = String::from_utf8_lossy(bytes);
        let alert = alert_html(report);
        let lower = page.to_ascii_lowercase();
        match lower.rfind("</body>") {
            Some(at) => format!("{}{alert}{}", &page[..at], &page[at..]).into_bytes(),
            None => format!("{page}{alert}").into_bytes(),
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
                }],
            };
            let out =
                String::from_utf8(inject_alert(b"<html><BODY>hi</BODY></html>", &report)).unwrap();
            assert!(out.contains("a &lt; ?"));
            let alert_at = out.find("laravel-query-detector").unwrap();
            assert!(alert_at < out.find("</BODY>").unwrap());
            assert!(out.ends_with("</BODY></html>"));
        }
    }
}
