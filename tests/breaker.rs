mod common;

use common::{ChargeCustomer, configure};
use fuse::events::{CircuitBreakerClosed, CircuitBreakerHalfOpen, CircuitBreakerOpened};
use fuse::{CircuitBreaker, CircuitState, FuseConfig, OldestJobProbe, Service};
use laravel::event;
use laravel::http::{StatusCode, client};
use laravel::testing::prelude::*;

fn failure() -> laravel::Error {
    laravel::Error::msg("connection refused")
}

#[laravel::test(app = common::create)]
async fn the_circuit_stays_closed_below_min_requests(_app: Application) -> laravel::Result<()> {
    let breaker = CircuitBreaker::new("stripe");

    for _ in 0..3 {
        breaker.record_failure(Some(&failure())).await?;
    }

    assert_eq!(breaker.state().await?, CircuitState::Closed);

    breaker.record_failure(Some(&failure())).await?;

    assert_eq!(breaker.state().await?, CircuitState::Open);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn the_circuit_trips_at_exactly_the_threshold(_app: Application) -> laravel::Result<()> {
    let breaker = CircuitBreaker::new("stripe");

    breaker.record_success().await?;
    breaker.record_success().await?;
    breaker.record_failure(Some(&failure())).await?;
    assert_eq!(breaker.state().await?, CircuitState::Closed);

    breaker.record_failure(Some(&failure())).await?;

    let stats = breaker.stats().await?;
    assert_eq!(stats.state, CircuitState::Open);
    assert_eq!((stats.attempts, stats.failures), (4, 2));
    assert!((stats.failure_rate - 50.0).abs() < f64::EPSILON);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_rate_below_the_threshold_keeps_the_circuit_closed(_app: Application) -> laravel::Result<()> {
    let breaker = CircuitBreaker::new("stripe");

    for _ in 0..3 {
        breaker.record_success().await?;
    }
    for _ in 0..2 {
        breaker.record_failure(Some(&failure())).await?;
    }

    assert_eq!(breaker.state().await?, CircuitState::Closed);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn failures_in_an_earlier_window_do_not_count(app: Application) -> laravel::Result<()> {
    let breaker = CircuitBreaker::new("stripe");

    for _ in 0..3 {
        breaker.record_failure(Some(&failure())).await?;
    }

    app.travel(2.minutes());
    breaker.record_failure(Some(&failure())).await?;

    let stats = breaker.stats().await?;
    assert_eq!(stats.state, CircuitState::Closed);
    assert_eq!(stats.attempts, 1);

    Ok(())
}

async fn http_error(status: u16) -> laravel::Error {
    client::get(format!("https://api.example.com/{status}"))
        .ensure_successful()
        .await
        .expect_err("the fake answers with an error status")
        .into()
}

#[laravel::test(app = common::create)]
async fn rate_limits_and_auth_errors_count_only_as_attempts(_app: Application) -> laravel::Result<()> {
    let _http = client::fake()
        .with("api.example.com/429", 429)
        .with("api.example.com/401", 401)
        .with("api.example.com/403", 403)
        .with("api.example.com/404", 404)
        .with("api.example.com/503", 503);
    let breaker = CircuitBreaker::new("stripe");

    for status in [429, 401, 403] {
        breaker.record_failure(Some(&http_error(status).await)).await?;
    }
    breaker
        .record_failure(Some(&laravel::abort(StatusCode::TOO_MANY_REQUESTS)))
        .await?;

    let stats = breaker.stats().await?;
    assert_eq!(stats.state, CircuitState::Closed);
    assert_eq!((stats.attempts, stats.failures), (4, 0));

    breaker.record_failure(Some(&http_error(404).await)).await?;
    breaker.record_failure(Some(&http_error(503).await)).await?;
    breaker.record_failure(Some(&laravel::abort(401))).await?;
    assert_eq!(breaker.stats().await?.failures, 3);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn the_circuit_goes_half_open_after_the_timeout(app: Application) -> laravel::Result<()> {
    let events = event::fake();
    let breaker = CircuitBreaker::new("stripe");
    breaker.force_open().await?;

    app.travel(29.seconds());
    assert!(breaker.is_open().await?);

    app.travel(1.seconds());
    assert!(!breaker.is_open().await?);
    assert!(breaker.is_half_open().await?);

    events.assert_dispatched_where::<CircuitBreakerHalfOpen>(|event| event.service == "stripe");

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_half_open_success_closes_and_a_failure_reopens(app: Application) -> laravel::Result<()> {
    let events = event::fake();
    let breaker = CircuitBreaker::new("stripe");

    breaker.force_open().await?;
    app.travel(30.seconds());
    breaker.is_open().await?;
    breaker.record_failure(Some(&failure())).await?;

    assert_eq!(breaker.state().await?, CircuitState::Open);
    events.assert_dispatched_where::<CircuitBreakerOpened>(|event| event.attempts == 1 && event.failure_rate == 100.0);

    app.travel(30.seconds());
    breaker.is_open().await?;
    breaker.record_success().await?;

    assert_eq!(breaker.state().await?, CircuitState::Closed);
    assert_eq!(breaker.stats().await?.opened_at, None);
    events.assert_dispatched_times::<CircuitBreakerClosed>(1);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn tripping_dispatches_the_counts(_app: Application) -> laravel::Result<()> {
    let events = event::fake();
    let breaker = CircuitBreaker::new("stripe");

    breaker.record_success().await?;
    for _ in 0..3 {
        breaker.record_failure(Some(&failure())).await?;
    }

    events.assert_dispatched_where::<CircuitBreakerOpened>(|event| {
        event.service == "stripe" && event.attempts == 4 && event.failures == 3 && event.failure_rate == 75.0
    });

    Ok(())
}

#[laravel::test(app = common::create)]
async fn forcing_reports_whether_the_state_changed(_app: Application) -> laravel::Result<()> {
    let breaker = CircuitBreaker::new("stripe");

    assert!(breaker.force_open().await?);
    assert!(!breaker.force_open().await?);
    assert!(breaker.force_close().await?);
    assert!(!breaker.force_close().await?);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn reset_closes_and_clears_counts(_app: Application) -> laravel::Result<()> {
    let breaker = CircuitBreaker::new("stripe");
    for _ in 0..4 {
        breaker.record_failure(Some(&failure())).await?;
    }

    breaker.reset().await?;

    let stats = breaker.stats().await?;
    assert_eq!(stats.state, CircuitState::Closed);
    assert_eq!((stats.attempts, stats.failures), (0, 0));

    Ok(())
}

#[laravel::test]
async fn peak_hours_use_their_own_threshold_across_midnight() {
    let app = configure()
        .with_config(|config, _| {
            config.section_mut::<FuseConfig>().service(
                "night",
                Service::new().threshold(40).peak_hours_threshold(80).peak_hours(22, 6),
            );
        })
        .create();

    app.scope(async || {
        for (hour, expected) in [(21, 40), (22, 80), (3, 80), (6, 80), (7, 40)] {
            app.travel_to(
                format!("2026-12-06T{hour:02}:30:00Z")
                    .parse::<laravel::time::Timestamp>()
                    .unwrap(),
            );

            assert_eq!(fuse::threshold::for_service("night"), expected, "at {hour}:30");
        }
    })
    .await;
}

#[laravel::test(app = common::create)]
async fn unconfigured_services_use_the_defaults(_app: Application) -> laravel::Result<()> {
    let stats = CircuitBreaker::new("webhook:42").stats().await?;

    assert_eq!(
        (stats.threshold, stats.timeout, stats.min_requests, stats.window),
        (50, 60, 10, 60)
    );

    Ok(())
}

#[laravel::test(app = common::create)]
async fn the_middleware_releases_jobs_while_open(app: Application) -> laravel::Result<()> {
    CircuitBreaker::new("stripe").force_open().await?;

    app.job(ChargeCustomer { failing: false })
        .await
        .assert_released_after(20.seconds());

    Ok(())
}

#[laravel::test(app = common::create)]
async fn the_middleware_records_outcomes_while_closed(app: Application) -> laravel::Result<()> {
    app.job(ChargeCustomer { failing: false }).await.assert_succeeded();
    app.job(ChargeCustomer { failing: true }).await.assert_failed();

    let stats = CircuitBreaker::new("stripe").stats().await?;
    assert_eq!((stats.attempts, stats.failures), (2, 1));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn the_middleware_trips_the_circuit_then_holds_jobs(app: Application) -> laravel::Result<()> {
    for _ in 0..4 {
        app.job(ChargeCustomer { failing: true }).await.assert_failed();
    }

    app.job(ChargeCustomer { failing: true }).await.assert_released();

    Ok(())
}

#[laravel::test(app = common::create)]
async fn only_one_probe_runs_while_half_open(app: Application) -> laravel::Result<()> {
    let breaker = CircuitBreaker::new("stripe");
    breaker.force_open().await?;
    app.travel(30.seconds());
    breaker.is_open().await?;

    let probe_lock = laravel::cache::lock(&breaker.key("probe"), 60.seconds())?;
    assert!(probe_lock.acquire().await?);

    app.job(ChargeCustomer { failing: false }).await.assert_released();

    probe_lock.force_release().await?;
    app.job(ChargeCustomer { failing: false }).await.assert_succeeded();
    assert_eq!(breaker.state().await?, CircuitState::Closed);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn the_kill_switch_bypasses_the_breaker(app: Application) -> laravel::Result<()> {
    CircuitBreaker::new("stripe").force_open().await?;
    laravel::cache::put("fuse:enabled", false, 1.hours()).await?;

    app.job(ChargeCustomer { failing: false }).await.assert_succeeded();

    Ok(())
}

#[laravel::test(app = common::create)]
async fn the_oldest_held_job_becomes_the_probe(_app: Application) -> laravel::Result<()> {
    use fuse::{HeldJob, RecoveryStrategy};

    let breaker = CircuitBreaker::new("orders");
    breaker.force_open().await?;

    let job = |id: &str, dispatched_at| HeldJob {
        id: id.into(),
        dispatched_at,
        name: "ChargeCustomer".into(),
    };

    OldestJobProbe.observe_held_job(&breaker, &job("b", 2_000)).await?;
    OldestJobProbe.observe_held_job(&breaker, &job("a", 1_000)).await?;
    OldestJobProbe.observe_held_job(&breaker, &job("c", 3_000)).await?;

    assert_eq!(
        OldestJobProbe.candidate(&breaker).await?.map(|candidate| candidate.id),
        Some("a".into())
    );

    breaker.force_close().await?;
    assert_eq!(OldestJobProbe.candidate(&breaker).await?, None);

    Ok(())
}
