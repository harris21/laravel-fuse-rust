use std::time::Duration;

use laravel::config::queue::ConnectionConfig;
use laravel::queue::{Attempt, Middleware, Next};
use laravel::time::ExactDuration;

use crate::{CircuitBreaker, CircuitState, HeldJob};

/// Job middleware that protects a job with a service's circuit breaker.
///
/// While the circuit is closed, the job runs and its outcome is recorded. While it is open, the
/// job is released without running. While it is half-open, the service's recovery strategy
/// decides whether this job is the probe:
///
/// ```no_run
/// use fuse::CircuitBreakerMiddleware;
/// use laravel::queue::{IntoMiddleware, Queueable, job};
/// use laravel::time::ToSpan;
///
/// #[derive(Queueable)]
/// pub struct ChargeCustomer {
///     pub order_id: i64,
/// }
///
/// #[job(retry_for = 1.hours(), max_errors = 3)]
/// impl ChargeCustomer {
///     fn middleware(&self) -> impl IntoMiddleware {
///         CircuitBreakerMiddleware::new("stripe").release(20.seconds())
///     }
///
///     async fn handle(self) -> laravel::Result<()> {
///         // Charge the customer...
///         Ok(())
///     }
/// }
/// ```
///
/// When a cache call fails while the middleware decides whether the job may run, it reports the
/// error and releases the job, so the error doesn't count toward the job's `max_errors`. On the
/// `sync` connection, which doesn't run released jobs again, it returns the error instead.
#[derive(Clone, Debug)]
pub struct CircuitBreakerMiddleware {
    service: String,
    release: Option<Duration>,
    window: Option<Duration>,
    job_timeout: Option<Duration>,
}

enum Admission {
    Hold,
    Probe,
    Run,
}

impl CircuitBreakerMiddleware {
    /// Protect the job with the circuit breaker of `service`.
    #[must_use]
    pub fn new(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
            release: None,
            window: None,
            job_timeout: None,
        }
    }

    /// How long the job waits before it runs again while the circuit is open, overriding the
    /// service's `release`.
    #[must_use]
    pub fn release(mut self, release: impl Into<ExactDuration>) -> Self {
        self.release = Some(*release.into());
        self
    }

    /// The failure-tracking window for this service, overriding its configured `window`.
    #[must_use]
    pub fn window(mut self, window: impl Into<ExactDuration>) -> Self {
        self.window = Some(*window.into());
        self
    }

    /// The job's `timeout`, so a probe holds its lock for at least the timeout plus 5 seconds.
    #[must_use]
    pub fn job_timeout(mut self, timeout: impl Into<ExactDuration>) -> Self {
        self.job_timeout = Some(*timeout.into());
        self
    }

    fn breaker(&self) -> CircuitBreaker {
        let mut breaker = CircuitBreaker::new(self.service.clone());

        if let Some(window) = self.window {
            breaker = breaker.window(window);
        }

        if let Some(release) = self.release {
            breaker = breaker.release(release);
        }

        if let Some(timeout) = self.job_timeout {
            breaker = breaker.job_timeout(timeout);
        }

        breaker
    }
}

impl Middleware for CircuitBreakerMiddleware {
    async fn handle(self, attempt: &Attempt, next: Next) -> laravel::Result<()> {
        if !crate::is_enabled().await {
            return next.run().await;
        }

        let breaker = self.breaker();
        let job = HeldJob::from_attempt(attempt);

        let admission = match admit(&breaker, &job).await {
            Ok(admission) => admission,
            Err(error) if runs_inline(attempt) => return Err(error),
            Err(error) => {
                laravel::report(error);
                Admission::Hold
            }
        };

        match admission {
            Admission::Hold => {
                attempt.release(breaker.release_delay());
                Ok(())
            }
            Admission::Probe => run(next, &breaker, true).await,
            Admission::Run => run(next, &breaker, false).await,
        }
    }
}

/// Whether the attempt's connection uses the `sync` driver, which drops released jobs. The
/// connection's name may be anything.
fn runs_inline(attempt: &Attempt) -> bool {
    matches!(
        laravel::config().queue.connections.get(attempt.connection()),
        Some(ConnectionConfig::Sync)
    )
}

async fn admit(breaker: &CircuitBreaker, job: &HeldJob) -> laravel::Result<Admission> {
    let strategy = breaker.recovery_strategy();

    // A failed probe on another worker can reopen the circuit after `is_open` returns, so only a
    // circuit that still reads closed lets the job run.
    let state = if breaker.is_open().await? {
        CircuitState::Open
    } else {
        breaker.state().await?
    };

    match state {
        CircuitState::Closed => Ok(Admission::Run),
        CircuitState::Open => {
            strategy.observe_held_job(breaker, job).await?;

            Ok(Admission::Hold)
        }
        CircuitState::HalfOpen => Ok(if strategy.allows_attempt_for(breaker, job).await? {
            Admission::Probe
        } else {
            Admission::Hold
        }),
    }
}

async fn run(next: Next, breaker: &CircuitBreaker, probe: bool) -> laravel::Result<()> {
    if let Err(error) = next.run().await {
        let recorded = if probe {
            record_probe_failure(breaker, &error).await
        } else {
            breaker.record_failure(Some(&error)).await
        };

        if let Err(bookkeeping) = recorded {
            laravel::report(bookkeeping);
        }

        return Err(error);
    }

    if let Err(error) = breaker.record_success().await {
        laravel::report(error);
    }

    Ok(())
}

/// A probe failure the classifier doesn't count leaves the circuit half-open, so the recovery
/// strategy still hears about it and frees the probe slot.
async fn record_probe_failure(breaker: &CircuitBreaker, error: &laravel::Error) -> laravel::Result<()> {
    let before: CircuitState = breaker.state().await?;

    breaker.record_failure(Some(error)).await?;

    if breaker.state().await? == before {
        breaker.recovery_strategy().record_failure(breaker).await?;
    }

    Ok(())
}
