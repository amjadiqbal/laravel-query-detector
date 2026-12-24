// Run inside a fresh laravel/rust skeleton app with the packaged crate installed.
use laravel::testing::prelude::*;

fn create() -> Application {
    app::testing::configure()
        .with_envs([
            ("QUERY_DETECTOR_ENABLED", "true"),
            ("QUERY_DETECTOR_OUTPUT", "log,header,json"),
        ])
        .create()
}

#[laravel::test(app = create)]
async fn model_query_in_a_loop_is_reported_at_the_app_line(app: Application) {
    let response = app.get("/api/qd/loop").await;
    response.assert_ok();
    assert_eq!(response.header("x-query-detector"), Some("1"));
    let body: serde_json::Value = response.json();
    let repeated = &body["query_detector"]["repeated"][0];
    assert_eq!(repeated["count"], 4);
    let location = repeated["location"].as_str().unwrap();
    assert!(location.contains("src/routes/qd.rs"), "location was {location}");
    assert!(!repeated["hint"].as_str().unwrap().is_empty());
}

#[laravel::test(app = create)]
async fn one_query_is_not_reported(app: Application) {
    let response = app.get("/api/qd/once").await;
    response.assert_ok();
    assert_eq!(response.header("x-query-detector"), None);
    let body: serde_json::Value = response.json();
    assert!(body.get("query_detector").is_none());
}
