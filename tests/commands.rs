mod common;

use fuse::{CircuitBreaker, CircuitState};
use laravel::testing::prelude::*;

#[laravel::test(app = common::create)]
async fn open_and_close_change_the_circuit(app: Application) -> laravel::Result<()> {
    app.command("fuse:open stripe")
        .await
        .assert_successful()
        .assert_error_output_contains("has been manually opened");
    assert_eq!(CircuitBreaker::new("stripe").state().await?, CircuitState::Open);

    app.command("fuse:open stripe")
        .await
        .assert_error_output_contains("was already open");

    app.command("fuse:close stripe")
        .await
        .assert_error_output_contains("has been manually closed");
    assert_eq!(CircuitBreaker::new("stripe").state().await?, CircuitState::Closed);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn unconfigured_services_are_refused(app: Application) -> laravel::Result<()> {
    app.command("fuse:open paypal")
        .await
        .assert_successful()
        .assert_error_output_contains("Service 'paypal' is not configured");
    assert_eq!(CircuitBreaker::new("paypal").state().await?, CircuitState::Closed);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn status_lists_every_configured_service(app: Application) -> laravel::Result<()> {
    CircuitBreaker::new("stripe").force_open().await?;

    app.command("fuse:status")
        .await
        .assert_successful()
        .assert_output_contains("stripe")
        .assert_output_contains("OPEN")
        .assert_output_contains("mailgun");

    let json = app.command("fuse:status stripe --json").await;
    json.assert_successful()
        .assert_output_contains("\"state\": \"open\"")
        .assert_output_contains("\"service\": \"stripe\"")
        .assert_output_missing("mailgun");

    Ok(())
}

#[laravel::test(app = common::create)]
async fn reset_closes_every_service(app: Application) -> laravel::Result<()> {
    CircuitBreaker::new("stripe").force_open().await?;
    CircuitBreaker::new("mailgun").force_open().await?;

    app.command("fuse:reset").await.assert_successful();

    assert_eq!(CircuitBreaker::new("stripe").state().await?, CircuitState::Closed);
    assert_eq!(CircuitBreaker::new("mailgun").state().await?, CircuitState::Closed);

    Ok(())
}

#[laravel::test]
async fn commands_warn_when_no_services_are_configured() {
    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(fuse::FuseServiceProvider);
        })
        .create();

    for command in ["fuse:status", "fuse:reset"] {
        app.command(command)
            .await
            .assert_successful()
            .assert_error_output_contains("No services are configured");
    }
}

#[laravel::test(app = common::create)]
async fn json_status_carries_the_stats(app: Application) -> laravel::Result<()> {
    CircuitBreaker::new("stripe").force_open().await?;

    app.command("fuse:status --json")
        .await
        .assert_successful()
        .assert_output_contains("\"services\": [")
        .assert_output_contains("\"failure_rate\": 0.0")
        .assert_output_contains("\"min_requests\": 4")
        .assert_output_contains("\"recovery_at\": ")
        .assert_output_contains("\"probe_candidate\": null");

    Ok(())
}
