<p align="center">
  <img src="art/logo.png" width="400" alt="Fuse for Laravel Rust">
</p>

<p align="center">
  <strong>Circuit breaker for Laravel Rust queue jobs</strong>
</p>

<p align="center">
  Protect your queue workers from cascading failures when external services go down.
</p>

<p align="center">
  A port of <a href="https://github.com/harris21/laravel-fuse">Fuse for Laravel</a> to <a href="https://laravel.com/rust">Laravel Rust</a>.
</p>

---

## The Problem

When Stripe goes down at 11 PM, your queue workers don't know. They keep trying to charge customers. Each job waits 30 seconds for a timeout. Then retries. Waits again. Your entire queue system freezes.

**Without Fuse:** 10,000 jobs × 30-second timeouts = 25+ hours to clear the queue.

**With Fuse:** Circuit opens after 5 failures. Queue clears in 10 seconds. Automatic recovery when the service returns.

---

## Features

- **Three-State Circuit Breaker**: CLOSED (normal), OPEN (protected), HALF-OPEN (testing recovery)
- **Intelligent Failure Classification**: 429 rate limits and auth errors don't trip the circuit
- **Peak Hours Support**: Different thresholds for business hours vs. off-peak
- **Configurable Window Tracking**: Tumbling time buckets (default 60s, tunable per service) with automatic expiration, no cleanup needed
- **Thundering Herd Prevention**: a cache lock ensures only one worker probes during recovery
- **Zero Data Loss**: Jobs are released back onto the queue, not failed
- **Automatic Recovery**: The circuit tests and heals itself when services return
- **Optional Recovery Strategies**: Single-probe works out of the box; plug in your own strategy if a service needs to warm back up differently
- **Per-Service Circuits**: Separate breakers for Stripe, Mailgun, your microservices
- **Events**: Get notified on state transitions for alerting and monitoring
- **Real-Time Status Page**: Built-in monitoring dashboard with live state updates
- **Pure Laravel Rust**: Uses the framework's cache and job middleware, nothing else

---

## How It Works

<p align="center">
  <img src="art/circuit-states.png" width="700" alt="Circuit Breaker States">
</p>

**CLOSED**: Normal operations. All jobs run. Failures are tracked in the background.

**OPEN**: Protection mode. After the failure threshold is exceeded, the circuit trips. Jobs are released in about a millisecond instead of waiting 30 seconds for a timeout, and no API calls are made.

**HALF-OPEN**: Testing recovery. After the timeout period, one probe job tests whether the service recovered. Success closes the circuit. Failure reopens it. If you need to, you may [customize the probe](#recovery-strategies).

If a cache call fails while Fuse decides whether a job may run, for example on a timeout, the middleware reports the error and releases the job with its `release` delay, so that error does not count toward the job's `max_errors`. If the kill switch can't be read, Fuse reports that too and goes by `FuseConfig::enabled`. On a connection that uses the `sync` driver, where a release would drop the job, the error is returned instead.

---

## Installation

```shell
cargo add laravel-fuse
```

The crate is `laravel-fuse`, and you use it as `fuse`. Register the provider in `src/app.rs`:

```rust
use fuse::FuseServiceProvider;

Application::configure()
    .with_providers(|providers| {
        providers.add(FuseServiceProvider);
    })
```

The provider registers Fuse's configuration, its `fuse:*` commands, the status page routes, and a failed-job listener. There is nothing to publish.

---

## Quick Start

Configure the service, then add the middleware to your job:

```rust
// src/app.rs
use fuse::{FuseConfig, Service};
use laravel::time::ToSpan;

Application::configure()
    .with_config(|config, _| {
        config
            .section_mut::<FuseConfig>()
            .service("stripe", Service::new().timeout(30.seconds()).min_requests(5));
    })
```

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
        // Your payment logic, unchanged
        Ok(())
    }
}
```

That's it. Your job is now protected.

Every release counts as another attempt of the job, so don't cap the job with `tries`. Use `retry_for` to bound how long it may keep coming back, and `max_errors` for how many real errors it may hit before it fails. They play the role of `$tries = 0` and `$maxExceptions` in the PHP package.

---

## Middleware Options

`CircuitBreakerMiddleware` takes the same overrides as the `#[UseCircuitBreaker]` attribute in the PHP package, plus the job's timeout:

