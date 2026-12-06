# Fuse for Laravel Rust

A circuit breaker for [Laravel Rust](https://laravel.com/rust) queue jobs, ported from [harris21/laravel-fuse](https://github.com/harris21/laravel-fuse).

When Stripe goes down, your workers keep calling it and each job waits for a timeout. Fuse counts failures per service. Once the failure rate crosses a threshold, it opens the circuit and releases jobs without making the call. After a timeout it lets one probe through, and it closes the circuit again when the probe succeeds.

- Three states: **closed**, **open**, and **half-open**
- 429s and HTTP client 401s and 403s don't trip the circuit
- Different thresholds for peak hours, including windows that cross midnight
- Tumbling failure windows in the cache, which expire on their own
- One probe at a time, enforced with a cache lock
- Jobs are released, not failed
- Optional `OldestJobProbe` keeps the oldest held job as the probe
- `CircuitBreakerOpened`, `CircuitBreakerHalfOpen`, and `CircuitBreakerClosed` events
- `fuse:status`, `fuse:reset`, `fuse:open`, and `fuse:close` commands
- A real-time status page

## Installation

```shell
cargo add laravel-fuse
```

Register the provider and configure your services in `src/app.rs`:

```rust
use fuse::{FuseConfig, FuseServiceProvider, OldestJobProbe, Service};
use laravel::Application;
use laravel::time::ToSpan;

Application::configure()
    .with_providers(|providers| {
        providers.add(FuseServiceProvider);
    })
    .with_config(|config, _| {
        config
            .section_mut::<FuseConfig>()
            .service(
                "stripe",
                Service::new()
                    .threshold(40)
                    .peak_hours_threshold(60)
                    .peak_hours(9, 17)
                    .timeout(30.seconds())
                    .min_requests(5)
                    .release(15.seconds()),
            )
            .service("mailgun", Service::new().window(5.minutes()))
            .service("orders", Service::new().recovery_strategy(OldestJobProbe));
    })
```

| Setting | Default | Environment |
| --- | --- | --- |
| `enabled` | `true` | `FUSE_ENABLED` |
| `default_threshold` | 50% | |
| `default_timeout` | 60s | |
| `default_min_requests` | 10 | |
| `default_release` | 10s | |
| `default_probe_lock_ttl` | 65s | |
| `default_window` | 60s | |
| `cache_prefix` | `fuse` | `FUSE_CACHE_PREFIX` |
| `timezone` | UTC | `FUSE_TIMEZONE` |
| `status_page.enabled` | `false` | `FUSE_STATUS_PAGE_ENABLED` |
| `status_page.prefix` | `fuse` | `FUSE_STATUS_PAGE_PREFIX` |

Circuit state lives in the default cache store, so use `database` or `redis` when you run more than one worker.

## Protecting a job

```rust
use fuse::CircuitBreakerMiddleware;
use laravel::queue::{IntoMiddleware, Queueable, job};
use laravel::time::ToSpan;

#[derive(Queueable)]
pub struct ChargeCustomer {
    pub order_id: i64,
}

#[job(retry_for = 1.hours(), max_errors = 3)]
impl ChargeCustomer {
    fn middleware(&self) -> impl IntoMiddleware {
        CircuitBreakerMiddleware::new("stripe").release(20.seconds())
    }

    async fn handle(self) -> laravel::Result<()> {
        // Charge the customer...
        Ok(())
    }
}
```

Releases count toward `tries`, so pair the middleware with `retry_for` and `max_errors` instead. This plays the role of `$tries = 0` and `$maxExceptions` in the PHP package. If a job declares a `timeout`, pass it with `.job_timeout(..)` so the probe lock outlives the job.

A job that talks to several services lists one middleware for each service: `(CircuitBreakerMiddleware::new("stripe"), CircuitBreakerMiddleware::new("mailgun"))`. Rust has no runtime attributes, so this tuple stands in for `#[UseCircuitBreaker]`.

Circuits are keyed by name, so `CircuitBreakerMiddleware::new(format!("webhook:{}", endpoint.id))` gives each endpoint its own circuit with the default settings.

## Using the breaker directly

```rust
let breaker = fuse::CircuitBreaker::new("stripe");

if breaker.is_open().await? {
    return fallback().await;
}

match charge().await {
    Ok(result) => {
        breaker.record_success().await?;
        Ok(result)
    }
    Err(error) => {
        breaker.record_failure(Some(&error)).await?;
        Err(error)
    }
}
```

`state`, `is_closed`, `is_half_open`, `stats`, `reset`, `force_open`, and `force_close` are also available.

## Failure classification

Implement `FailureClassifier` and set it with `Service::failure_classifier`. Fall back to `DefaultFailureClassifier` for the cases you don't handle.

## Recovery strategies

`SingleProbe` is the default. Implement `RecoveryStrategy` for your own, and use `breaker.key("suffix")` to namespace its cache keys. `OldestJobProbe` elects the held job with the oldest dispatch time, which it reads from the UUIDv7 job ID. When the elected job fails for good, Fuse drops it so the next oldest job takes over.

## Status page

Set `FUSE_STATUS_PAGE_ENABLED=true` to serve the page at `/fuse`. By default only the `local` environment may open it. To allow others, register your own `fuse::status_page::ViewFuse`:

```rust
app.instance_as(Arc::new(AdminsOnly) as Arc<dyn ViewFuse>);
```

## Differences from the PHP package

The circuit behaves the same: the same states, windows, thresholds, events, cache keys, commands, and status page. The differences come from Rust and Laravel Rust:

- **Configuration** lives in `src/app.rs` as `FuseConfig`, not in `config/fuse.php`. Classifiers and strategies are values, not class names.
- **`#[UseCircuitBreaker]`** becomes a `middleware()` tuple, because Rust has no runtime attributes.
- **The job timeout** isn't visible to middleware, so pass it with `.job_timeout(..)`.
- **The `viewFuse` gate and `status_page.middleware`** become one `ViewFuse` implementation.
- **`OldestJobProbe`** dates jobs to the millisecond from their UUIDv7 ID, so jobs dispatched in the same second are ordered too. Its candidate is `{ id, dispatched_at, name }` in `fuse:status --json`, where PHP has `{ uuid, created_at, name }`.
- **Peak hours** read the clock in UTC unless `FUSE_TIMEZONE` is set, because Laravel Rust's clock runs in UTC.

## Testing

```shell
cargo test
```

## License

MIT
