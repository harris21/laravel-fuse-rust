use laravel::http::StatusCode;
use laravel::http::client;
use laravel::rate_limit::TooManyAttempts;

/// Decides whether an error means the service is down.
///
/// An error that doesn't count still counts as an attempt, so it lowers the failure rate.
/// Configure a classifier per service with [`Service::failure_classifier`](crate::Service::failure_classifier):
///
/// ```
/// use fuse::{DefaultFailureClassifier, FailureClassifier};
/// use laravel::http::client;
///
/// pub struct StripeFailureClassifier;
///
/// impl FailureClassifier for StripeFailureClassifier {
///     fn should_count(&self, error: &laravel::Error) -> bool {
///         // Stripe answers idempotency errors with a 500, but they aren't outages...
///         let idempotency = error
///             .downcast_ref::<client::Error>()
///             .and_then(client::Error::response)
///             .is_some_and(|response| response.text().contains("idempotency"));
///
///         !idempotency && DefaultFailureClassifier.should_count(error)
///     }
/// }
/// ```
pub trait FailureClassifier: Send + Sync {
    /// Whether the error counts toward the failure rate.
    fn should_count(&self, error: &laravel::Error) -> bool;
}

/// Counts every error except rate limits (`429`) and authentication problems (`401`, `403`),
/// which say nothing about whether the service is up.
#[derive(Clone, Copy, Debug, Default)]
pub struct DefaultFailureClassifier;

impl DefaultFailureClassifier {
    /// The response statuses that never count as failures.
    pub const EXCLUDED_STATUS_CODES: [StatusCode; 3] = [
        StatusCode::TOO_MANY_REQUESTS,
        StatusCode::UNAUTHORIZED,
        StatusCode::FORBIDDEN,
    ];
}

impl FailureClassifier for DefaultFailureClassifier {
    fn should_count(&self, error: &laravel::Error) -> bool {
        if error.is::<TooManyAttempts>() || error.status() == StatusCode::TOO_MANY_REQUESTS {
            return false;
        }

        match error.downcast_ref::<client::Error>().and_then(client::Error::response) {
            Some(response) => !Self::EXCLUDED_STATUS_CODES.contains(&response.status()),
            None => true,
        }
    }
}
