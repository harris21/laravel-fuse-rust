//! The failure threshold that applies to a service right now, which depends on peak hours.

use crate::{FuseConfig, Service};

/// The failure threshold of a service at the current time.
///
/// # Panics
///
/// Panics outside an application context, or when the application doesn't register
/// [`FuseServiceProvider`](crate::FuseServiceProvider).
#[must_use]
pub fn for_service(service: &str) -> u32 {
    let app_config = laravel::config();
    let config = app_config.section::<FuseConfig>();

    current(config, &config.get(service).cloned().unwrap_or_default())
}

/// Whether a service is in its peak hours at the current time.
///
/// # Panics
///
/// Panics as [`for_service`] does.
#[must_use]
pub fn is_peak_hours(service: &str) -> bool {
    let app_config = laravel::config();
    let config = app_config.section::<FuseConfig>();

    in_peak_hours(config, &config.get(service).cloned().unwrap_or_default())
}

pub(crate) fn current(config: &FuseConfig, service: &Service) -> u32 {
    let threshold = service.threshold.unwrap_or(config.default_threshold);

    match service.peak_hours_threshold {
        Some(peak) if in_peak_hours(config, service) => peak,
        _ => threshold,
    }
}

fn in_peak_hours(config: &FuseConfig, service: &Service) -> bool {
    let hour = current_hour(config);
    let start = service.peak_hours_start.unwrap_or(9);
    let end = service.peak_hours_end.unwrap_or(17);

    if start <= end {
        (start..=end).contains(&hour)
    } else {
        hour >= start || hour <= end
    }
}

fn current_hour(config: &FuseConfig) -> u8 {
    let now = laravel::now();
    let local = config
        .timezone
        .as_deref()
        .and_then(|timezone| now.in_tz(timezone).ok())
        .unwrap_or(now);

    u8::try_from(local.hour()).unwrap_or(0)
}