```rust
CircuitBreakerMiddleware::new("reports")
    .release(30.seconds())    // Delay while the circuit is open, over the service's `release`
    .window(10.minutes())     // Failure-tracking window, over the service's `window`
    .job_timeout(2.minutes()) // The job's own `timeout`, so the probe lock outlives the job
```

Jobs that talk to several services list one middleware for each, in a tuple:

```rust
fn middleware(&self) -> impl IntoMiddleware {
    (
        CircuitBreakerMiddleware::new("stripe"),
        CircuitBreakerMiddleware::new("mailgun").release(30.seconds()),
    )
}
```

Other middleware go in the same tuple. Job middleware run in the order listed, so the first one wraps the rest:

```rust
fn middleware(&self) -> impl IntoMiddleware {
    (release_rate_limited_jobs, CircuitBreakerMiddleware::new("stripe"))
}
```

---

## Configuration

Fuse's settings live in the `FuseConfig` section. The service provider reads the defaults from the environment, and you add your services in `src/app.rs`:

```rust
use fuse::{FuseConfig, Service};
use laravel::time::ToSpan;

Application::configure()
    .with_config(|config, _| {
        let fuse = config.section_mut::<FuseConfig>();

        // Defaults for every service. These are the built-in values.
        fuse.default_threshold = 50;                         // Failure rate percentage to trip the circuit
        fuse.default_timeout = 60.seconds().into();          // Time before testing recovery
        fuse.default_min_requests = 10;                      // Minimum attempts before evaluating
        fuse.default_release = 10.seconds().into();          // Delay for a job while the circuit is open
        fuse.default_probe_lock_ttl = 65.seconds().into();   // How long the half-open probe lock is held
        fuse.default_window = 60.seconds().into();           // Length of each failure-tracking window

        fuse.service(
            "stripe",
            Service::new()
                .threshold(50)
                .timeout(30.seconds())
                .min_requests(5)
                .release(15.seconds())
                // Peak hours: more tolerant during business hours
                .peak_hours_threshold(60)
                .peak_hours(9, 17),
        )
        .service(
            "mailgun",
            Service::new()
                .threshold(60)
                .timeout(2.minutes())
                .min_requests(10)
                .window(5.minutes()), // 5-minute window for this lower-traffic service
        );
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
| `status_page.polling_interval` | 2s | |

Each `Service` setting you leave unset falls back to its `default_*` value. Change `cache_prefix` when several apps share the same Redis instance.

Circuit state lives in the default cache store, so every worker must share it. Use `redis` or `database` in production; the `memory` store only works with a single process.

### Kill switch

Set `FUSE_ENABLED=false` to let every job run without protection. To switch Fuse off at runtime without a deploy, write the `{prefix}:enabled` cache key, which overrides the configuration:

```rust
laravel::cache::put("fuse:enabled", false, 1.hours()).await?;
```

---

## Peak Hours

Configure different thresholds for business hours when every transaction matters:

```rust
Service::new()
    .threshold(40)             // Off-peak: more sensitive (40%)
    .peak_hours_threshold(60)  // Peak hours: more tolerant (60%)
    .peak_hours(9, 17)         // 9 AM to 5 PM
