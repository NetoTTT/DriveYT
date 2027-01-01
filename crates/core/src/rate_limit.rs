use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::models::Timestamp;

pub const SECS_PER_DAY: i64 = 86_400;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActionClass {
    Read,
    Write,
    UploadStart,
    Delete,
}

impl ActionClass {
    pub const ALL: [ActionClass; 4] = [Self::Read, Self::Write, Self::UploadStart, Self::Delete];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::UploadStart => "upload_start",
            Self::Delete => "delete",
        }
    }
}

/// `capacity` actions per `period_secs`, refilled continuously.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BucketSpec {
    pub capacity: u32,
    pub period_secs: i64,
}

impl BucketSpec {
    pub const fn new(capacity: u32, period_secs: i64) -> Self {
        Self {
            capacity,
            period_secs,
        }
    }

    fn rate(&self) -> f64 {
        self.capacity as f64 / self.period_secs.max(1) as f64
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RateLimits {
    pub buckets: HashMap<ActionClass, BucketSpec>,
    pub daily_uploads: Option<u32>,
    /// Random extra delay, in seconds, added to bucket waits.
    pub jitter_max_secs: u32,
}

impl Default for RateLimits {
    fn default() -> Self {
        Self {
            buckets: HashMap::from([
                (ActionClass::Read, BucketSpec::new(30, 60)),
                (ActionClass::Write, BucketSpec::new(10, 60)),
                (ActionClass::UploadStart, BucketSpec::new(1, 180)),
                (ActionClass::Delete, BucketSpec::new(5, 60)),
            ]),
            daily_uploads: Some(50),
            jitter_max_secs: 20,
        }
    }
}

impl RateLimits {
    pub fn unlimited() -> Self {
        Self {
            buckets: HashMap::new(),
            daily_uploads: None,
            jitter_max_secs: 0,
        }
    }

    pub fn with(mut self, class: ActionClass, spec: BucketSpec) -> Self {
        self.buckets.insert(class, spec);
        self
    }

    pub fn with_jitter(mut self, max_secs: u32) -> Self {
        self.jitter_max_secs = max_secs;
        self
    }
}

pub trait JitterRng: Send + Sync {
    fn next_u64(&self) -> u64;
}

/// Small xorshift generator; jitter does not need cryptographic quality.
#[derive(Debug)]
pub struct XorShiftRng(AtomicU64);

impl XorShiftRng {
    pub fn new(seed: u64) -> Self {
        Self(AtomicU64::new(seed.max(1)))
    }

    pub fn from_time() -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15);
        Self::new(nanos ^ 0x9E37_79B9_7F4A_7C15)
    }
}

impl JitterRng for XorShiftRng {
    fn next_u64(&self) -> u64 {
        let mut x = self.0.load(Ordering::Relaxed);
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0.store(x, Ordering::Relaxed);
        x
    }
}

/// Persistable part of the limiter: today's upload count and YouTube's block.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RateSnapshot {
    pub day: i64,
    pub uploads: u32,
    pub blocked_until: Option<Timestamp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Denied {
    /// Bucket empty; a token is available at this time.
    RetryAt(Timestamp),
    /// Daily upload limit reached (local cap or reported by YouTube) until this time.
    DailyLimit(Timestamp),
}

