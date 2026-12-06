#![allow(dead_code)]

use fuse::{CircuitBreakerMiddleware, FuseConfig, FuseServiceProvider, OldestJobProbe, Service};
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
                .service("orders", Service::new().recovery_strategy(OldestJobProbe));
        })
}

pub fn create() -> Application {
    configure().create()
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
