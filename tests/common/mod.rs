#![allow(dead_code)]

use std::time::Duration;

use fuse::{CircuitBreakerMiddleware, FuseConfig, FuseServiceProvider, OldestJobProbe, Service};
use laravel::cache::Store;
use laravel::config::cache::StoreConfig;
use laravel::config::queue::ConnectionConfig;
use laravel::foundation::ApplicationBuilder;
use laravel::queue::{IntoMiddleware, Queueable, job};
use laravel::testing::prelude::*;

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(FuseServiceProvider);
        })
        .with_config(|config, _| {
            config
                .section_mut::<FuseConfig>()
                .service(
                    "stripe",
                    Service::new().threshold(50).min_requests(4).timeout(30.seconds()),
                )
                .service("mailgun", Service::new())
                .service("postmark", Service::new().release(15.seconds()))
                .service("orders", Service::new().recovery_strategy(OldestJobProbe));
        })
}

pub fn create() -> Application {
    configure().create()
}

/// Run jobs on `connection`, a connection that uses the `driver` (`sync` or `discard`).
pub fn on_connection(
    builder: ApplicationBuilder,
    connection: &'static str,
    driver: ConnectionConfig,
) -> ApplicationBuilder {
    builder.with_config(move |config, _| {
        config.queue.add_connection(connection, driver.clone());
        config.queue.default = connection.to_owned();
    })
}

/// Make every cache call fail, as when the cache server is down.
pub fn with_cache_down(builder: ApplicationBuilder) -> ApplicationBuilder {
    builder
        .with_services(|app| {
            app.cache().extend("down", async |_app, _definition| Ok(CacheDown));
        })
        .with_config(|config, _| {
            config.cache.add_store("down", StoreConfig::custom("down"));
            config.cache.default = "down".to_owned();
        })
}

pub struct CacheDown;

fn unreachable_cache<T>() -> laravel::Result<T> {
    Err(laravel::Error::msg("the cache is unreachable"))
}

impl Store for CacheDown {
    async fn get(&self, _key: &str) -> laravel::Result<Option<String>> {
        unreachable_cache()
    }

    async fn put(&self, _key: &str, _value: String, _ttl: Duration) -> laravel::Result<()> {
        unreachable_cache()
    }

    async fn add(&self, _key: &str, _value: String, _ttl: Duration) -> laravel::Result<bool> {
        unreachable_cache()
    }

    async fn increment(&self, _key: &str, _by: i64) -> laravel::Result<Option<i64>> {
        unreachable_cache()
    }

    async fn forget(&self, _key: &str) -> laravel::Result<bool> {
        unreachable_cache()
    }

    async fn flush(&self) -> laravel::Result<()> {
        unreachable_cache()
    }
}

/// A job that calls `service` with the middleware's default settings. It fails with the
/// `fail_with` HTTP status when one is set.
#[derive(Queueable)]
pub struct CallService {
    pub service: String,
    pub fail_with: Option<u16>,
}

impl CallService {
    pub fn new(service: &str) -> Self {
        Self {
            service: service.to_owned(),
            fail_with: None,
        }
    }

    pub fn failing(service: &str, status: u16) -> Self {
        Self {
            service: service.to_owned(),
            fail_with: Some(status),
        }
    }
}

#[job]
impl CallService {
    fn middleware(&self) -> impl IntoMiddleware {
        CircuitBreakerMiddleware::new(self.service.clone())
    }

    async fn handle(self) -> laravel::Result<()> {
        match self.fail_with {
            Some(status) => Err(laravel::abort(status)),
            None => Ok(()),
        }
    }
}

/// A job that calls "stripe" and fails while `failing` is set.
#[derive(Queueable)]
pub struct ChargeCustomer {
    pub failing: bool,
}

#[job]
impl ChargeCustomer {
    fn middleware(&self) -> impl IntoMiddleware {
        CircuitBreakerMiddleware::new("stripe").release(20.seconds())
    }

    async fn handle(self) -> laravel::Result<()> {
        if self.failing {
            return Err(laravel::Error::msg("stripe is down"));
        }

        Ok(())
    }
}