```

During peak hours (9 AM to 5 PM), the circuit uses the higher threshold to maximize successful transactions. Outside peak hours, it uses the lower threshold for earlier protection.

Without `peak_hours_threshold`, a service uses its `threshold` (or `default_threshold` when it sets none) at every hour of the day. With a peak threshold but no `peak_hours`, peak hours run from 9 to 17.

A peak window can cross midnight: `.peak_hours(22, 6)` covers 22:00 to 06:59. Both hours are inclusive, so an end of 17 lasts until 17:59.

Laravel Rust's clock runs in UTC, so peak hours are read in UTC. Set `FUSE_TIMEZONE`, such as `FUSE_TIMEZONE=Europe/Athens`, to read them in your local time.

---

## Tracking Window

Failures are counted in fixed time windows (tumbling buckets), and the circuit only evaluates the failure rate once a window has gathered `min_requests` attempts. This matters for low-volume services: if a service doesn't see `min_requests` attempts within a single window, the failure rate is never checked and the circuit can't trip. The default 60-second window fits busy services. Quieter ones need a wider window so enough attempts accumulate.

Widen the window so enough samples accumulate before the bucket rolls over:

```rust
.service(
    "reports",
    Service::new()
        .min_requests(10)
        .window(10.minutes()), // long enough to gather 10 samples
)
```

Set it globally with `default_window`, per service as above, or on the middleware with `.window(10.minutes())`. Counters expire on their own after twice the window, so there's nothing to clean up.

Successes count in the same window as failures. A service that had 3 successes and then fails 3 times reaches 50% at 6 attempts, not at 5 failures.

Trade-offs to keep in mind: a longer window reacts more slowly and keeps the circuit eligible to stay open longer, and because buckets are tumbling, a failure burst that straddles a boundary is split across two windows, so worst-case detection can lag by up to one window.

---

## Intelligent Failure Classification

Not all errors indicate a service is down. Fuse only counts real outages:

| Error Type | Counted as Failure? | Reason |
|------------|---------------------|--------|
| 500, 502, 503 | Yes | Server errors indicate service problems |
| Connection timeout | Yes | Service is unreachable |
| Connection refused | Yes | Service is unreachable |
| 429 Too Many Requests | No | Service is healthy, just rate limiting |
| 401 Unauthorized | No | Your API key is wrong, not a service issue |
| 403 Forbidden | No | Permission issue, not a service outage |
| 400 Bad Request | Yes | Could indicate API issues |
| 404 Not Found | Yes | Could indicate API changes |

The 401 and 403 rules apply to responses from the HTTP client (`laravel::http::client`). A 429 doesn't count whether it comes from the HTTP client, from `laravel::abort(429)`, or from the rate limiter's `TooManyAttempts`.

This prevents false positives. A rate limit doesn't mean Stripe is down. It means you're sending too many requests.

An error that doesn't count still counts as an attempt, so it lowers the failure rate.

---

## Custom Failure Classification

The default behavior works well for most APIs, but some services deviate from HTTP standards. For example, Stripe returns `500` for idempotency errors that are actually client-side issues, not outages.

You can override the failure classification per service by implementing `FailureClassifier` and setting it on the service:

```rust
.service(
    "stripe",
    Service::new()
        .threshold(50)
        .timeout(30.seconds())
        .min_requests(5)
        .failure_classifier(StripeFailureClassifier),
)
```

### Building on the Default Classifier

The easiest approach is to handle your special cases and fall back to `DefaultFailureClassifier` for the rest:

```rust
use fuse::{DefaultFailureClassifier, FailureClassifier};
use laravel::http::client;

pub struct StripeFailureClassifier;

impl FailureClassifier for StripeFailureClassifier {
    fn should_count(&self, error: &laravel::Error) -> bool {
        // Stripe returns 500 for idempotency errors, which aren't a real outage
        let idempotency = error
            .downcast_ref::<client::Error>()
            .and_then(client::Error::response)
            .is_some_and(|response| response.text().contains("idempotency"));

        !idempotency && DefaultFailureClassifier.should_count(error)
    }
}
```

### Implementing the Trait from Scratch

For full control, implement `FailureClassifier` without the default:

```rust
use fuse::FailureClassifier;

pub struct CustomFailureClassifier;

