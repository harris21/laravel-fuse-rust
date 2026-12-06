use std::sync::Arc;
use std::time::Duration;

use laravel::config::Env;
use laravel::time::ExactDuration;

use crate::classifier::FailureClassifier;
use crate::strategy::RecoveryStrategy;

/// Fuse's configuration section.
///
/// The service provider reads the defaults from the environment, and the application
/// adds its services in `src/app.rs`:
///
/// ```no_run
/// use fuse::{FuseConfig, Service};
/// use laravel::Application;
/// use laravel::time::ToSpan;
///
/// Application::configure().with_config(|config, _| {
///     config
///         .section_mut::<FuseConfig>()
///         .service("stripe", Service::new().threshold(50).timeout(30.seconds()).min_requests(5))
///         .service("mailgun", Service::new().window(5.minutes()));
/// });
/// ```
#[derive(Clone)]
pub struct FuseConfig {
    /// Global toggle. When `false`, every job runs without circuit breaker protection.
    pub enabled: bool,
    /// Failure rate percentage that trips a circuit.
    pub default_threshold: u32,
    /// How long a circuit stays open before it lets a probe through.
    pub default_timeout: ExactDuration,
    /// Attempts a window needs before its failure rate is evaluated.
    pub default_min_requests: u64,
    /// How long a job waits before it runs again while its circuit is open.
    pub default_release: ExactDuration,
    /// How long the half-open probe lock is held.
    pub default_probe_lock_ttl: ExactDuration,
    /// The length of each failure-tracking window.
    pub default_window: ExactDuration,
    /// The prefix of every cache key Fuse writes. Change it when apps share a cache store.
    pub cache_prefix: String,
    /// The timezone that peak hours are read in. Laravel Rust's clock runs in UTC.
    pub timezone: Option<String>,
    /// The status page.
    pub status_page: StatusPageConfig,
    services: Vec<(String, Service)>,
}

/// The status page's configuration.
#[derive(Clone, Debug)]
pub struct StatusPageConfig {
    /// Whether the status page routes are registered.
    pub enabled: bool,
    /// The URL prefix of the status page, such as `fuse` for `/fuse`.
    pub prefix: String,
    /// How often the page polls for fresh data.
    pub polling_interval: ExactDuration,
}

impl FuseConfig {
    /// Read the configuration from `FUSE_ENABLED`, `FUSE_CACHE_PREFIX`, `FUSE_TIMEZONE`,
    /// `FUSE_STATUS_PAGE_ENABLED`, and `FUSE_STATUS_PAGE_PREFIX`.
    #[must_use]
    pub fn from_env(env: &Env) -> Self {
        Self {
            enabled: env.get("FUSE_ENABLED").unwrap_or(true),
            cache_prefix: env.get("FUSE_CACHE_PREFIX").unwrap_or_else(|| "fuse".to_owned()),
            timezone: env.get("FUSE_TIMEZONE"),
            status_page: StatusPageConfig {
                enabled: env.get("FUSE_STATUS_PAGE_ENABLED").unwrap_or(false),
                prefix: env.get("FUSE_STATUS_PAGE_PREFIX").unwrap_or_else(|| "fuse".to_owned()),
                polling_interval: seconds(2),
            },
            ..Self::default()
        }
    }

    /// Configure a service, replacing any earlier configuration of the same name.
    pub fn service(&mut self, name: impl Into<String>, service: Service) -> &mut Self {
        let name = name.into();

        match self.services.iter_mut().find(|(existing, _)| *existing == name) {
            Some((_, existing)) => *existing = service,
            None => self.services.push((name, service)),
        }

        self
    }

    /// The configured services, in the order they were added.
    pub fn services(&self) -> impl Iterator<Item = (&str, &Service)> {
        self.services.iter().map(|(name, service)| (name.as_str(), service))
    }

    /// The configuration of a service, or `None` when it isn't configured.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Service> {
        self.services
            .iter()
            .find(|(existing, _)| existing == name)
            .map(|(_, service)| service)
    }

    /// Whether a service is configured.
    #[must_use]
    pub fn has(&self, name: &str) -> bool {
        self.get(name).is_some()
    }
}

