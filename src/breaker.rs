use std::sync::Arc;
use std::time::Duration;

use laravel::cache;
use serde::{Deserialize, Serialize};

use crate::classifier::{DefaultFailureClassifier, FailureClassifier};
use crate::events::{CircuitBreakerClosed, CircuitBreakerHalfOpen, CircuitBreakerOpened};
use crate::strategy::{ProbeCandidate, RecoveryStrategy, SingleProbe};
use crate::{FuseConfig, threshold};

/// Cache entries without a natural expiry, such as the circuit's state, live this long.
const STATE_TTL: Duration = Duration::from_secs(365 * 24 * 60 * 60);

/// The state of a circuit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CircuitState {
    /// Normal operations. Every job runs, and failures are counted.
    Closed,
    /// Protection mode. Jobs are released without running.
    Open,
    /// Testing recovery. The recovery strategy decides which jobs may run.
    HalfOpen,
}

impl CircuitState {
    /// The state's name, as it is stored and shown: `closed`, `open`, or `half_open`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::Open => "open",
            Self::HalfOpen => "half_open",
        }
    }
}

/// A circuit breaker for one service, with its state kept in the default cache store.
///
/// Create one wherever the application runs, such as in a handler, a command, or a job:
///
/// ```no_run
/// # async fn charge() -> laravel::Result<()> { Ok(()) }
/// # async fn fallback() -> laravel::Result<()> { Ok(()) }
/// # async fn example() -> laravel::Result<()> {
/// let breaker = fuse::CircuitBreaker::new("stripe");
///
/// if breaker.is_open().await? {
///     return fallback().await;
/// }
///
/// match charge().await {
///     Ok(()) => breaker.record_success().await,
///     Err(error) => {
///         breaker.record_failure(Some(&error)).await?;
///         Err(error)
///     }
/// }
/// # }
/// ```
pub struct CircuitBreaker {
    service: String,
    threshold: u32,
    timeout: Duration,
    min_requests: u64,
    window: u64,
    release: Duration,
    configured_probe_lock_ttl: Duration,
    probe_lock_ttl: Duration,
    cache_prefix: String,
    failure_classifier: Arc<dyn FailureClassifier>,
    recovery_strategy: Arc<dyn RecoveryStrategy>,
}

impl CircuitBreaker {
    /// The breaker of a service, with the settings in [`FuseConfig`]. A service that isn't
    /// configured uses the defaults.
    ///
    /// # Panics
    ///
    /// Panics outside an application context, or when the application doesn't register
    /// [`FuseServiceProvider`](crate::FuseServiceProvider).
    #[must_use]
    pub fn new(service: impl Into<String>) -> Self {
        Self::from_config(service.into(), laravel::config().section::<FuseConfig>())
    }

    pub(crate) fn from_config(service: String, config: &FuseConfig) -> Self {
        let settings = config.get(&service).cloned().unwrap_or_default();
        let probe_lock_ttl = whole_seconds(*settings.probe_lock_ttl.unwrap_or(config.default_probe_lock_ttl));

        Self {
            threshold: threshold::current(config, &settings),
            timeout: *settings.timeout.unwrap_or(config.default_timeout),
            min_requests: settings.min_requests.unwrap_or(config.default_min_requests),
            window: whole_seconds(*settings.window.unwrap_or(config.default_window)).as_secs(),
            release: *settings.release.unwrap_or(config.default_release),
            configured_probe_lock_ttl: probe_lock_ttl,
            probe_lock_ttl,
            cache_prefix: config.cache_prefix.clone(),
            failure_classifier: settings
                .failure_classifier
                .unwrap_or_else(|| Arc::new(DefaultFailureClassifier)),
            recovery_strategy: settings.recovery_strategy.unwrap_or_else(|| Arc::new(SingleProbe)),
            service,
        }
    }

    /// Override the service's failure-tracking window.
    #[must_use]
    pub fn window(mut self, window: Duration) -> Self {
        self.window = whole_seconds(window).as_secs();
        self
    }

    /// Override how long a job waits before it runs again while the circuit is open.
    #[must_use]
    pub const fn release(mut self, release: Duration) -> Self {
        self.release = release;
        self
    }

