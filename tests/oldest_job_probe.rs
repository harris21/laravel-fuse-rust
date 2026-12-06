mod common;

use common::CallService;
use fuse::{CircuitBreaker, CircuitState, HeldJob, OldestJobProbe, RecoveryStrategy};
use laravel::testing::prelude::*;

fn job(id: &str, dispatched_at: i64) -> HeldJob {
    HeldJob {
        id: id.into(),
        dispatched_at,
        name: "app::jobs::SyncOrder".into(),
    }
}

async fn candidate(breaker: &CircuitBreaker) -> laravel::Result<Option<String>> {
    Ok(OldestJobProbe.candidate(breaker).await?.map(|candidate| candidate.id))
}

/// Open the "orders" circuit and let it see jobs `a` (oldest) and `b` while it is open.
async fn open_with_backlog() -> laravel::Result<CircuitBreaker> {
    let breaker = CircuitBreaker::new("orders");
    breaker.force_open().await?;

    OldestJobProbe.observe_held_job(&breaker, &job("b", 2_000)).await?;
    OldestJobProbe.observe_held_job(&breaker, &job("a", 1_000)).await?;

    Ok(breaker)
}

async fn go_half_open(app: &Application, breaker: &CircuitBreaker) -> laravel::Result<()> {
    app.travel(breaker.timeout());
    assert!(!breaker.is_open().await?);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn only_the_elected_job_probes_and_only_once_at_a_time(app: Application) -> laravel::Result<()> {
    let breaker = open_with_backlog().await?;
    go_half_open(&app, &breaker).await?;

    assert!(!OldestJobProbe.allows_attempt_for(&breaker, &job("b", 2_000)).await?);
    assert!(OldestJobProbe.allows_attempt_for(&breaker, &job("a", 1_000)).await?);
    assert!(
        !OldestJobProbe.allows_attempt_for(&breaker, &job("a", 1_000)).await?,
        "a duplicate delivery of the probe waits while the probe runs"
    );

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_failed_probe_stays_the_candidate(app: Application) -> laravel::Result<()> {
    let breaker = open_with_backlog().await?;
    go_half_open(&app, &breaker).await?;
    assert!(OldestJobProbe.allows_attempt_for(&breaker, &job("a", 1_000)).await?);

    breaker.record_failure(None).await?;
    assert_eq!(breaker.state().await?, CircuitState::Open);

    OldestJobProbe.observe_held_job(&breaker, &job("c", 3_000)).await?;
    assert_eq!(candidate(&breaker).await?.as_deref(), Some("a"));

    go_half_open(&app, &breaker).await?;
    assert!(OldestJobProbe.allows_attempt_for(&breaker, &job("a", 1_000)).await?);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_tie_keeps_the_first_job_seen(_app: Application) -> laravel::Result<()> {
    let breaker = CircuitBreaker::new("orders");
    breaker.force_open().await?;

    OldestJobProbe.observe_held_job(&breaker, &job("first", 1_000)).await?;
    OldestJobProbe.observe_held_job(&breaker, &job("second", 1_000)).await?;

    assert_eq!(candidate(&breaker).await?.as_deref(), Some("first"));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_successful_probe_closes_the_circuit_and_clears_the_candidate(app: Application) -> laravel::Result<()> {
    let breaker = open_with_backlog().await?;
    go_half_open(&app, &breaker).await?;
    assert!(OldestJobProbe.allows_attempt_for(&breaker, &job("a", 1_000)).await?);

    breaker.record_success().await?;

    assert_eq!(breaker.state().await?, CircuitState::Closed);
    assert_eq!(candidate(&breaker).await?, None);
    assert_eq!(OldestJobProbe::service_for_job("fuse", "a").await?, None);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_closed_circuit_elects_nobody_and_reopening_starts_a_fresh_election(
    _app: Application,
) -> laravel::Result<()> {
    let breaker = open_with_backlog().await?;
    breaker.force_close().await?;

    OldestJobProbe.observe_held_job(&breaker, &job("a", 1_000)).await?;
    assert_eq!(candidate(&breaker).await?, None);

    breaker.force_open().await?;
    OldestJobProbe.observe_held_job(&breaker, &job("z", 9_000)).await?;
    assert_eq!(candidate(&breaker).await?.as_deref(), Some("z"));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn the_middleware_elects_held_jobs_and_shows_the_probe(app: Application) -> laravel::Result<()> {
    let breaker = CircuitBreaker::new("orders");
    breaker.force_open().await?;

    app.job(CallService::new("orders")).await.assert_released();

    let probe = breaker.stats().await?.probe_candidate.expect("the held job is elected");
    assert!(probe.name.ends_with("CallService"));

    app.command("fuse:status orders --json")
        .await
        .assert_output_contains("\"probe_candidate\": {")
        .assert_output_contains(&probe.id);
    app.command("fuse:status orders")
        .await
        .assert_output_contains("CallService (0s old)");

    Ok(())
}