impl FailureClassifier for CustomFailureClassifier {
    fn should_count(&self, error: &laravel::Error) -> bool {
        // Your classification logic
        true
    }
}
```

When no classifier is set, Fuse uses `DefaultFailureClassifier`, which follows the table above.

### Rate-limited jobs and Retry-After

The classifier keeps 429s from tripping the circuit, but that is all it does. The error itself still reaches the worker, so a rate-limited job counts one of its `max_errors` and retries on its normal `backoff`. Three 429s in a row will fail a job that did nothing wrong, against an API that was up the whole time.

Fuse leaves this alone on purpose. When to retry a rate-limited job, and how long to wait, is retry logic; the circuit breaker's only stake in a 429 is to not mistake it for an outage. Handle the retry side with a small job middleware that reads the delay the API already gave you:

```rust
use laravel::http::{StatusCode, client};
use laravel::queue::{Attempt, Next, middleware};
use laravel::time::ToSpan;

#[middleware]
pub async fn release_rate_limited_jobs(attempt: &Attempt, next: Next) -> laravel::Result<()> {
    let Err(error) = next.run().await else {
        return Ok(());
    };

    let retry_after = error
        .downcast_ref::<client::Error>()
        .and_then(client::Error::response)
        .filter(|response| response.status() == StatusCode::TOO_MANY_REQUESTS)
        .map(|response| {
            response
                .header("retry-after")
                .and_then(|seconds| seconds.parse::<i64>().ok())
                .unwrap_or(30)
        });

    match retry_after {
        Some(seconds) => {
            attempt.release(seconds.seconds());
            Ok(())
        }
        None => Err(error),
    }
}
```

Because the middleware releases instead of returning the error, the 429 no longer counts toward `max_errors` either. Note that `Retry-After` can also be an HTTP date rather than seconds; the parse falls back to 30 in that case, so parse the date form if your API sends it.

List it before the circuit breaker so Fuse still sees and classifies the error:

```rust
fn middleware(&self) -> impl IntoMiddleware {
    (release_rate_limited_jobs, CircuitBreakerMiddleware::new("stripe"))
}
```

The order matters. Placed after `CircuitBreakerMiddleware`, the swallowed 429 looks like a success to the breaker, and a half-open circuit would close on a rate-limited probe.

If you would rather stop the whole service when it is rate limited, a custom classifier that counts 429s does that: enough of them trip the circuit, and every job for that service is released without an HTTP call until the timeout expires. The delay is your `release` setting rather than the header value, and the circuit reports it as an outage, so reach for this only when sustained throttling should be treated as one.

---

## Recovery Strategies

By default, when a circuit is half-open, Fuse lets a single probe job through to test whether the service has recovered. If it succeeds, the circuit closes and traffic returns to full speed; if it fails, the circuit reopens. You don't need to configure anything for this: it's how Fuse works out of the box (`SingleProbe`).

If you would like more control over how a recovered service is tested, you may provide your own recovery strategy by implementing the `RecoveryStrategy` trait. This is entirely optional.

For example, you might warm a slow service back up gradually instead of returning to full speed on the first success:

```rust
use async_trait::async_trait;
use fuse::{CircuitBreaker, RecoveryStrategy};
use laravel::time::ToSpan;

pub struct RampUp;

#[async_trait]
impl RecoveryStrategy for RampUp {
    async fn allows_attempt(&self, breaker: &CircuitBreaker) -> laravel::Result<bool> {
        // Return true to let this half-open job through, false to release it for a later retry.
        Ok(true)
    }

    async fn record_success(&self, breaker: &CircuitBreaker) -> laravel::Result<bool> {
        // Return true to fully close the circuit, false to keep testing.
        let successes = laravel::cache::increment_or_add(&breaker.key("ramp"), 1, 1.minutes()).await?;

        Ok(successes >= 3)
    }

