use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Simple per-provider token-bucket rate limiter + circuit breaker.
pub struct ProviderGuard {
    pub name: &'static str,
    min_interval: Duration,
    failure_threshold: u32,
    open_duration: Duration,
    state: Mutex<GuardState>,
}

struct GuardState {
    last_call: Option<Instant>,
    consecutive_failures: u32,
    open_until: Option<Instant>,
}

impl ProviderGuard {
    pub fn new(
        name: &'static str,
        requests_per_second: f64,
        failure_threshold: u32,
        open_seconds: u64,
    ) -> Self {
        let min_interval = if requests_per_second > 0.0 {
            Duration::from_secs_f64(1.0 / requests_per_second)
        } else {
            Duration::from_millis(0)
        };
        Self {
            name,
            min_interval,
            failure_threshold: failure_threshold.max(1),
            open_duration: Duration::from_secs(open_seconds.max(1)),
            state: Mutex::new(GuardState {
                last_call: None,
                consecutive_failures: 0,
                open_until: None,
            }),
        }
    }

    pub fn allow(&self) -> bool {
        let mut st = self.state.lock().unwrap();
        if let Some(until) = st.open_until {
            if Instant::now() < until {
                return false;
            }
            st.open_until = None;
            st.consecutive_failures = 0;
        }
        st.last_call.is_none() || true
    }

    pub async fn acquire(&self) -> bool {
        let wait = {
            let mut st = self.state.lock().unwrap();
            let now = Instant::now();
            if let Some(until) = st.open_until {
                if now < until {
                    return false;
                }
                st.open_until = None;
                st.consecutive_failures = 0;
            }
            match st.last_call {
                Some(last) => {
                    let elapsed = now.saturating_duration_since(last);
                    if elapsed < self.min_interval {
                        let d = self.min_interval - elapsed;
                        st.last_call = Some(now + d);
                        d
                    } else {
                        st.last_call = Some(now);
                        Duration::from_millis(0)
                    }
                }
                None => {
                    st.last_call = Some(now);
                    Duration::from_millis(0)
                }
            }
        };
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
        true
    }

    pub fn record_success(&self) {
        let mut st = self.state.lock().unwrap();
        st.consecutive_failures = 0;
        st.open_until = None;
    }

    pub fn record_failure(&self) {
        let mut st = self.state.lock().unwrap();
        st.consecutive_failures += 1;
        if st.consecutive_failures >= self.failure_threshold {
            st.open_until = Some(Instant::now() + self.open_duration);
            tracing::warn!(
                provider = self.name,
                failures = st.consecutive_failures,
                open_secs = self.open_duration.as_secs(),
                "Circuit breaker opened"
            );
        }
    }
}
