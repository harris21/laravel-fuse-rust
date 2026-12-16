use std::time::Duration;

use async_trait::async_trait;
use laravel::cache;
use laravel::queue::{Attempt, JobId};
use serde::{Deserialize, Serialize};

use crate::CircuitBreaker;

/// Decides how a half-open circuit tests whether its service has recovered.
///
/// Fuse uses [`SingleProbe`] unless a service sets another strategy with
/// [`Service::recovery_strategy`](crate::Service::recovery_strategy). The methods that take a
/// [`HeldJob`] let a strategy tell jobs apart; by default they defer to the others.
#[async_trait]
pub trait RecoveryStrategy: Send + Sync {
    /// Given the breaker in half-open, may this attempt proceed right now?
    async fn allows_attempt(&self, breaker: &CircuitBreaker) -> laravel::Result<bool>;

    /// Called after a half-open attempt succeeds. Return `true` to close the circuit, or `false`
    /// to stay half-open and keep testing.
    async fn record_success(&self, breaker: &CircuitBreaker) -> laravel::Result<bool>;

    /// Called after a half-open attempt fails with an error that counts. The circuit reopens
    /// around this call.
    async fn record_failure(&self, breaker: &CircuitBreaker) -> laravel::Result<()>;

    /// Given the breaker in half-open, may this job proceed right now?
    async fn allows_attempt_for(&self, breaker: &CircuitBreaker, job: &HeldJob) -> laravel::Result<bool> {
        let _ = job;

        self.allows_attempt(breaker).await
    }

    /// Called for every job the middleware holds back while the circuit is open, so the
    /// strategy can learn what is waiting.
    async fn observe_held_job(&self, breaker: &CircuitBreaker, job: &HeldJob) -> laravel::Result<()> {
        let _ = (breaker, job);

        Ok(())
    }

    /// The job currently elected to probe, if any.
    async fn candidate(&self, breaker: &CircuitBreaker) -> laravel::Result<Option<ProbeCandidate>> {
        let _ = breaker;

        Ok(None)
    }

    /// Drop the elected job, so the next held job can be elected.
    async fn forget_candidate(&self, breaker: &CircuitBreaker) -> laravel::Result<()> {
        let _ = breaker;

        Ok(())
    }

    #[doc(hidden)]
    fn tracks_held_jobs(&self) -> bool {
        false
    }
}

/// A queued job as the circuit breaker middleware sees it.
///
/// The ID and dispatch time are set once at dispatch and survive every release, which lets a
/// recovery strategy recognise the same job across cycles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldJob {
    /// The job's ID.
    pub id: String,
    /// When the job was dispatched, in milliseconds since the Unix epoch.
    pub dispatched_at: i64,
    /// The job's registered name.
    pub name: String,
}

impl HeldJob {
    /// The job an attempt belongs to.
    ///
    /// Laravel Rust's job IDs are UUIDv7s generated at dispatch, so the ID carries the dispatch
    /// time. An ID without one falls back to the current time.
    #[must_use]
    pub fn from_attempt(attempt: &Attempt) -> Self {
        let id = attempt.id();

        Self {
            dispatched_at: dispatched_at(id).unwrap_or_else(|| laravel::now().timestamp().as_millisecond()),
            id: id.to_string(),
            name: attempt.name().to_owned(),
        }
    }
}

fn dispatched_at(id: JobId) -> Option<i64> {
    let uuid: uuid::Uuid = id.to_string().parse().ok()?;
    let (seconds, nanos) = uuid.get_timestamp()?.to_unix();

    i64::try_from(seconds * 1000 + u64::from(nanos / 1_000_000)).ok()
}

/// The job elected to probe a half-open circuit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeCandidate {
    /// The job's ID.
    pub id: String,
    /// When the job was dispatched, in milliseconds since the Unix epoch.
    pub dispatched_at: i64,
    /// The job's registered name.
    pub name: String,
}

/// Lets one probe through at a time while the circuit is half-open, and closes the circuit on
/// its first success.
///
/// The probe holds a cache lock for the breaker's probe lock TTL, so use a shared store such as
/// `database` or `redis` when several workers run.
#[derive(Clone, Copy, Debug, Default)]
pub struct SingleProbe;

#[async_trait]
impl RecoveryStrategy for SingleProbe {
    /// Takes the probe lock, and allows the attempt only while the circuit is still half-open. A
    /// failed probe reopens the circuit before it frees the lock, so a job that checked the state
    /// earlier and takes the lock afterwards gives it back instead of calling a service that is
    /// down.
    async fn allows_attempt(&self, breaker: &CircuitBreaker) -> laravel::Result<bool> {
        let acquired = cache::lock(&breaker.key("probe"), breaker.probe_lock_ttl())?
            .acquire()
            .await?;

        if !acquired {
            return Ok(false);
        }

        match breaker.is_half_open().await {
            Ok(true) => Ok(true),
            checked => {
                release_probe(breaker).await?;
                checked.map(|_| false)
            }
        }
    }

    async fn record_success(&self, breaker: &CircuitBreaker) -> laravel::Result<bool> {
        release_probe(breaker).await?;

        Ok(true)
    }

    async fn record_failure(&self, breaker: &CircuitBreaker) -> laravel::Result<()> {
        release_probe(breaker).await
    }
}

async fn release_probe(breaker: &CircuitBreaker) -> laravel::Result<()> {
    cache::lock(&breaker.key("probe"), Duration::from_secs(1))?
        .force_release()
        .await
}