    async fn record_failure(&self, breaker: &CircuitBreaker) -> laravel::Result<()> {
        // Called when a half-open job fails. The circuit reopens around this call.
        Ok(())
    }
}
```

Then set it on the service:

```rust
.service("stripe", Service::new().recovery_strategy(RampUp))
```

Use `breaker.key("your-suffix")` to namespace any cache keys your strategy needs. The trait also has optional methods that see which job is asking (`allows_attempt_for`, `observe_held_job`, `candidate`, and `forget_candidate`); `OldestJobProbe` uses them.

### Where does the probe job go?

When the circuit goes half-open and the test job runs, where does that job go afterwards? Back to the top of the queue where it was, or to the bottom?

It depends on the queue driver, and the same is true for every job released while the circuit is open:

- **Redis** puts a released job in its delayed set, and moves it onto the end of the queue once the delay is up. It lands at the tail.
- **Database** keeps the same row and only pushes back its `available_at`. Workers take due jobs in row order, so a released job keeps its place among the jobs that are due.
- **SQS** hides the message for the delay, so it keeps its slot there, but SQS standard queues don't promise order to begin with.

This matters most for the probe. Say jobs A, B and C were queued in that order when the circuit opened. After the timeout, A runs as the probe and fails. The worker retries A after the job's `backoff`, the circuit is open now, and Fuse releases it with the normal delay. B and C were released the moment the probe slot was taken, so on Redis they are already ahead of A. Which job probes next depends on which one comes due first after the timeout, and it is rarely A.

If you want the oldest held job to remain the recovery probe, switch the service to the `OldestJobProbe` strategy:

```rust
use fuse::OldestJobProbe;

.service("stripe", Service::new().recovery_strategy(OldestJobProbe))
```

It works like this. While the circuit is open, every held job passes through the middleware once per `release` interval, so within one interval Fuse has seen the whole backlog. It keeps the job with the oldest dispatch time, which it reads from the job's ID: Laravel Rust job IDs are UUIDv7s, created at dispatch, and they survive every release. When the circuit goes half-open, only that job is allowed to run; the rest are released as usual. If the probe fails, the same job is the probe next time. It stays the probe until it succeeds, or until it fails for good (through `max_errors` or `retry_for`), at which point the next oldest job takes over.

Every admitted probe also holds a cache lock. `default_probe_lock_ttl` is 65 seconds, and `Service::probe_lock_ttl` overrides it per service. If the job declares a `timeout`, pass it with `.job_timeout(..)` on the middleware, and Fuse holds the lock for at least the timeout plus 5 seconds. Set the value higher than any worker timeout or probe runtime.

What this gives you, precisely:

- The oldest held job is the probe, and it stays the probe across reopen cycles. This holds with any number of workers, because the choice is made by dispatch time, not by which worker popped first.
- Jobs are ordered to the millisecond. Jobs dispatched in the same millisecond tie, and the first one Fuse sees wins.

What it does not give you:

- Jobs dispatched *during* the outage can still overtake held jobs once the circuit closes. A new job is pushed to the tail on arrival; on Redis, a held job lands behind it on its next release cycle. No circuit breaker built on releasing jobs can fully prevent that.
- Ordering among jobs that belong to the same record, such as the steps of one order. That is what job chains are for: the second job isn't dispatched until the first succeeds, so there is only ever one job of the chain in the queue.

While open, `fuse:status` and the status page show the current probe candidate. The candidate can change as Fuse sees older held jobs. Once half-open, the same field shows the elected probe. JSON uses `probe_candidate` (`{ id, dispatched_at, name }`); the table uses the `Probe` column.

One cost to be aware of: if the elected job is sitting in its release delay when the timeout expires, recovery waits for it to come round, up to `release` seconds. That's why the strategy is opt-in.

---

## Events

Fuse dispatches events on every state transition:

```rust
use fuse::events::{CircuitBreakerClosed, CircuitBreakerHalfOpen, CircuitBreakerOpened};
```

### Listening to Events

```rust
// src/listeners/alert_on_circuit_open.rs
use fuse::events::CircuitBreakerOpened;
use laravel::event::{Event, listener};

#[listener]
pub async fn alert_on_circuit_open(event: Event<CircuitBreakerOpened>) {
    tracing::error!(
        service = %event.service,
        failure_rate = event.failure_rate,
        attempts = event.attempts,
        failures = event.failures,
        "Circuit breaker opened",
    );

    // Send Slack notification, page on-call, etc.
}
```

Laravel Rust discovers `#[listener]` functions on its own. A listener that returns an error is reported, and the transition still happens.

### Event Fields

**CircuitBreakerOpened:**
- `service`: The service name (e.g., "stripe")
- `failure_rate`: Current failure percentage
- `attempts`: Total attempts in the window
- `failures`: Failed attempts in the window