    /// Hold the probe lock for at least the job's timeout plus 5 seconds, so a slow probe can't
    /// outlive its lock.
    #[must_use]
    pub fn job_timeout(mut self, timeout: Duration) -> Self {
        self.probe_lock_ttl = if timeout.is_zero() {
            self.configured_probe_lock_ttl
        } else {
            self.configured_probe_lock_ttl
                .max(whole_seconds(timeout) + Duration::from_secs(5))
        };
        self
    }

    /// The service's name.
    #[must_use]
    pub fn service(&self) -> &str {
        &self.service
    }

    /// How long the circuit stays open before it lets a probe through.
    #[must_use]
    pub const fn timeout(&self) -> Duration {
        self.timeout
    }

    /// How long a job waits before it runs again while the circuit is open.
    #[must_use]
    pub const fn release_delay(&self) -> Duration {
        self.release
    }

    /// How long the half-open probe lock is held.
    #[must_use]
    pub const fn probe_lock_ttl(&self) -> Duration {
        self.probe_lock_ttl
    }

    /// The prefix of the breaker's cache keys.
    #[must_use]
    pub fn cache_prefix(&self) -> &str {
        &self.cache_prefix
    }

    /// The service's recovery strategy.
    #[must_use]
    pub fn recovery_strategy(&self) -> &dyn RecoveryStrategy {
        &*self.recovery_strategy
    }

    /// The cache key of this breaker for `suffix`. Recovery strategies use it to namespace
    /// their own keys.
    #[must_use]
    pub fn key(&self, suffix: &str) -> String {
        format!("{}:{}:{suffix}", self.cache_prefix, self.service)
    }

    /// Whether the circuit is open. Once the timeout has passed, this moves an open circuit to
    /// half-open and returns `false`.
    ///
    /// # Errors
    ///
    /// Fails when the cache can't be read or written.
    pub async fn is_open(&self) -> laravel::Result<bool> {
        let state = self.state().await?;

        if state != CircuitState::Open {
            return Ok(false);
        }

        if self.timed_out(state).await? {
            self.transition_to(CircuitState::HalfOpen, Trip::default()).await?;

            return Ok(!self.is_half_open().await?);
        }

        Ok(true)
    }

    /// Whether the circuit is half-open.
    ///
    /// # Errors
    ///
    /// Fails when the cache can't be read.
    pub async fn is_half_open(&self) -> laravel::Result<bool> {
        Ok(self.state().await? == CircuitState::HalfOpen)
    }

    /// Whether the circuit is closed.
    ///
    /// # Errors
    ///
    /// Fails when the cache can't be read.
    pub async fn is_closed(&self) -> laravel::Result<bool> {
        Ok(self.state().await? == CircuitState::Closed)
    }

    /// The circuit's state.
    ///
    /// # Errors
    ///
    /// Fails when the cache can't be read.
    pub async fn state(&self) -> laravel::Result<CircuitState> {
        Ok(cache::get(&self.key("state")).await?.unwrap_or(CircuitState::Closed))
    }

    /// Record a successful attempt. A success in half-open asks the recovery strategy whether
    /// to close the circuit.
    ///
    /// # Errors
    ///
    /// Fails when the cache can't be read or written. A failure to count the attempt doesn't
    /// stop a half-open circuit from closing.
    pub async fn record_success(&self) -> laravel::Result<()> {
        let counted = self.increment_attempts().await;

        if self.state().await? == CircuitState::HalfOpen && self.recovery_strategy.record_success(self).await? {
            self.transition_to(CircuitState::Closed, Trip::default()).await?;
        }

        counted
    }

