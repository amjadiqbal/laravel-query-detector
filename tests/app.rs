//! The provider and middleware in a real Laravel Rust test application (SQLite in memory).

use laravel::db;
use laravel::foundation::ApplicationBuilder;
use laravel::testing::prelude::*;
use laravel_query_detector::{
    HEADER, QueryDetectorConfig, QueryDetectorServiceProvider, assert_no_repeated_queries, collect,
    detect,
};

async fn one(id: i64) -> i64 {
    db::query!("SELECT {id} AS id")
        .scalar::<i64>()
        .await
        .unwrap()
        .unwrap()
}

async fn n_plus_one() -> i64 {
    let mut sum = 0;
    for id in 1..=5 {
        sum += one(id).await;
    }
    sum
}

async fn fine() -> i64 {
    let ids = [1_i64, 2, 3];
    db::query!("SELECT COUNT(*) FROM (SELECT 1 UNION ALL SELECT 2) AS t WHERE 1 IN ({...ids})")
        .scalar::<i64>()
        .await
        .unwrap()
        .unwrap()
}

fn configure() -> ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(QueryDetectorServiceProvider);
        })
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("QUERY_DETECTOR_ENABLED", "true"),
            ("QUERY_DETECTOR_OUTPUT", "alert,log,header,json"),
        ])
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/loop", async || {
                    laravel::axum::response::Html(format!(
                        "<html><body><p>sum {}</p></body></html>",
                        n_plus_one().await
                    ))
                });
                route.get("/fine", async || {
                    laravel::axum::response::Html(format!(
                        "<html><body><p>{}</p></body></html>",
                        fine().await
                    ))
                });
                route.get("/loop.json", async || {
                    laravel::http::Json(serde_json::json!({ "sum": n_plus_one().await }))
                });
            });
        })
}

fn create() -> Application {
    configure().create()
}

#[laravel::test(app = create)]
async fn html_page_with_a_loop_gets_the_alert_and_header(app: Application) {
    let response = app.get("/loop").await;
    response
        .assert_ok()
        .assert_see("sum 15")
        .assert_see("laravel-query-detector")
        .assert_see("5&times;")
        .assert_see("tests/app.rs");
    assert_eq!(response.header(HEADER), Some("1"));
}

#[laravel::test(app = create)]
async fn page_without_repeats_is_untouched(app: Application) {
    let response = app.get("/fine").await;
    response
        .assert_ok()
        .assert_dont_see("laravel-query-detector");
    assert_eq!(response.header(HEADER), None);
}

#[laravel::test(app = create)]
async fn json_response_gets_a_report_field(app: Application) {
    let response = app.get("/loop.json").await;
    response.assert_ok();
    let body: serde_json::Value = response.json();
    assert_eq!(body["sum"], 15);
    assert_eq!(body["query_detector"]["repeated"][0]["count"], 5);
    assert_eq!(body["query_detector"]["total_queries"], 5);
}

#[laravel::test]
async fn disabled_detector_adds_nothing() {
    let app = configure()
        .with_envs([("QUERY_DETECTOR_ENABLED", "false")])
        .create();
    let response = app.get("/loop").await;
    response
        .assert_ok()
        .assert_dont_see("laravel-query-detector");
    assert_eq!(response.header(HEADER), None);
}

#[laravel::test]
async fn threshold_and_except_are_read_from_env() {
    let app = configure()
        .with_envs([("QUERY_DETECTOR_THRESHOLD", "5")])
        .create();
    assert_eq!(app.get("/loop").await.header(HEADER), None);

    let app = configure()
        .with_envs([("QUERY_DETECTOR_EXCEPT", "AS id|nothing")])
        .create();
    assert_eq!(app.get("/loop").await.header(HEADER), None);

    let config = configure().create();
    let section = config.config().section::<QueryDetectorConfig>().clone();
    assert_eq!(section.threshold, 1);
}

