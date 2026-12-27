mod common;

use std::sync::Mutex;
use std::time::Duration;

use common::{ChargeCustomer, configure};
use fuse::{CircuitBreaker, CircuitState, HeldJob, OldestJobProbe, RecoveryStrategy, SingleProbe};
use laravel::cache::{self, MemoryStore, Store};
use laravel::config::cache::StoreConfig;
use laravel::testing::prelude::*;

/// Key suffixes and the values to write to each such key right after its next read, as a failed probe
/// reopening the circuit between two steps would. Tests run in parallel, so each hooks a key of
/// its own service.
static REOPEN_AFTER_READ: Mutex<Vec<(&str, String)>> = Mutex::new(Vec::new());

#[derive(Default)]
struct HookedStore(MemoryStore);

impl Store for HookedStore {
    async fn get(&self, key: &str) -> laravel::Result<Option<String>> {
        let value = self.0.get(key).await?;

        let reopened = {
            let mut hooks = REOPEN_AFTER_READ.lock().unwrap();
            let hooked = hooks.iter().position(|(suffix, _)| key.ends_with(*suffix));
            hooked.map(|index| hooks.swap_remove(index))
        };
        if let Some((_, reopened)) = reopened {
            self.0.put(key, reopened, Duration::from_secs(3600)).await?;
        }

        Ok(value)
    }

    async fn put(&self, key: &str, value: String, ttl: Duration) -> laravel::Result<()> {
        self.0.put(key, value, ttl).await
    }

    async fn add(&self, key: &str, value: String, ttl: Duration) -> laravel::Result<bool> {
        self.0.add(key, value, ttl).await
    }

    async fn increment(&self, key: &str, by: i64) -> laravel::Result<Option<i64>> {
        self.0.increment(key, by).await
    }

    async fn forget(&self, key: &str) -> laravel::Result<bool> {
        self.0.forget(key).await
    }

    async fn flush(&self) -> laravel::Result<()> {
        self.0.flush().await
    }

    async fn acquire_lock(&self, name: &str, owner: &str, ttl: Duration) -> laravel::Result<bool> {
        self.0.acquire_lock(name, owner, ttl).await
    }

    async fn release_lock(&self, name: &str, owner: &str) -> laravel::Result<bool> {
        self.0.release_lock(name, owner).await
    }

    async fn force_release_lock(&self, name: &str) -> laravel::Result<()> {
        self.0.force_release_lock(name).await
    }

    async fn refresh_lock(&self, name: &str, owner: &str, ttl: Duration) -> laravel::Result<bool> {
        self.0.refresh_lock(name, owner, ttl).await
    }

    async fn lock_owner(&self, name: &str) -> laravel::Result<Option<String>> {
        self.0.lock_owner(name).await
    }
}

fn with_hooked_cache() -> Application {
    configure()
        .with_services(|app| {
            app.cache()
                .extend("hooked", async |_app, _definition| Ok(HookedStore::default()));
        })
        .with_config(|config, _| {
            config.cache.add_store("hooked", StoreConfig::custom("hooked"));
            config.cache.default = "hooked".to_owned();
        })
        .create()
}

async fn probe_lock_is_free(breaker: &CircuitBreaker) -> laravel::Result<bool> {
    cache::lock(&breaker.key("probe"), 1.seconds())?.acquire().await
}

#[laravel::test(app = common::create)]
async fn a_job_that_takes_the_probe_lock_after_the_circuit_reopened_does_not_probe(
    app: Application,
) -> laravel::Result<()> {
    for service in ["stripe", "orders"] {
        let breaker = CircuitBreaker::new(service);
        breaker.force_open().await?;
        app.travel(breaker.timeout());
        assert!(!breaker.is_open().await?);

        // The job saw the circuit half-open, then a failed probe reopened it.
        breaker.force_open().await?;

        let allowed = if service == "orders" {
            let job = HeldJob {
                id: "01a27fc5-0287-7259-a5f9-99feaca36f52".into(),
                dispatched_at: 1,
                name: "app::jobs::SyncOrder".into(),
            };
            OldestJobProbe.allows_attempt_for(&breaker, &job).await?
        } else {
            SingleProbe.allows_attempt(&breaker).await?
        };

        assert!(!allowed, "{service}: the job was allowed to probe an open circuit");
        assert!(
            probe_lock_is_free(&breaker).await?,
            "{service}: the probe lock is still held"
        );
    }

    Ok(())
}

#[laravel::test(app = with_hooked_cache)]
async fn a_circuit_reopened_after_its_timeout_was_read_stays_open(app: Application) -> laravel::Result<()> {
    let breaker = CircuitBreaker::new("postmark");
    breaker.force_open().await?;
    app.travel(breaker.timeout() + Duration::from_secs(1));

    REOPEN_AFTER_READ.lock().unwrap().push((
        ":postmark:opened_at",
        laravel::now().timestamp().as_second().to_string(),
    ));

    assert!(
        breaker.is_open().await?,
        "is_open reported false for a circuit a failed probe just reopened"
    );
    assert_eq!(breaker.state().await?, CircuitState::Open);

    Ok(())
}

#[laravel::test(app = with_hooked_cache)]
async fn a_job_is_held_when_a_probe_reopens_the_circuit_while_it_is_admitted(app: Application) -> laravel::Result<()> {
    let breaker = CircuitBreaker::new("stripe");
    breaker.force_open().await?;
    app.travel(breaker.timeout());
    assert!(!breaker.is_open().await?);

    // The job reads the circuit half-open, then a failed probe on another worker reopens it.
    REOPEN_AFTER_READ
        .lock()
        .unwrap()
        .push((":stripe:state", serde_json::to_string(&CircuitState::Open)?));

    app.job(ChargeCustomer { failing: false })
        .await
        .assert_released_after(20.seconds());
    assert_eq!(breaker.state().await?, CircuitState::Open);
    assert!(probe_lock_is_free(&breaker).await?, "the probe lock is still held");

    Ok(())
}