    /// Record a failed attempt, and trip the circuit once the window's failure rate reaches the
    /// threshold. An error the service's failure classifier doesn't count only counts as an
    /// attempt. Pass `None` to count a failure without classifying it.
    ///
    /// # Errors
    ///
    /// Fails when the cache can't be read or written.
    pub async fn record_failure(&self, error: Option<&laravel::Error>) -> laravel::Result<()> {
        if error.is_some_and(|error| !self.failure_classifier.should_count(error)) {
            return self.increment_attempts().await;
        }

        if self.state().await? == CircuitState::HalfOpen {
            let trip = Trip {
                failure_rate: 100.0,
                attempts: 1,
                failures: 1,
            };
            self.transition_to(CircuitState::Open, trip).await?;

            return self.recovery_strategy.record_failure(self).await;
        }

        let window = self.current_window();
        let attempts = self.increment(&format!("attempts:{window}")).await?;
        let failures = self.increment(&format!("failures:{window}")).await?;
        let failure_rate = failure_rate(attempts, failures);

        if attempts >= self.min_requests && failure_rate >= f64::from(self.threshold) {
            let trip = Trip {
                failure_rate,
                attempts,
                failures,
            };
            self.transition_to(CircuitState::Open, trip).await?;
        }

        Ok(())
    }

    /// The circuit's state and the current window's counts.
    ///
    /// # Errors
    ///
    /// Fails when the cache can't be read.
    pub async fn stats(&self) -> laravel::Result<Stats> {
        let window = self.current_window();
        let attempts: u64 = cache::get(&self.key(&format!("attempts:{window}"))).await?.unwrap_or(0);
        let failures: u64 = cache::get(&self.key(&format!("failures:{window}"))).await?.unwrap_or(0);
        let opened_at: Option<i64> = cache::get(&self.key("opened_at")).await?;
        let state = self.state().await?;

        let probe_candidate = match state {
            CircuitState::Closed => None,
            _ => self.recovery_strategy.candidate(self).await?,
        };

        Ok(Stats {
            state,
            attempts,
            failures,
            failure_rate: (failure_rate(attempts, failures) * 10.0).round() / 10.0,
            opened_at,
            recovery_at: opened_at.map(|opened_at| opened_at + seconds(self.timeout)),
            timeout: self.timeout.as_secs(),
            threshold: self.threshold,
            min_requests: self.min_requests,
            window: self.window,
            probe_candidate,
        })
    }

    /// Close the circuit and clear the current window's counts, the probe lock, and the
    /// elected probe.
    ///
    /// # Errors
    ///
    /// Fails when the cache can't be written.
    pub async fn reset(&self) -> laravel::Result<()> {
        let window = self.current_window();

        cache::forget(&self.key("state")).await?;
        cache::forget(&self.key("opened_at")).await?;
        cache::forget(&self.key(&format!("attempts:{window}"))).await?;
        cache::forget(&self.key(&format!("failures:{window}"))).await?;
        cache::lock(&self.key("probe"), Duration::from_secs(1))?
            .force_release()
            .await?;
        cache::lock(&self.key("transition"), Duration::from_secs(1))?
            .force_release()
            .await?;

        self.recovery_strategy.forget_candidate(self).await
    }

    /// Open the circuit now. Returns whether the state changed.
    ///
    /// # Errors
    ///
    /// Fails when the cache can't be read or written.
    pub async fn force_open(&self) -> laravel::Result<bool> {
        self.transition_to(CircuitState::Open, Trip::default()).await
    }

    /// Close the circuit now. Returns whether the state changed.
    ///
    /// # Errors
    ///
    /// Fails when the cache can't be read or written.
    pub async fn force_close(&self) -> laravel::Result<bool> {
        let changed = self.transition_to(CircuitState::Closed, Trip::default()).await?;

        if !changed && self.is_closed().await? {
            self.forget_candidate().await;
        }

        Ok(changed)
    }

    async fn transition_to(&self, new_state: CircuitState, trip: Trip) -> laravel::Result<bool> {
        let changed = cache::lock(&self.key("transition"), Duration::from_secs(5))?
            .get(async || {
                let current = self.state().await?;

                if current == new_state {
                    return Ok(false);
                }

                // A failed probe may have reopened the circuit since the caller saw its timeout
                // pass, so check the timeout again under the lock.
                if new_state == CircuitState::HalfOpen && !self.timed_out(current).await? {
                    return Ok(false);
                }

                if current == CircuitState::Closed && new_state == CircuitState::Open {
                    self.forget_candidate().await;
                }

                cache::put(&self.key("state"), new_state, STATE_TTL).await?;

                match new_state {
                    CircuitState::Open => cache::put(&self.key("opened_at"), now(), STATE_TTL).await?,
                    CircuitState::Closed => {
                        cache::forget(&self.key("opened_at")).await?;
                        self.forget_candidate().await;
                    }
                    CircuitState::HalfOpen => {}
                }

                Ok(true)
            })
            .await?
            .unwrap_or(false);

        if changed && let Err(error) = self.dispatch(new_state, trip).await {
            laravel::report(error);
        }

        Ok(changed)
    }