#[laravel::test(app = create)]
async fn test_helpers_see_queries(_app: Application) {
    let (sum, report) = detect(1, n_plus_one()).await;
    assert_eq!(sum, 15);
    assert_eq!(report.repeated.len(), 1);
    assert_eq!(report.repeated[0].count, 5);
    assert!(report.repeated[0].location.starts_with("tests/app.rs:"));

    let (_, queries) = collect(fine()).await;
    assert_eq!(queries.len(), 1);
    assert_eq!(assert_no_repeated_queries(fine()).await, 2);
}

#[laravel::test(app = create)]
#[should_panic(expected = "5x at tests/app.rs")]
async fn assert_helper_panics_on_repeats(_app: Application) {
    assert_no_repeated_queries(n_plus_one()).await;
}

// ---- v0.2 ----

use laravel_query_detector::{COUNT_HEADER, TIME_HEADER, expect_queries};

#[laravel::test]
async fn count_time_and_server_timing_headers_on_every_response() {
    let app = configure()
        .with_envs([("QUERY_DETECTOR_OUTPUT", "header,timing")])
        .create();
    let response = app.get("/fine").await;
    response.assert_ok();
    assert_eq!(response.header(COUNT_HEADER), Some("1"));
    assert!(response.header(TIME_HEADER).is_some());
    assert!(
        response
            .header("server-timing")
            .is_some_and(|v| v.starts_with("db;dur=") && v.contains("1 queries"))
    );
    assert_eq!(response.header(HEADER), None);
}

#[laravel::test]
async fn budget_is_a_finding() {
    let app = configure()
        .with_envs([
            ("QUERY_DETECTOR_THRESHOLD", "100"),
            ("QUERY_DETECTOR_BUDGET", "3"),
        ])
        .create();
    let response = app.get("/loop.json").await;
    let body: serde_json::Value = response.json();
    assert_eq!(body["query_detector"]["budget_exceeded"], true);
    assert_eq!(body["query_detector"]["budget"], 3);
    assert_eq!(response.header(HEADER), Some("1"));
}

#[laravel::test]
async fn strict_mode_turns_findings_into_a_500() {
    let app = configure()
        .with_envs([("QUERY_DETECTOR_STRICT", "true"), ("APP_DEBUG", "true")])
        .create();
    let response = app.get("/loop").await;
    response
        .assert_status(500)
        .assert_see("QUERY_DETECTOR_STRICT")
        .assert_see("5x at");
    app.get("/fine").await.assert_ok();

    let json = app.get("/loop.json").await;
    json.assert_status(500);
    let body: serde_json::Value = json.json();
    assert_eq!(body["query_detector"]["repeated"][0]["count"], 5);
}

#[laravel::test]
async fn console_output_on_html_pages() {
    let app = configure()
        .with_envs([("QUERY_DETECTOR_OUTPUT", "console")])
        .create();
    app.get("/loop")
        .await
        .assert_ok()
        .assert_see("console.warn(")
        .assert_dont_see("id=\"laravel-query-detector\"");
}

#[laravel::test]
async fn outside_debug_only_safe_outputs_run() {
    let app = configure()
        .with_envs([("APP_DEBUG", "false"), ("QUERY_DETECTOR_STRICT", "true")])
        .create();
    let response = app.get("/loop").await;
    response
        .assert_ok()
        .assert_dont_see("laravel-query-detector")
        .assert_see("sum 15");
    assert_eq!(response.header(HEADER), Some("1"));
}

#[laravel::test]
async fn sampling_zero_inspects_nothing() {
    let app = configure()
        .with_envs([("QUERY_DETECTOR_SAMPLE_RATE", "0")])
        .create();
    assert_eq!(app.get("/loop").await.header(HEADER), None);
}

#[laravel::test(app = create)]
async fn query_budget_helper(_app: Application) {
    assert_eq!(expect_queries(..=1, fine()).await, 2);
    assert_eq!(expect_queries(5..=5, n_plus_one()).await, 15);
}

#[laravel::test(app = create)]
#[should_panic(expected = "expected ..=2 queries, ran 5")]
async fn query_budget_helper_panics(_app: Application) {
    expect_queries(..=2, n_plus_one()).await;
}

#[laravel::test(app = create)]
async fn hints_reach_the_report(_app: Application) {
    let (_, report) = detect(1, n_plus_one()).await;
    assert!(!report.repeated[0].hint.is_empty());
}
