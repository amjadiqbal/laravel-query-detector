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