    async fn dispatch(&self, state: CircuitState, trip: Trip) -> laravel::Result<()> {
        let service = self.service.clone();

        match state {
            CircuitState::Open => {
                CircuitBreakerOpened {
                    service,
                    failure_rate: trip.failure_rate,
                    attempts: trip.attempts,
                    failures: trip.failures,
                }
                .dispatch()
                .await
            }
            CircuitState::HalfOpen => CircuitBreakerHalfOpen { service }.dispatch().await,
            CircuitState::Closed => CircuitBreakerClosed { service }.dispatch().await,
        }
    }

    /// Whether a circuit in `state` is open and has been for its timeout.
    async fn timed_out(&self, state: CircuitState) -> laravel::Result<bool> {
        if state != CircuitState::Open {
            return Ok(false);
        }

        let opened_at: Option<i64> = cache::get(&self.key("opened_at")).await?;

        Ok(opened_at.is_some_and(|opened_at| now() - opened_at >= seconds(self.timeout)))
    }

    async fn forget_candidate(&self) {
        if let Err(error) = self.recovery_strategy.forget_candidate(self).await {
            laravel::report(error);
        }
    }

    async fn increment_attempts(&self) -> laravel::Result<()> {
        self.increment(&format!("attempts:{}", self.current_window())).await?;

        Ok(())
    }

    async fn increment(&self, suffix: &str) -> laravel::Result<u64> {
        let key = self.key(suffix);
        let ttl = Duration::from_secs(self.window * 2);

        let count = cache::increment_or_add(&key, 1, ttl).await?;
        cache::touch(&key, ttl).await?;

        Ok(u64::try_from(count).unwrap_or(0))
    }

    fn current_window(&self) -> i64 {
        now().div_euclid(i64::try_from(self.window).unwrap_or(i64::MAX))
    }
}

/// A circuit's state and the current window's counts, as [`CircuitBreaker::stats`] reports
/// them.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Stats {
    /// The circuit's state.
    pub state: CircuitState,
    /// Attempts in the current window.
    pub attempts: u64,
    /// Counted failures in the current window.
    pub failures: u64,
    /// The current window's failure percentage, to one decimal place.
    pub failure_rate: f64,
    /// When the circuit opened, in seconds since the Unix epoch.
    pub opened_at: Option<i64>,
    /// When the circuit will let a probe through, in seconds since the Unix epoch.
    pub recovery_at: Option<i64>,
    /// The timeout, in seconds.
    pub timeout: u64,
    /// The failure threshold that applies now, as a percentage.
    pub threshold: u32,
    /// Attempts a window needs before its failure rate is evaluated.
    pub min_requests: u64,
    /// The failure-tracking window, in seconds.
    pub window: u64,
    /// The job elected to probe, when the recovery strategy elects one.
    pub probe_candidate: Option<ProbeCandidate>,
}

#[derive(Clone, Copy, Debug, Default)]
struct Trip {
    failure_rate: f64,
    attempts: u64,
    failures: u64,
}

#[expect(clippy::cast_precision_loss, reason = "window counts stay far below 2^52")]
fn failure_rate(attempts: u64, failures: u64) -> f64 {
    if attempts == 0 {
        return 0.0;
    }

    failures as f64 / attempts as f64 * 100.0
}

fn now() -> i64 {
    laravel::now().timestamp().as_second()
}

fn seconds(duration: Duration) -> i64 {
    i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
}

fn whole_seconds(duration: Duration) -> Duration {
    Duration::from_secs(duration.as_secs().max(1))
}