impl Denied {
    pub fn at(self) -> Timestamp {
        match self {
            Self::RetryAt(t) | Self::DailyLimit(t) => t,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Bucket {
    spec: BucketSpec,
    tokens: f64,
    updated: Timestamp,
}

impl Bucket {
    fn new(spec: BucketSpec, now: Timestamp) -> Self {
        Self {
            spec,
            tokens: spec.capacity as f64,
            updated: now,
        }
    }

    fn refill(&mut self, now: Timestamp) {
        if now > self.updated {
            let gained = (now - self.updated) as f64 * self.spec.rate();
            self.tokens = (self.tokens + gained).min(self.spec.capacity as f64);
            self.updated = now;
        }
    }

    fn ready_at(&self, now: Timestamp) -> Timestamp {
        let missing = (1.0 - self.tokens).max(0.0);
        now + (missing / self.spec.rate()).ceil() as i64
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DailyStatus {
    pub day: i64,
    pub used: u32,
    pub limit: Option<u32>,
    pub blocked_until: Option<Timestamp>,
}

#[derive(Debug, Default)]
struct State {
    buckets: HashMap<ActionClass, Bucket>,
    daily: DailyStatus,
}

/// Token buckets per action class plus a daily upload counter. Time comes from the caller.
#[derive(Debug)]
pub struct RateLimiter {
    limits: RateLimits,
    state: Mutex<State>,
    rng: Box<dyn JitterRng>,
}

impl std::fmt::Debug for dyn JitterRng {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("JitterRng")
    }
}

pub fn day_of(now: Timestamp) -> i64 {
    now.div_euclid(SECS_PER_DAY)
}

pub fn next_day_start(now: Timestamp) -> Timestamp {
    (day_of(now) + 1) * SECS_PER_DAY
}

impl RateLimiter {
    pub fn new(limits: RateLimits) -> Self {
        let daily = DailyStatus {
            limit: limits.daily_uploads,
            ..Default::default()
        };
        Self {
            limits,
            state: Mutex::new(State {
                buckets: HashMap::new(),
                daily,
            }),
            rng: Box::new(XorShiftRng::from_time()),
        }
    }

    pub fn with_rng(mut self, rng: impl JitterRng + 'static) -> Self {
        self.rng = Box::new(rng);
        self
    }

    fn jitter(&self) -> i64 {
        match self.limits.jitter_max_secs {
            0 => 0,
            max => (self.rng.next_u64() % (max as u64 + 1)) as i64,
        }
    }

    pub fn snapshot(&self, now: Timestamp) -> RateSnapshot {
        let mut st = self.lock();
        Self::roll_day(&mut st.daily, now);
        RateSnapshot {
            day: st.daily.day,
            uploads: st.daily.used,
            blocked_until: st.daily.blocked_until,
        }
    }

    /// Restores persisted state; a snapshot from another UTC day only keeps a still-active block.
    pub fn restore(&self, snap: RateSnapshot, now: Timestamp) {
        let mut st = self.lock();
        st.daily.day = snap.day;
        st.daily.used = snap.uploads;
        st.daily.blocked_until = snap.blocked_until;
        Self::roll_day(&mut st.daily, now);
    }

    pub fn unlimited() -> Self {
        Self::new(RateLimits::unlimited())
    }

    pub fn limits(&self) -> &RateLimits {
        &self.limits
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn roll_day(daily: &mut DailyStatus, now: Timestamp) {
        let day = day_of(now);
        if day != daily.day {
            daily.day = day;
            daily.used = 0;
        }
        if daily.blocked_until.is_some_and(|t| now >= t) {
            daily.blocked_until = None;
        }
    }

    fn daily_denied(daily: &DailyStatus, now: Timestamp) -> Option<Denied> {
        if let Some(t) = daily.blocked_until {
            return Some(Denied::DailyLimit(t));
        }
        match daily.limit {
            Some(max) if daily.used >= max => Some(Denied::DailyLimit(next_day_start(now))),
            _ => None,
        }
    }

    /// Checks without consuming.
    pub fn check(&self, class: ActionClass, now: Timestamp) -> Result<(), Denied> {
        let mut st = self.lock();
        self.evaluate(&mut st, class, now).map(|_| ())
    }

    fn evaluate(
        &self,
        st: &mut State,
        class: ActionClass,
        now: Timestamp,
    ) -> Result<Option<ActionClass>, Denied> {
        if class == ActionClass::UploadStart {
            Self::roll_day(&mut st.daily, now);
            if let Some(d) = Self::daily_denied(&st.daily, now) {
                return Err(d);
            }
        }
        let Some(spec) = self.limits.buckets.get(&class).copied() else {
            return Ok(None);
        };
        let bucket = st
            .buckets
            .entry(class)
            .or_insert_with(|| Bucket::new(spec, now));
        bucket.refill(now);
        if bucket.tokens >= 1.0 {
            Ok(Some(class))
        } else {
            Err(Denied::RetryAt(bucket.ready_at(now) + self.jitter()))
        }
    }

    /// Consumes one token of `class` (and one daily upload for `UploadStart`).
    pub fn try_acquire(&self, class: ActionClass, now: Timestamp) -> Result<(), Denied> {
        let mut st = self.lock();
        if let Some(c) = self.evaluate(&mut st, class, now)? {
            st.buckets
                .get_mut(&c)
                .expect("bucket created by evaluate")
                .tokens -= 1.0;
        }
        if class == ActionClass::UploadStart {
            st.daily.used += 1;
        }
        Ok(())
    }

    /// YouTube reported its daily limit: block uploads until the next day.
    pub fn block_daily(&self, now: Timestamp) -> Timestamp {
        let mut st = self.lock();
        Self::roll_day(&mut st.daily, now);
        let until = next_day_start(now);
        st.daily.blocked_until = Some(st.daily.blocked_until.map_or(until, |t| t.max(until)));
        until
    }

    pub fn clear_daily_block(&self) {
        self.lock().daily.blocked_until = None;
    }

    pub fn is_daily_blocked(&self, now: Timestamp) -> Option<Timestamp> {
        let mut st = self.lock();
        Self::roll_day(&mut st.daily, now);
        Self::daily_denied(&st.daily, now).map(Denied::at)
    }

    pub fn daily_status(&self, now: Timestamp) -> DailyStatus {
        let mut st = self.lock();
        Self::roll_day(&mut st.daily, now);
        st.daily
    }

    /// Restores today's usage, e.g. counted from jobs started today in the store.
    pub fn set_daily_used(&self, now: Timestamp, used: u32) {
        let mut st = self.lock();
        Self::roll_day(&mut st.daily, now);
        st.daily.used = used;
    }

    pub fn available(&self, class: ActionClass, now: Timestamp) -> Option<f64> {
        let spec = self.limits.buckets.get(&class).copied()?;
        let mut st = self.lock();
        let b = st
            .buckets
            .entry(class)
            .or_insert_with(|| Bucket::new(spec, now));
        b.refill(now);
        Some(b.tokens)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limiter() -> RateLimiter {
        RateLimiter::new(
            RateLimits::unlimited()
                .with(ActionClass::Write, BucketSpec::new(2, 60))
                .with(ActionClass::UploadStart, BucketSpec::new(1, 100)),
        )
    }

    #[test]
    fn bucket_allows_burst_then_refills() {
        let l = limiter();
        assert!(l.try_acquire(ActionClass::Write, 0).is_ok());
        assert!(l.try_acquire(ActionClass::Write, 0).is_ok());
        assert_eq!(
            l.try_acquire(ActionClass::Write, 0),
            Err(Denied::RetryAt(30))
        );
        assert_eq!(
            l.try_acquire(ActionClass::Write, 29),
            Err(Denied::RetryAt(30))
        );
        assert!(l.try_acquire(ActionClass::Write, 30).is_ok());
        assert!(l.try_acquire(ActionClass::Write, 30).is_err());
        assert!(l.try_acquire(ActionClass::Write, 1000).is_ok());
        assert!(l.available(ActionClass::Write, 1000).unwrap() < 2.0);
    }

    #[test]
    fn classes_are_independent_and_unconfigured_is_unlimited() {
        let l = limiter();
        l.try_acquire(ActionClass::Write, 0).unwrap();
        l.try_acquire(ActionClass::Write, 0).unwrap();
        for _ in 0..100 {
            l.try_acquire(ActionClass::Read, 0).unwrap();
        }
        assert!(l.try_acquire(ActionClass::UploadStart, 0).is_ok());
        assert_eq!(l.available(ActionClass::Read, 0), None);
    }

    #[test]
    fn check_does_not_consume() {
        let l = limiter();
        for _ in 0..5 {
            l.check(ActionClass::UploadStart, 0).unwrap();
        }
        l.try_acquire(ActionClass::UploadStart, 0).unwrap();
        assert_eq!(
            l.check(ActionClass::UploadStart, 0),
            Err(Denied::RetryAt(100))
        );
    }

    #[test]
    fn local_daily_cap_resets_next_day() {
        let mut limits = RateLimits::unlimited();
        limits.daily_uploads = Some(2);
        let l = RateLimiter::new(limits);
        let t = 10 * SECS_PER_DAY + 500;
        l.try_acquire(ActionClass::UploadStart, t).unwrap();
        l.try_acquire(ActionClass::UploadStart, t).unwrap();
        assert_eq!(
            l.try_acquire(ActionClass::UploadStart, t),
            Err(Denied::DailyLimit(11 * SECS_PER_DAY))
        );
        assert_eq!(l.daily_status(t).used, 2);
        assert!(l.try_acquire(ActionClass::Write, t).is_ok());
        assert!(
            l.try_acquire(ActionClass::UploadStart, 11 * SECS_PER_DAY)
                .is_ok()
        );
        assert_eq!(l.daily_status(11 * SECS_PER_DAY).used, 1);
    }

    #[test]
    fn reported_limit_blocks_until_next_day() {
        let l = RateLimiter::unlimited();
        let until = l.block_daily(100);
        assert_eq!(until, SECS_PER_DAY);
        assert_eq!(l.is_daily_blocked(5000), Some(SECS_PER_DAY));
        assert_eq!(
            l.try_acquire(ActionClass::UploadStart, 5000),
            Err(Denied::DailyLimit(SECS_PER_DAY))
        );
        assert!(l.try_acquire(ActionClass::Read, 5000).is_ok());
        assert_eq!(l.is_daily_blocked(SECS_PER_DAY), None);
        l.block_daily(SECS_PER_DAY + 1);
        l.clear_daily_block();
        assert!(
            l.try_acquire(ActionClass::UploadStart, SECS_PER_DAY + 2)
                .is_ok()
        );
    }

    #[test]
    fn restored_usage_counts_toward_cap() {
        let mut limits = RateLimits::unlimited();
        limits.daily_uploads = Some(3);
        let l = RateLimiter::new(limits);
        l.set_daily_used(0, 3);
        assert!(matches!(
            l.try_acquire(ActionClass::UploadStart, 1),
            Err(Denied::DailyLimit(_))
        ));
    }

    struct SeqRng(Mutex<Vec<u64>>);
    impl JitterRng for SeqRng {
        fn next_u64(&self) -> u64 {
            self.0.lock().unwrap().remove(0)
        }
    }

    #[test]
    fn jitter_extends_bucket_waits_within_bound() {
        let l = RateLimiter::new(
            RateLimits::unlimited()
                .with(ActionClass::Write, BucketSpec::new(1, 60))
                .with_jitter(10),
        )
        .with_rng(SeqRng(Mutex::new(vec![7, 23, 10])));
        l.try_acquire(ActionClass::Write, 0).unwrap();
        assert_eq!(
            l.try_acquire(ActionClass::Write, 0),
            Err(Denied::RetryAt(67))
        );
        assert_eq!(
            l.try_acquire(ActionClass::Write, 0),
            Err(Denied::RetryAt(61))
        );
        assert_eq!(
            l.try_acquire(ActionClass::Write, 0),
            Err(Denied::RetryAt(70))
        );
    }

    #[test]
    fn default_rng_jitter_stays_in_range() {
        let l = RateLimiter::new(
            RateLimits::unlimited()
                .with(ActionClass::Write, BucketSpec::new(1, 60))
                .with_jitter(5),
        );
        l.try_acquire(ActionClass::Write, 0).unwrap();
        for _ in 0..200 {
            let at = l.check(ActionClass::Write, 0).unwrap_err().at();
            assert!((60..=65).contains(&at));
        }
    }

    #[test]
    fn snapshot_restore_round_trip_and_day_rollover() {
        let mut limits = RateLimits::unlimited();
        limits.daily_uploads = Some(2);
        let t = 5 * SECS_PER_DAY + 10;
        let a = RateLimiter::new(limits.clone());
        a.try_acquire(ActionClass::UploadStart, t).unwrap();
        a.try_acquire(ActionClass::UploadStart, t).unwrap();
        let snap = a.snapshot(t);
        assert_eq!(
            snap,
            RateSnapshot {
                day: 5,
                uploads: 2,
                blocked_until: None
            }
        );

        let b = RateLimiter::new(limits.clone());
        b.restore(snap, t + 100);
        assert!(matches!(
            b.try_acquire(ActionClass::UploadStart, t + 100),
            Err(Denied::DailyLimit(_))
        ));

        let c = RateLimiter::new(limits.clone());
        c.restore(snap, 6 * SECS_PER_DAY);
        assert_eq!(c.daily_status(6 * SECS_PER_DAY).used, 0);

        let d = RateLimiter::new(limits);
        let blocked = RateSnapshot {
            day: 5,
            uploads: 0,
            blocked_until: Some(6 * SECS_PER_DAY),
        };
        d.restore(blocked, t);
        assert_eq!(d.is_daily_blocked(t), Some(6 * SECS_PER_DAY));
        d.restore(blocked, 6 * SECS_PER_DAY);
        assert_eq!(d.is_daily_blocked(6 * SECS_PER_DAY), None);
    }
}
