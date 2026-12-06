use laravel::console::{Console, command};
use serde::Serialize;

use crate::{CircuitBreaker, CircuitState, FuseConfig, ProbeCandidate, Stats};

/// Display the status of circuit breakers.
#[command("fuse:status")]
pub async fn status(
    /// The service to show. Shows every configured service when omitted.
    service: Option<String>,
    /// Print the status as JSON.
    #[arg(long)]
    json: bool,
    console: &mut Console,
) -> laravel::Result<()> {
    let Some(services) = resolve_services(service, console) else {
        return Ok(());
    };

    let mut statuses = Vec::with_capacity(services.len());

    for service in services {
        let stats = CircuitBreaker::new(service.clone()).stats().await?;

        statuses.push(ServiceStatus { service, stats });
    }

    if json {
        console.line(serde_json::to_string_pretty(
            &serde_json::json!({ "services": statuses }),
        )?);

        return Ok(());
    }

    console.table(
        [
            "Service",
            "State",
            "Failure Rate",
            "Requests",
            "Failures",
            "Threshold",
            "Timeout",
            "Window",
            "Probe",
        ],
        statuses.iter().map(|status| {
            let stats = &status.stats;

            [
                status.service.clone(),
                state_label(stats.state).to_owned(),
                format!("{:.1}%", stats.failure_rate),
                stats.attempts.to_string(),
                stats.failures.to_string(),
                format!("{}%", stats.threshold),
                format!("{}s", stats.timeout),
                format!("{}s", stats.window),
                describe_probe(stats.probe_candidate.as_ref()),
            ]
        }),
    );

    Ok(())
}

/// Reset circuit breakers to the closed state.
#[command("fuse:reset")]
pub async fn reset(
    /// The service to reset. Resets every configured service when omitted.
    service: Option<String>,
    console: &mut Console,
) -> laravel::Result<()> {
    let Some(services) = resolve_services(service, console) else {
        return Ok(());
    };

    for service in services {
        CircuitBreaker::new(service.clone()).reset().await?;

        console.info(format!("Circuit breaker {service} has been reset to closed state"));
    }

    Ok(())
}

/// Manually open a circuit breaker.
#[command("fuse:open")]
pub async fn open(
    /// The service whose circuit to open.
    service: String,
    console: &mut Console,
) -> laravel::Result<()> {
    if !is_configured(&service, console) {
        return Ok(());
    }

    if CircuitBreaker::new(service.clone()).force_open().await? {
        console.info(format!("Circuit breaker for {service} has been manually opened."));
    } else {
        console.info(format!("Circuit breaker for {service} was already open."));
    }

    Ok(())
}

/// Manually close a circuit breaker.
#[command("fuse:close")]
pub async fn close(
    /// The service whose circuit to close.
    service: String,
    console: &mut Console,
) -> laravel::Result<()> {
    if !is_configured(&service, console) {
        return Ok(());
    }

    if CircuitBreaker::new(service.clone()).force_close().await? {
        console.info(format!("Circuit breaker for {service} has been manually closed."));
    } else {
        console.info(format!("Circuit breaker for {service} was already closed."));
    }

    Ok(())
}

#[derive(Serialize)]
struct ServiceStatus {
    service: String,
    #[serde(flatten)]
    stats: Stats,
}

/// The named service, or every configured service. Warns and returns `None` when there is
/// nothing to show.
fn resolve_services(service: Option<String>, console: &mut Console) -> Option<Vec<String>> {
    if let Some(service) = service {
        return is_configured(&service, console).then(|| vec![service]);
    }

    let services: Vec<String> = laravel::config()
        .section::<FuseConfig>()
        .services()
        .map(|(name, _)| name.to_owned())
        .collect();

    if services.is_empty() {
        console.warn("No services are configured in FuseConfig");

        return None;
    }

    Some(services)
}

fn is_configured(service: &str, console: &mut Console) -> bool {
    let configured = laravel::config().section::<FuseConfig>().has(service);

    if !configured {
        console.warn(format!("Service '{service}' is not configured in FuseConfig"));
    }

    configured
}

const fn state_label(state: CircuitState) -> &'static str {
    match state {
        CircuitState::Closed => "CLOSED",
        CircuitState::Open => "OPEN",
        CircuitState::HalfOpen => "HALF-OPEN",
    }
}

fn describe_probe(candidate: Option<&ProbeCandidate>) -> String {
    let Some(candidate) = candidate else {
        return "-".to_owned();
    };

    let name = candidate.name.rsplit("::").next().unwrap_or(&candidate.name);
    let age = (laravel::now().timestamp().as_millisecond() - candidate.dispatched_at).max(0) / 1000;

    format!("{name} ({age}s old)")
}