/// Elects the oldest held job as the probe and sticks with it until it succeeds or fails for
/// good.
///
/// While the circuit is open, every held job passes through the middleware once per release
/// interval, so over one interval the strategy sees the whole backlog and keeps the job with
/// the oldest dispatch time. In half-open, only that job may run; every other job is released.
/// A failed probe stays the candidate across reopen cycles, however many workers run.
#[derive(Clone, Copy, Debug, Default)]
pub struct OldestJobProbe;

const CANDIDATE_SUFFIX: &str = "probe-candidate";

impl OldestJobProbe {
    /// Drop the candidate of a service if it is `job_id`, along with its reverse lookup.
    ///
    /// # Errors
    ///
    /// Fails when the cache can't be read or written.
    pub async fn forget(prefix: &str, service: &str, job_id: &str) -> laravel::Result<()> {
        let candidate_key = format!("{prefix}:{service}:{CANDIDATE_SUFFIX}");
        let lock_key = format!("{prefix}:{service}:probe-candidate-lock");

        cache::lock(&lock_key, Duration::from_secs(2))?
            .get(async || {
                if read(&candidate_key)
                    .await?
                    .is_some_and(|candidate| candidate.id == job_id)
                {
                    cache::forget(&candidate_key).await?;
                }

                cache::forget(&reverse_key(prefix, job_id)).await?;

                Ok(())
            })
            .await?;

        Ok(())
    }

    /// The service a job is currently the candidate for, if any.
    ///
    /// # Errors
    ///
    /// Fails when the cache can't be read.
    pub async fn service_for_job(prefix: &str, job_id: &str) -> laravel::Result<Option<String>> {
        cache::get(&reverse_key(prefix, job_id)).await
    }

    /// Compare the job with the current candidate and keep the older of the two. Returns the
    /// candidate after the comparison.
    async fn elect(&self, breaker: &CircuitBreaker, job: &HeldJob) -> laravel::Result<Option<ProbeCandidate>> {
        let key = breaker.key(CANDIDATE_SUFFIX);
        let ttl = breaker.timeout() + breaker.release_delay() * 3;
        let prefix = breaker.cache_prefix();
        let service = breaker.service();

        let elected = cache::lock(&breaker.key("probe-candidate-lock"), Duration::from_secs(2))?
            .get(async || {
                if breaker.is_closed().await? {
                    return Ok(None);
                }

                if let Some(current) = read(&key).await? {
                    if current.id == job.id {
                        cache::put(&key, &current, ttl).await?;
                        cache::put(&reverse_key(prefix, &job.id), service, ttl).await?;

                        return Ok(Some(current));
                    }

                    if current.dispatched_at <= job.dispatched_at {
                        return Ok(Some(current));
                    }

                    cache::forget(&reverse_key(prefix, &current.id)).await?;
                }

                let candidate = ProbeCandidate {
                    id: job.id.clone(),
                    dispatched_at: job.dispatched_at,
                    name: job.name.clone(),
                };

                cache::put(&key, &candidate, ttl).await?;
                cache::put(&reverse_key(prefix, &job.id), service, ttl).await?;

                Ok(Some(candidate))
            })
            .await?;

        match elected {
            Some(elected) => Ok(elected),
            None => read(&key).await,
        }
    }
}

#[async_trait]
impl RecoveryStrategy for OldestJobProbe {
    async fn allows_attempt(&self, breaker: &CircuitBreaker) -> laravel::Result<bool> {
        SingleProbe.allows_attempt(breaker).await
    }

    async fn record_success(&self, breaker: &CircuitBreaker) -> laravel::Result<bool> {
        SingleProbe.record_success(breaker).await
    }

    async fn record_failure(&self, breaker: &CircuitBreaker) -> laravel::Result<()> {
        SingleProbe.record_failure(breaker).await
    }

    async fn allows_attempt_for(&self, breaker: &CircuitBreaker, job: &HeldJob) -> laravel::Result<bool> {
        let is_candidate = self
            .elect(breaker, job)
            .await?
            .is_some_and(|candidate| candidate.id == job.id);

        Ok(is_candidate && SingleProbe.allows_attempt(breaker).await?)
    }

    async fn observe_held_job(&self, breaker: &CircuitBreaker, job: &HeldJob) -> laravel::Result<()> {
        self.elect(breaker, job).await?;

        Ok(())
    }

    async fn candidate(&self, breaker: &CircuitBreaker) -> laravel::Result<Option<ProbeCandidate>> {
        read(&breaker.key(CANDIDATE_SUFFIX)).await
    }

    async fn forget_candidate(&self, breaker: &CircuitBreaker) -> laravel::Result<()> {
        if let Some(candidate) = self.candidate(breaker).await? {
            Self::forget(breaker.cache_prefix(), breaker.service(), &candidate.id).await?;
        }

        Ok(())
    }

    fn tracks_held_jobs(&self) -> bool {
        true
    }
}

async fn read(key: &str) -> laravel::Result<Option<ProbeCandidate>> {
    Ok(cache::get::<serde_json::Value>(key)
        .await?
        .and_then(|value| serde_json::from_value(value).ok()))
}

fn reverse_key(prefix: &str, job_id: &str) -> String {
    format!("{prefix}:{CANDIDATE_SUFFIX}:{job_id}")
}