**CircuitBreakerHalfOpen:**
- `service`: The service name

**CircuitBreakerClosed:**
- `service`: The service name

### Wiring Events to Monitoring

Fuse only emits events. It deliberately doesn't log, page, or export metrics itself, so nothing about your monitoring stack needs to be known by the package. Point a listener at whichever tool you already use.

**Slack (or any webhook-based alert):**

```rust
use fuse::events::CircuitBreakerOpened;
use laravel::event::{Event, listener};
use laravel::http::client;
use serde_json::json;

#[listener]
pub async fn notify_slack_on_circuit_open(event: Event<CircuitBreakerOpened>) -> laravel::Result<()> {
    client::post(std::env::var("SLACK_WEBHOOK_URL")?)
        .json(json!({
            "text": format!(
                ":rotating_light: Circuit breaker OPEN for *{}*: {:.1}% failure rate ({}/{} requests)",
                event.service, event.failure_rate, event.failures, event.attempts,
            ),
        }))
        .ensure_successful()
        .await?;

    Ok(())
}
```

**Metrics** (Prometheus, StatsD, OpenTelemetry): listen for `CircuitBreakerOpened` and `CircuitBreakerClosed`, and set a `circuit_open` gauge to 1 or 0 for `event.service` with whichever metrics client your app already uses.

---

## Real-World Scenarios

### Stripe goes down at 11 PM

```rust
// src/app.rs
.service(
    "stripe",
    Service::new()
        .threshold(50)          // trip at 50% failure rate
        .timeout(30.seconds())  // wait 30s before probing again
        .min_requests(5),       // need at least 5 attempts to evaluate
)
```

```rust
#[job(retry_for = 1.hours(), max_errors = 3)]
impl ChargeCustomer {
    fn middleware(&self) -> impl IntoMiddleware {
        CircuitBreakerMiddleware::new("stripe").release(20.seconds())
    }

    async fn handle(self) -> laravel::Result<()> {
        // Charge the customer through Stripe...
        Ok(())
    }
}
```

What actually happens, second by second:

1. **11:00:00 PM**: Stripe starts returning `503`s. Jobs still run at full speed; each one waits out a real timeout before failing, and every failure is tallied in the current window.
2. **11:00:04 PM**: The 5th failure lands and the failure rate crosses 50%. The circuit trips: `CircuitBreakerOpened` fires with the failure rate, attempts, and failure count for your listeners to log or alert on.
3. **11:00:04 PM onward**: Every new `ChargeCustomer` job is turned away by the middleware in about a millisecond, no HTTP call made, and is released back onto the queue with a 20s delay. Your workers stay free to process jobs for other services instead of blocking on Stripe timeouts.
4. **11:00:34 PM**: 30 seconds after opening, the next job to run is let through as a single probe. The circuit is now half-open; `CircuitBreakerHalfOpen` fires. Every other released job stays parked, because the recovery strategy only ever admits one probe at a time (see [Recovery Strategies](#recovery-strategies)).
5. **Two outcomes:**
   - **Stripe recovered:** the probe succeeds, the circuit closes, `CircuitBreakerClosed` fires, and the backlog of released jobs drains at full speed as their delays expire.
   - **Stripe is still down:** the probe fails, the circuit reopens immediately (no need to re-accumulate 5 failures), and the cycle repeats from step 4 after another 30s.

Without Fuse, all of those queued jobs would each burn a full HTTP timeout retrying Stripe directly. With it, the queue stops hammering a dead endpoint within one failure window and resumes automatically the moment Stripe answers again.

### Isolating one customer's broken webhook endpoint

A common queue pattern is delivering outbound webhooks to URLs your customers configure themselves. You don't control their uptime, and one customer's misconfigured or down endpoint shouldn't slow down deliveries to everyone else.

Fuse's circuits are keyed by the name you pass in, so naming the circuit per recipient gets you per-recipient isolation for free. No extra config is needed, since an unconfigured circuit name falls back to your `default_*` settings:

```rust
#[derive(Queueable)]
pub struct DeliverWebhook {
    pub endpoint_id: i64,
    pub url: String,
    pub payload: serde_json::Value,
}

#[job(retry_for = 1.days(), max_errors = 3)]
impl DeliverWebhook {
    fn middleware(&self) -> impl IntoMiddleware {
        CircuitBreakerMiddleware::new(format!("webhook:{}", self.endpoint_id)).release(30.seconds())
    }

    async fn handle(self) -> laravel::Result<()> {
        client::post(&self.url)
            .timeout(5.seconds())
            .json(self.payload)
            .ensure_successful()
            .await?;

        Ok(())
    }
}
```

If endpoint `#42` starts timing out, only the `webhook:42` circuit trips. Deliveries to endpoints `#7`, `#118`, and everyone else keep flowing at full speed through the same queue, same workers, same job. They're each tracked under their own name and never see endpoint 42's failures. Once endpoint 42 recovers, its circuit closes independently, exactly like the Stripe scenario above.

**Caveat:** `fuse:status`, `fuse:open`/`fuse:close`, and the status page only know about services added to `FuseConfig`. They can't discover dynamically named circuits like `webhook:42`. If you need CLI or dashboard visibility into a specific high-traffic endpoint, add it to `FuseConfig` explicitly; otherwise, inspect it in code with `CircuitBreaker::new(format!("webhook:{id}")).stats().await?`.

---

## Status Page

Fuse includes a real-time monitoring dashboard that shows the state of all your circuit breakers.

<p align="center">
  <img src="art/status-page.png" width="900" alt="Fuse Status Page">
</p>

### Enable the Status Page

Add to your `.env`:

```ini
FUSE_STATUS_PAGE_ENABLED=true
```

The status page is available at `/fuse` (configurable via `FUSE_STATUS_PAGE_PREFIX`), with its data at `/fuse/data`.

### Authorization

Access is controlled by a `ViewFuse` implementation, the counterpart of the PHP package's `viewFuse` gate. By default, only the `local` environment is allowed. Register your own in `src/app.rs`:

```rust
use std::sync::Arc;

use async_trait::async_trait;
use fuse::status_page::ViewFuse;
use laravel::http::Request;

struct AdminsOnly;

#[async_trait]
impl ViewFuse for AdminsOnly {
    async fn allows(&self, request: &Request) -> laravel::Result<bool> {
        Ok(request.header("x-admin-token") == Some("secret"))
    }
}

Application::configure().with_services(|app| {
    app.instance_as(Arc::new(AdminsOnly) as Arc<dyn ViewFuse>);
});
```

Requests it refuses get a `403`. While the status page is disabled, its routes answer `404`.

### Configuration

```rust
let fuse = config.section_mut::<FuseConfig>();

fuse.status_page.enabled = true;                        // FUSE_STATUS_PAGE_ENABLED
fuse.status_page.prefix = "ops/fuse".to_owned();        // FUSE_STATUS_PAGE_PREFIX
fuse.status_page.polling_interval = 5.seconds().into(); // Frontend refresh interval
```

### What It Shows

- **Circuit state** for each configured service (CLOSED, OPEN, HALF-OPEN)
- **State history** with timestamped transitions
- **Live stats**: attempts, failures, failure rate per window
- **Recovery info**: when the circuit opened and when it will test recovery
- **Elected probe job**: which job will test recovery, when a service uses `OldestJobProbe`
- **Auto-refresh**: polls the backend every 2 seconds (configurable)

If Fuse can't read the cache, the page says the data is unavailable and `/fuse/data` answers `503`.

---

## Console Commands

Fuse includes commands for inspecting and manually controlling circuit breakers. Run them with your application's binary, such as `laravel fuse:status` or `cargo run -- fuse:status`.

### Check circuit status

```shell
laravel fuse:status                # all services
laravel fuse:status stripe         # single service
laravel fuse:status --json         # JSON output
```

Outputs a table with the current state, failure rate, request counts, threshold, timeout, window, and probe for each circuit.

### Reset a circuit

```shell
laravel fuse:reset                 # all services
laravel fuse:reset stripe          # single service
```

Resets the circuit to CLOSED state and clears all stats for the current window.

### Manually open a circuit

```shell
laravel fuse:open stripe
```

Forces the circuit OPEN immediately. Useful when you know a service is down and want to protect your queue before failures accumulate. The circuit will recover automatically after the configured `timeout`.

### Manually close a circuit

```shell
laravel fuse:close stripe
```

Forces the circuit CLOSED immediately. Useful when a service has recovered but the circuit hasn't timed out yet.

---

## Fallback Strategies

When the circuit opens, your application needs a plan. Here are common strategies:

**Return cached data**: Show last known prices, cached shipping rates, or stale product info. Slightly stale data beats an error page.

**Use a fallback service**: Switch to a backup payment provider, or show "payment pending" and queue it for later.

**Queue for later**: Fuse already does this by releasing jobs. For requests handled inline, dispatch a job to retry when the circuit closes.

**Graceful degradation**: Hide the feature entirely. Can't load recommendations? Don't show that section. The page still works.

---

## Direct Usage

Use the circuit breaker directly outside of jobs, such as in a handler:

```rust
use fuse::CircuitBreaker;

let breaker = CircuitBreaker::new("stripe");

if breaker.is_open().await? {
    // Circuit is open, so use the fallback
    return fallback_response().await;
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

### Check Circuit State

```rust
let breaker = CircuitBreaker::new("stripe");

breaker.is_closed().await?;     // Normal operations
breaker.is_open().await?;       // Protected, failing fast
breaker.is_half_open().await?;  // Testing recovery
breaker.state().await?;         // CircuitState::Closed, Open, or HalfOpen

breaker.stats().await?;         // Get full statistics
breaker.reset().await?;         // Manually reset to closed
breaker.force_open().await?;    // Open now; returns whether the state changed
breaker.force_close().await?;   // Close now; returns whether the state changed
```

---

## Differences from the PHP Package

The circuit behaves the same: the same states, windows, thresholds, events, cache keys, commands, and status page. The differences come from Rust and Laravel Rust:

- **Configuration** lives in `src/app.rs` as `FuseConfig`, not in `config/fuse.php`. Classifiers and strategies are values, not class names.
- **`#[UseCircuitBreaker]`** becomes a `middleware()` tuple, because Rust has no runtime attributes.
- **`$tries = 0` and `$maxExceptions`** become `retry_for` and `max_errors`.
- **The job timeout** isn't visible to middleware, so pass it with `.job_timeout(..)`.
- **The `viewFuse` gate and `status_page.middleware`** become one `ViewFuse` implementation.
- **`OldestJobProbe`** dates jobs to the millisecond from their UUIDv7 ID, so jobs dispatched in the same second are ordered too. Its candidate is `{ id, dispatched_at, name }` in `fuse:status --json`, where PHP has `{ uuid, created_at, name }`.
- **Peak hours** read the clock in UTC unless `FUSE_TIMEZONE` is set, because Laravel Rust's clock runs in UTC.

---

## Requirements

- Rust 1.99+
- Laravel Rust 0.7
- Redis or the database cache store in production, so every worker shares the circuit's state and the probe lock

| laravel-fuse | Laravel Rust |
| --- | --- |
| 0.5 | 0.7 |
| 0.4 | 0.5 |
| 0.3 | 0.4 |
| 0.2 | 0.3 |
| 0.1 | 0.2 |

---

## Testing

```shell
cargo test
```

---

## Credits

Built by [Harris Raftopoulos](https://x.com/harrisrafto). Ported from [Fuse for Laravel](https://github.com/harris21/laravel-fuse), built for [Laracon India 2026](https://laracon.in).

YouTube: [@harrisrafto](https://youtube.com/@harrisrafto)

Video walkthrough: [Watch on YouTube](https://www.youtube.com/watch?v=w-QKqTPbcqs)

Based on the circuit breaker pattern from Michael Nygard's *Release It!* and popularized by Martin Fowler.

---

## License

MIT
