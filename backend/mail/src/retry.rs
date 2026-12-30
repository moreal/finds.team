use std::time::Duration;

use async_trait::async_trait;

use crate::{DeliveryContext, DeliveryResult, InvalidMail, MailMessage, MailProvider, MailTransport, require};

#[derive(Clone, Copy, Debug)]
pub struct RetryPolicy {
    max_attempts: u32,
    initial_delay: Duration,
    maximum_delay: Duration,
    jitter_ratio: f64,
}

impl RetryPolicy {
    pub fn new(
        max_attempts: u32,
        initial_delay: Duration,
        maximum_delay: Duration,
        jitter_ratio: f64,
    ) -> Result<Self, InvalidMail> {
        require(max_attempts >= 1, "At least one mail attempt is required")?;
        require(maximum_delay >= initial_delay, "Invalid maximum mail retry delay")?;
        require((0.0..=1.0).contains(&jitter_ratio), "Invalid mail retry jitter ratio")?;
        Ok(Self { max_attempts, initial_delay, maximum_delay, jitter_ratio })
    }

    fn delay_after(&self, attempt: u32, sample: f64) -> Duration {
        let doublings = 2u32.saturating_pow(attempt - 1);
        let backoff = self.initial_delay.saturating_mul(doublings).min(self.maximum_delay);
        backoff.mul_f64(1.0 + (sample * 2.0 - 1.0) * self.jitter_ratio).min(self.maximum_delay)
    }
}

/// Retries only definite temporary rejections with jittered exponential backoff.
pub struct RetryTransport<T> {
    child: T,
    policy: RetryPolicy,
}

impl<T> RetryTransport<T> {
    pub fn new(child: T, policy: RetryPolicy) -> Self {
        Self { child, policy }
    }
}

#[async_trait]
impl<T: MailTransport> MailTransport for RetryTransport<T> {
    fn provider(&self) -> MailProvider {
        self.child.provider()
    }

    async fn send(&self, message: &MailMessage, context: &DeliveryContext) -> DeliveryResult {
        let mut context = context.clone();
        context.attempt = 1;
        loop {
            let result = self.child.send(message, &context).await;
            if !result.is_retryable() || context.attempt == self.policy.max_attempts {
                return result;
            }
            tokio::time::sleep(self.policy.delay_after(context.attempt, rand::random())).await;
            context.attempt += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_is_jittered_and_bounded() {
        let policy =
            |ratio| RetryPolicy::new(9, Duration::from_millis(100), Duration::from_millis(350), ratio).unwrap();
        let delays: Vec<_> = (1..=4).map(|attempt| policy(0.0).delay_after(attempt, 0.9).as_millis()).collect();
        assert_eq!(delays, [100, 200, 350, 350]);
        assert_eq!(policy(0.2).delay_after(1, 0.0).as_millis(), 80);
        assert_eq!(policy(0.2).delay_after(1, 1.0).as_millis(), 120);
        assert_eq!(policy(0.2).delay_after(3, 1.0).as_millis(), 350);
        assert_eq!(policy(0.2).delay_after(40, 0.5).as_millis(), 350);
    }

    #[test]
    fn invalid_policies_are_rejected() {
        let millis = Duration::from_millis;
        assert!(RetryPolicy::new(0, millis(1), millis(2), 0.0).is_err());
        assert!(RetryPolicy::new(1, millis(3), millis(2), 0.0).is_err());
        assert!(RetryPolicy::new(1, millis(1), millis(2), 1.1).is_err());
        assert!(RetryPolicy::new(1, millis(1), millis(2), f64::NAN).is_err());
    }
}