impl Default for FuseConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            default_threshold: 50,
            default_timeout: seconds(60),
            default_min_requests: 10,
            default_release: seconds(10),
            default_probe_lock_ttl: seconds(65),
            default_window: seconds(60),
            cache_prefix: "fuse".to_owned(),
            timezone: None,
            status_page: StatusPageConfig {
                enabled: false,
                prefix: "fuse".to_owned(),
                polling_interval: seconds(2),
            },
            services: Vec::new(),
        }
    }
}

/// The settings of one service's circuit. Every setting left unset uses `FuseConfig`'s default.
#[derive(Clone, Default)]
pub struct Service {
    pub(crate) threshold: Option<u32>,
    pub(crate) timeout: Option<ExactDuration>,
    pub(crate) min_requests: Option<u64>,
    pub(crate) release: Option<ExactDuration>,
    pub(crate) probe_lock_ttl: Option<ExactDuration>,
    pub(crate) window: Option<ExactDuration>,
    pub(crate) peak_hours_threshold: Option<u32>,
    pub(crate) peak_hours_start: Option<u8>,
    pub(crate) peak_hours_end: Option<u8>,
    pub(crate) failure_classifier: Option<Arc<dyn FailureClassifier>>,
    pub(crate) recovery_strategy: Option<Arc<dyn RecoveryStrategy>>,
}

impl Service {
    /// A service that uses every default.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The failure rate percentage that trips the circuit.
    #[must_use]
    pub const fn threshold(mut self, percent: u32) -> Self {
        self.threshold = Some(percent);
        self
    }

    /// How long the circuit stays open before it lets a probe through.
    #[must_use]
    pub fn timeout(mut self, timeout: impl Into<ExactDuration>) -> Self {
        self.timeout = Some(timeout.into());
        self
    }

    /// Attempts a window needs before its failure rate is evaluated.
    #[must_use]
    pub const fn min_requests(mut self, min_requests: u64) -> Self {
        self.min_requests = Some(min_requests);
        self
    }

    /// How long a job waits before it runs again while the circuit is open.
    #[must_use]
    pub fn release(mut self, release: impl Into<ExactDuration>) -> Self {
        self.release = Some(release.into());
        self
    }

    /// How long the half-open probe lock is held.
    #[must_use]
    pub fn probe_lock_ttl(mut self, ttl: impl Into<ExactDuration>) -> Self {
        self.probe_lock_ttl = Some(ttl.into());
        self
    }

    /// The length of each failure-tracking window. Raise it for low-traffic services.
    #[must_use]
    pub fn window(mut self, window: impl Into<ExactDuration>) -> Self {
        self.window = Some(window.into());
        self
    }

    /// The threshold to use during peak hours, which run from 9:00 to 17:59 unless
    /// [`peak_hours`](Self::peak_hours) says otherwise.
    #[must_use]
    pub const fn peak_hours_threshold(mut self, percent: u32) -> Self {
        self.peak_hours_threshold = Some(percent);
        self
    }

    /// The first and last hour (0 to 23) of peak hours, both inclusive. A `start` after `end`
    /// gives a window that crosses midnight.
    #[must_use]
    pub const fn peak_hours(mut self, start: u8, end: u8) -> Self {
        self.peak_hours_start = Some(start);
        self.peak_hours_end = Some(end);
        self
    }

    /// Decide which errors count as failures for this service.
    #[must_use]
    pub fn failure_classifier(mut self, classifier: impl FailureClassifier + 'static) -> Self {
        self.failure_classifier = Some(Arc::new(classifier));
        self
    }

    /// Decide how this service's circuit tests recovery while it's half-open.
    #[must_use]
    pub fn recovery_strategy(mut self, strategy: impl RecoveryStrategy + 'static) -> Self {
        self.recovery_strategy = Some(Arc::new(strategy));
        self
    }

    pub(crate) fn uses_oldest_job_probe(&self) -> bool {
        self.recovery_strategy
            .as_ref()
            .is_some_and(|strategy| strategy.tracks_held_jobs())
    }
}

fn seconds(seconds: u64) -> ExactDuration {
    Duration::from_secs(seconds).into()
}
