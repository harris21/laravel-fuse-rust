mod common;

use async_trait::async_trait;
use common::{CallService, ChargeCustomer, configure, on_connection, with_cache_down};
use fuse::events::{CircuitBreakerClosed, CircuitBreakerHalfOpen, CircuitBreakerOpened};
use fuse::{CircuitBreaker, CircuitState, FuseConfig, RecoveryStrategy, Service};
use laravel::cache;
use laravel::config::queue::ConnectionConfig;
use laravel::event::{self, Event};
use laravel::testing::prelude::*;

async fn half_open(app: &Application, service: &str) -> laravel::Result<CircuitBreaker> {
    let breaker = CircuitBreaker::new(service);
    breaker.force_open().await?;
    app.travel(breaker.timeout());

    Ok(breaker)
}

#[laravel::test(app = common::create)]
async fn the_release_comes_from_the_middleware_then_the_service_then_the_default(
    app: Application,
) -> laravel::Result<()> {
    for service in ["stripe", "postmark", "mailgun"] {
        CircuitBreaker::new(service).force_open().await?;
    }

    app.job(ChargeCustomer { failing: false })
        .await
        .assert_released_after(20.seconds());
    app.job(CallService::new("postmark"))
        .await
        .assert_released_after(15.seconds());
    app.job(CallService::new("mailgun"))
        .await
        .assert_released_after(10.seconds());

    Ok(())
}

#[laravel::test]
async fn a_job_is_released_when_the_cache_is_down() {
    let app = on_connection(with_cache_down(configure()), "redis", ConnectionConfig::Discard).create();

    app.job(CallService::new("mailgun"))
        .await
        .assert_released_after(10.seconds());
}

#[laravel::test]
async fn a_sync_driver_returns_the_error_whatever_the_connection_is_called() {
    let app = on_connection(with_cache_down(configure()), "inline", ConnectionConfig::Sync).create();

    app.job(CallService::new("mailgun")).await.assert_failed();
}

#[laravel::test]
async fn the_config_switch_decides_when_the_cache_is_down() {
    let app = with_cache_down(configure())
        .with_envs([("FUSE_ENABLED", "false")])
        .create();

    app.job(CallService::new("mailgun")).await.assert_succeeded();
}

#[laravel::test(app = common::create)]
async fn a_manually_opened_circuit_still_recovers_after_the_timeout(app: Application) -> laravel::Result<()> {
    let events = event::fake();
    let breaker = CircuitBreaker::new("stripe");

    assert!(breaker.force_open().await?);
    assert!(!breaker.force_open().await?);
    events.assert_dispatched_times::<CircuitBreakerOpened>(1);

    app.travel(29.seconds());
    app.job(ChargeCustomer { failing: false }).await.assert_released();

    app.travel(1.seconds());
    app.job(ChargeCustomer { failing: false }).await.assert_succeeded();

    assert_eq!(breaker.state().await?, CircuitState::Closed);
    events.assert_dispatched_times::<CircuitBreakerHalfOpen>(1);
    events.assert_dispatched_times::<CircuitBreakerClosed>(1);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_failed_probe_reopens_the_circuit_and_frees_the_probe_lock(app: Application) -> laravel::Result<()> {
    let breaker = half_open(&app, "mailgun").await?;

    app.job(CallService::failing("mailgun", 503)).await.assert_failed();

    assert_eq!(breaker.state().await?, CircuitState::Open);
    assert!(cache::lock(&breaker.key("probe"), 1.seconds())?.acquire().await?);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_probe_failing_with_a_rate_limit_stays_half_open_and_frees_the_probe(
    app: Application,
) -> laravel::Result<()> {
    let breaker = half_open(&app, "mailgun").await?;

    app.job(CallService::failing("mailgun", 429)).await.assert_failed();

    assert_eq!(breaker.state().await?, CircuitState::HalfOpen);
    app.job(CallService::new("mailgun")).await.assert_succeeded();
    assert_eq!(breaker.state().await?, CircuitState::Closed);

    Ok(())
}

#[laravel::test]
async fn a_listener_that_fails_on_a_failed_probe_changes_nothing() -> laravel::Result<()> {
    let app = configure()
        .with_events(|events, _| {
            events.listen(async |_event: Event<CircuitBreakerOpened>| -> laravel::Result<()> {
                Err(laravel::Error::msg("the pager is down"))
            });
        })
        .create();

    app.scope(async || {
        let breaker = half_open(&app, "mailgun").await?;

        app.job(CallService::failing("mailgun", 503)).await.assert_failed();

        assert_eq!(breaker.state().await?, CircuitState::Open);
        assert!(cache::lock(&breaker.key("probe"), 1.seconds())?.acquire().await?);

        Ok(())
    })
    .await
}

/// Closes the circuit after three successful probes, and lets a probe through only while
/// `open_doors` is set.
struct RampUp {
    open_doors: bool,
}

#[async_trait]
impl RecoveryStrategy for RampUp {
    async fn allows_attempt(&self, _breaker: &CircuitBreaker) -> laravel::Result<bool> {
        Ok(self.open_doors)
    }

    async fn record_success(&self, breaker: &CircuitBreaker) -> laravel::Result<bool> {
        let successes = cache::increment_or_add(&breaker.key("ramp"), 1, 1.minutes()).await?;

        Ok(successes >= 3)
    }

    async fn record_failure(&self, _breaker: &CircuitBreaker) -> laravel::Result<()> {
        Ok(())
    }
}

fn with_strategies() -> Application {
    configure()
        .with_config(|config, _| {
            config
                .section_mut::<FuseConfig>()
                .service("ramp", Service::new().recovery_strategy(RampUp { open_doors: true }))
                .service("shut", Service::new().recovery_strategy(RampUp { open_doors: false }));
        })
        .create()
}

#[laravel::test(app = with_strategies)]
async fn a_custom_strategy_keeps_the_circuit_half_open_until_it_closes_it(app: Application) -> laravel::Result<()> {
    let breaker = half_open(&app, "ramp").await?;

    for _ in 0..2 {
        app.job(CallService::new("ramp")).await.assert_succeeded();
        assert_eq!(breaker.state().await?, CircuitState::HalfOpen);
    }

    app.job(CallService::new("ramp")).await.assert_succeeded();
    assert_eq!(breaker.state().await?, CircuitState::Closed);

    Ok(())
}

#[laravel::test(app = with_strategies)]
async fn a_custom_strategy_that_denies_the_attempt_releases_the_job(app: Application) -> laravel::Result<()> {
    half_open(&app, "shut").await?;

    app.job(CallService::new("shut")).await.assert_released();

    Ok(())
}
