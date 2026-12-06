mod common;

use fuse::CircuitBreaker;
use laravel::testing::prelude::*;

fn enabled() -> Application {
    common::configure()
        .with_envs([("FUSE_STATUS_PAGE_ENABLED", "true"), ("APP_ENV", "local")])
        .create()
}

#[laravel::test(app = common::create)]
async fn the_status_page_is_missing_by_default(app: Application) {
    app.get("/fuse").await.assert_not_found();
}

#[laravel::test(app = enabled)]
async fn the_status_page_renders(app: Application) {
    app.get("/fuse")
        .await
        .assert_ok()
        .assert_view_is("fuse::status")
        .assert_see("/fuse/data");
}

#[laravel::test(app = enabled)]
async fn the_data_endpoint_reports_each_service(app: Application) -> laravel::Result<()> {
    app.get("/fuse/data").await.assert_ok();

    CircuitBreaker::new("stripe").force_open().await?;

    app.get("/fuse/data")
        .await
        .assert_ok()
        .assert_json_path("services.stripe.state", "open")
        .assert_json_path("services.stripe.state_history.0.from", "closed")
        .assert_json_path("services.stripe.state_history.0.to", "open")
        .assert_json_path("services.mailgun.state", "closed")
        .assert_json_path("circuit_breaker_enabled", true);

    Ok(())
}

#[laravel::test]
async fn other_environments_are_forbidden() {
    common::configure()
        .with_envs([("FUSE_STATUS_PAGE_ENABLED", "true")])
        .create()
        .get("/fuse")
        .await
        .assert_forbidden();
}
