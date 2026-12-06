//! The real-time status page, served at `/fuse` when `FUSE_STATUS_PAGE_ENABLED=true`.
//!
//! Only the `local` environment may open it until the application registers its own
//! [`ViewFuse`] in `src/app.rs`, the counterpart of the PHP package's `viewFuse` gate:
//!
//! ```no_run
//! use std::sync::Arc;
//!
//! use async_trait::async_trait;
//! use fuse::status_page::ViewFuse;
//! use laravel::Application;
//! use laravel::http::Request;
//!
//! struct AdminsOnly;
//!
//! #[async_trait]
//! impl ViewFuse for AdminsOnly {
//!     async fn allows(&self, request: &Request) -> laravel::Result<bool> {
//!         Ok(request.header("x-admin-token") == Some("secret"))
//!     }
//! }
//!
//! Application::configure().with_services(|app| {
//!     app.instance_as(Arc::new(AdminsOnly) as Arc<dyn ViewFuse>);
//! });
//! ```

use std::time::Duration;

use async_trait::async_trait;
use laravel::cache;
use laravel::container::Inject;
use laravel::http::{Json, Next, Request, Response, StatusCode, middleware};
use laravel::prelude::*;
use laravel::view::View;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{CircuitBreaker, FuseConfig};

/// Decides who may open the status page.
#[async_trait]
pub trait ViewFuse: Send + Sync {
    /// Whether the request may see the status page.
    async fn allows(&self, request: &Request) -> laravel::Result<bool>;
}

/// The default [`ViewFuse`]: only the `local` environment may open the status page.
#[derive(Clone, Copy, Debug, Default)]
pub struct LocalOnly;

#[async_trait]
impl ViewFuse for LocalOnly {
    async fn allows(&self, _request: &Request) -> laravel::Result<bool> {
        Ok(laravel::config().app.env.is_local())
    }
}

/// `GET /fuse`: the status page.
pub async fn index() -> View {
    let app_config = laravel::config();
    let config = app_config.section::<FuseConfig>();
    let status = read_status().await;

    view(
        "fuse::status",
        json!({
            "data_url": format!("/{}/data", config.status_page.prefix.trim_matches('/')),
            "polling_interval": config.status_page.polling_interval.as_secs(),
            "initial_data": status.as_ref().map_or_else(|| json!({}), |status| status.services.clone()),
            "circuit_breaker_enabled": status.as_ref().is_some_and(|status| status.enabled),
            "data_available": status.is_some(),
        }),
    )
}

/// `GET /fuse/data`: the circuits' state as JSON, which the status page polls.
pub async fn data() -> Response {
    let Some(status) = read_status().await else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "message": "Circuit data is unavailable." })),
        )
            .into_response();
    };

    Json(json!({
        "services": status.services,
        "circuit_breaker_enabled": status.enabled,
        "timestamp": laravel::now().strftime("%H:%M:%S").to_string(),
    }))
    .into_response()
}

/// Answers `404` while the status page is disabled and `403` to requests [`ViewFuse`] refuses.
#[middleware]
pub async fn authorize_status_page(
    gate: Inject<dyn ViewFuse>,
    request: Request,
    next: Next,
) -> laravel::Result<Response> {
    laravel::abort_unless(laravel::config().section::<FuseConfig>().status_page.enabled, 404)?;
    laravel::abort_unless(gate.allows(&request).await?, 403)?;

    Ok(next.run(request).await)
}

struct Status {
    services: Value,
    enabled: bool,
}

/// Every configured service's stats, or `None` after reporting the error when the cache can't
/// be read.
async fn read_status() -> Option<Status> {
    match build_status().await {
        Ok(status) => Some(status),
        Err(error) => {
            laravel::report(error);
            None
        }
    }
}

async fn build_status() -> laravel::Result<Status> {
    let app_config = laravel::config();
    let config = app_config.section::<FuseConfig>();
    let mut services = serde_json::Map::new();

    for (name, _) in config.services() {
        let breaker = CircuitBreaker::new(name);
        breaker.is_open().await?;
        let stats = breaker.stats().await?;

        let history = track(&config.cache_prefix, name, stats.state.as_str()).await?;

        let mut entry = serde_json::to_value(&stats)?;
        entry["state_history"] = serde_json::to_value(history)?;
        services.insert(name.to_owned(), entry);
    }

    Ok(Status {
        services: Value::Object(services),
        enabled: crate::read_enabled(config).await?,
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Transition {
    from: String,
    to: String,
    time: String,
}

const HISTORY_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// Record a change from the state the page last saw, keeping the last 20 transitions.
async fn track(prefix: &str, service: &str, state: &str) -> laravel::Result<Vec<Transition>> {
    let last_key = format!("{prefix}:status:last_state:{service}");
    let history_key = format!("{prefix}:status:history:{service}");

    let last: Option<String> = cache::get(&last_key).await?;
    let mut history: Vec<Transition> = cache::get(&history_key).await?.unwrap_or_default();

    if let Some(last) = last
        && last != state
    {
        history.push(Transition {
            from: last,
            to: state.to_owned(),
            time: laravel::now().strftime("%H:%M:%S").to_string(),
        });

        let overflow = history.len().saturating_sub(20);
        history.drain(..overflow);

        cache::put(&history_key, &history, HISTORY_TTL).await?;
    }

    cache::put(&last_key, state, HISTORY_TTL).await?;

    Ok(history)
}
