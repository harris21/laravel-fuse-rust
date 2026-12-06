//! Events that Fuse dispatches when a circuit changes state.
//!
//! Fuse doesn't log, page, or export metrics itself. Listen for these events to alert or record
//! metrics with whatever your application already uses:
//!
//! ```no_run
//! use fuse::events::CircuitBreakerOpened;
//! use laravel::event::{Event, listener};
//!
//! #[listener]
//! pub async fn alert_on_circuit_open(event: Event<CircuitBreakerOpened>) {
//!     eprintln!(
//!         "Circuit breaker opened for {}: {:.1}% ({}/{})",
//!         event.service, event.failure_rate, event.failures, event.attempts,
//!     );
//! }
//! ```

use laravel::event::Event;

/// A circuit tripped and now holds its jobs back.
#[derive(Clone, Debug, Event)]
pub struct CircuitBreakerOpened {
    /// The service's name.
    pub service: String,
    /// The failure percentage that tripped the circuit.
    pub failure_rate: f64,
    /// Attempts in the window.
    pub attempts: u64,
    /// Counted failures in the window.
    pub failures: u64,
}

/// A circuit's timeout passed, and it now tests whether its service has recovered.
#[derive(Clone, Debug, Event)]
pub struct CircuitBreakerHalfOpen {
    /// The service's name.
    pub service: String,
}

/// A circuit closed, and its jobs run normally again.
#[derive(Clone, Debug, Event)]
pub struct CircuitBreakerClosed {
    /// The service's name.
    pub service: String,
}
