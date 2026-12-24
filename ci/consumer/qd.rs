// Routes added to a fresh laravel/rust app by ci/consumer/setup.sh: a model query inside a loop
// (N+1) and the same rows loaded in one query.
use laravel::prelude::*;
use serde_json::json;

use crate::models::user::User;

pub fn routes(route: &mut Router) {
    route.get("/qd/loop", in_a_loop);
    route.get("/qd/once", once);
}

async fn in_a_loop() -> laravel::Result<Json<serde_json::Value>> {
    let mut found = 0;
    for id in 1_u64..=4 {
        if User::query().filter(User::id.eq(id)).first().await?.is_some() {
            found += 1;
        }
    }
    Ok(Json(json!({ "found": found })))
}

async fn once() -> laravel::Result<Json<serde_json::Value>> {
    let users = User::query().filter(User::id.lt(5_u64)).get().await?;
    Ok(Json(json!({ "found": users.len() })))
}
