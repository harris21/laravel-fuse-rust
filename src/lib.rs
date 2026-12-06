//! Fuse: a circuit breaker for Laravel Rust queue jobs.
//!
//! Register the provider in `src/app.rs`, configure your services, and add
//! [`CircuitBreakerMiddleware`] to the jobs that call them:
//!
//! ```no_run
//! use fuse::{FuseConfig, FuseServiceProvider, Service};
//! use laravel::Application;
//! use laravel::time::ToSpan;
//!
//! Application::configure()
//!     .with_providers(|providers| {
//!         providers.add(FuseServiceProvider);
//!     })
//!     .with_config(|config, _| {
//!         config
//!             .section_mut::<FuseConfig>()
//!             .service("stripe", Service::new().timeout(30.seconds()).min_requests(5));
//!     });
//! ```

mod breaker;
mod classifier;
mod commands;
mod config;
pub mod events;
mod middleware;
pub mod status_page;
mod strategy;
pub mod threshold;

use std::sync::Arc;

use laravel::cache;
use laravel::config::{Config, Env};
use laravel::container::Registrar;
use laravel::event::Event;
use laravel::foundation::ServiceProvider;
use laravel::queue::events::JobFailed;

pub use breaker::{CircuitBreaker, CircuitState, Stats};
pub use classifier::{DefaultFailureClassifier, FailureClassifier};
pub use config::{FuseConfig, Service, StatusPageConfig};
pub use middleware::CircuitBreakerMiddleware;
pub use strategy::{HeldJob, OldestJobProbe, ProbeCandidate, RecoveryStrategy, SingleProbe};

/// Registers Fuse's configuration, commands, status page, and failed-job listener.
pub struct FuseServiceProvider;

impl ServiceProvider for FuseServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.set(FuseConfig::from_env(env));
    }

    fn register(&self, app: &mut Registrar) {
        app.commands().discover(env!("CARGO_CRATE_NAME"));
        app.events().listen(clear_failed_probe_candidate);
        app.instance_as(Arc::new(status_page::LocalOnly) as Arc<dyn status_page::ViewFuse>);

        let config = app.config().section::<FuseConfig>().clone();

        if config.status_page.enabled {
            app.views().namespace("fuse", laravel::embed!("resources/views"));

            let prefix = format!("/{}", config.status_page.prefix.trim_matches('/'));

            app.routing().web(move |route| {
                route
                    .prefix(&prefix)
                    .middleware(status_page::authorize_status_page)
                    .group(|route| {
                        route.get("/", status_page::index);
                        route.get("/data", status_page::data);
                    });
            });
        }
    }
}

/// Whether Fuse protects jobs. The `{prefix}:enabled` cache key works as a kill switch that
/// overrides `FuseConfig::enabled`. When it can't be read, the error is reported and the
/// configuration decides.
pub async fn is_enabled() -> bool {
    let app_config = laravel::config();
    let config = app_config.section::<FuseConfig>();

    read_enabled(config).await.unwrap_or_else(|error| {
        laravel::report(error);
        config.enabled
    })
}

pub(crate) async fn read_enabled(config: &FuseConfig) -> laravel::Result<bool> {
    let switch: Option<bool> = cache::get(&format!("{}:enabled", config.cache_prefix)).await?;

    Ok(switch.unwrap_or(config.enabled))
}

/// A job that fails for good never comes back through the middleware. When it was the elected
/// probe, drop it so the next held job can take over. Nothing here may fail the event.
async fn clear_failed_probe_candidate(event: Event<JobFailed>) {
    let app_config = laravel::config();
    let config = app_config.section::<FuseConfig>();

    if !config.services().any(|(_, service)| service.uses_oldest_job_probe()) {
        return;
    }

    let job_id = event.job.id.to_string();
    let prefix = &config.cache_prefix;

    let cleared = async {
        if let Some(service) = OldestJobProbe::service_for_job(prefix, &job_id).await? {
            OldestJobProbe::forget(prefix, &service, &job_id).await?;
        }

        Ok::<(), laravel::Error>(())
    };

    if let Err(error) = cleared.await {
        laravel::report(error);
    }
}
