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

#[laravel::test(app = enabled)]
async fn the_history_follows_each_change_the_page_sees(app: Application) -> laravel::Result<()> {
    let breaker = CircuitBreaker::new("stripe");

    app.get("/fuse/data").await.assert_ok();
    breaker.force_open().await?;
    app.get("/fuse/data").await.assert_ok();
    breaker.force_close().await?;

    app.get("/fuse/data")
        .await
        .assert_json_path("services.stripe.state_history.0.to", "open")
        .assert_json_path("services.stripe.state_history.1.from", "open")
        .assert_json_path("services.stripe.state_history.1.to", "closed");

    Ok(())
}

#[laravel::test(app = enabled)]
async fn the_page_moves_a_timed_out_circuit_to_half_open(app: Application) -> laravel::Result<()> {
    CircuitBreaker::new("stripe").force_open().await?;
    app.travel(30.seconds());

    app.get("/fuse/data")
        .await
        .assert_json_path("services.stripe.state", "half_open");

    Ok(())
}

#[laravel::test(app = enabled)]
async fn the_kill_switch_shows_as_disabled(app: Application) -> laravel::Result<()> {
    laravel::cache::put("fuse:enabled", false, 1.hours()).await?;

    app.get("/fuse/data")
        .await
        .assert_json_path("circuit_breaker_enabled", false);

    Ok(())
}

#[laravel::test]
async fn an_unreadable_cache_makes_the_data_unavailable() {
    let app = common::with_cache_down(common::configure())
        .with_envs([("FUSE_STATUS_PAGE_ENABLED", "true"), ("APP_ENV", "local")])
        .create();

    app.get("/fuse/data")
        .await
        .assert_status(503)
        .assert_json_path("message", "Circuit data is unavailable.");
    app.get("/fuse")
        .await
        .assert_ok()
        .assert_see_html("const dataAvailable = JSON.parse(`false`);");
}

struct Everyone;

#[async_trait::async_trait]
impl fuse::status_page::ViewFuse for Everyone {
    async fn allows(&self, _request: &laravel::http::Request) -> laravel::Result<bool> {
        Ok(true)
    }
}

#[laravel::test]
async fn the_app_can_replace_who_may_view_the_page() {
    common::configure()
        .with_envs([("FUSE_STATUS_PAGE_ENABLED", "true")])
        .with_services(|app| {
            app.instance_as(std::sync::Arc::new(Everyone) as std::sync::Arc<dyn fuse::status_page::ViewFuse>);
        })
        .create()
        .get("/fuse/data")
        .await
        .assert_ok();
}
