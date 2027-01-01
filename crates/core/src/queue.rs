use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use futures::future::join_all;

use crate::deletion::{DeleteDecision, DeletionPolicy};
use crate::driver::{StudioDriver, UploadRequest, VideoMetadata};
use crate::error::{CoreError, CoreResult};
use crate::identity::{self, StreamHasher};
use crate::models::{JobId, ProfileId, Timestamp, UploadJob, UploadState};
use crate::rate_limit::{ActionClass, Denied, RateLimiter, RateLimits};
use crate::store::{self, QueuePause, Store};
use crate::verification::{LocalContext, Verdict, VerificationRules, evaluate};

pub trait Clock: Send + Sync {
    fn now(&self) -> Timestamp;
}

#[derive(Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        store::now()
    }
}

pub trait LocalFs: Send + Sync {
    fn file_size(&self, path: &str) -> CoreResult<u64>;
    fn delete(&self, path: &str) -> CoreResult<()>;
    fn trash(&self, path: &str) -> CoreResult<()>;
}

#[derive(Debug, Default)]
pub struct RealFs;

impl LocalFs for RealFs {
    fn file_size(&self, path: &str) -> CoreResult<u64> {
        std::fs::metadata(path)
            .map(|m| m.len())
            .map_err(|e| CoreError::Io(format!("{path}: {e}")))
    }

    fn delete(&self, path: &str) -> CoreResult<()> {
        std::fs::remove_file(path).map_err(|e| CoreError::Io(format!("{path}: {e}")))
    }

    fn trash(&self, path: &str) -> CoreResult<()> {
        trash::delete(path).map_err(|e| CoreError::Io(format!("{path}: {e}")))
    }
}

#[derive(Debug, Clone)]
pub struct QueueConfig {
    pub max_concurrent: usize,
    pub max_attempts: u32,
    pub backoff_base_secs: i64,
    pub backoff_max_secs: i64,
    pub poll_interval_secs: i64,
    pub verification: VerificationRules,
    pub deletion: DeletionPolicy,
    pub rate_limits: RateLimits,
    /// Pauses the whole queue after this many consecutive job failures; 0 disables it.
    pub breaker_threshold: u32,
    /// Upload chunk size pushed to the driver; None keeps the driver's own.
    pub chunk_size: Option<u64>,
}

impl Default for QueueConfig {
    fn default() -> Self {
        Self {
            max_concurrent: 2,
            max_attempts: 5,
            backoff_base_secs: 10,
            backoff_max_secs: 900,
            poll_interval_secs: 30,
            verification: VerificationRules::default(),
            deletion: DeletionPolicy::default(),
            rate_limits: RateLimits::default(),
            breaker_threshold: 3,
            chunk_size: None,
        }
    }
}

impl QueueConfig {
    pub fn backoff(&self, attempts: u32) -> i64 {
        let exp = attempts.saturating_sub(1).min(20);
        self.backoff_base_secs
            .saturating_mul(1i64 << exp)
            .min(self.backoff_max_secs)
    }
}

/// Largest gap the upload hasher catches up inline (e.g. after a resume); beyond it the
/// content id is computed in the background once the upload is done.
const MAX_HASH_CATCHUP: u64 = 64 << 20;

/// Runs blocking work on its own thread so the async executor is not stalled.
pub(crate) async fn background<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (tx, rx) = futures::channel::oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.await.ok()
}

enum Step {
    Continue,
    Wait(Timestamp),
    Done,
}

pub struct UploadQueue {
    profile: ProfileId,
    store: Arc<Mutex<Store>>,
    driver: Arc<dyn StudioDriver>,
    fs: Arc<dyn LocalFs>,
    clock: Arc<dyn Clock>,
    config: RwLock<QueueConfig>,
    in_flight: Mutex<HashSet<JobId>>,
    limiter: Arc<RateLimiter>,
    breaker: Mutex<Breaker>,
    hashers: Mutex<HashMap<JobId, Option<StreamHasher>>>,
}

#[derive(Debug, Default)]
struct Breaker {
    consecutive: u32,
    pause: QueuePause,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BreakerStatus {
    pub paused: bool,
    pub reason: Option<String>,
    pub consecutive_failures: u32,
    pub threshold: u32,
}

impl UploadQueue {
    pub fn new(
        profile: ProfileId,
        store: Arc<Mutex<Store>>,
        driver: Arc<dyn StudioDriver>,
        fs: Arc<dyn LocalFs>,
        clock: Arc<dyn Clock>,
        config: QueueConfig,
    ) -> Self {
        let limiter = Arc::new(RateLimiter::new(config.rate_limits.clone()));
        let pause = store
            .lock()
            .ok()
            .and_then(|s| s.load_queue_pause(profile).ok())
            .unwrap_or_default();
        if let Some(size) = config.chunk_size {
            driver.set_chunk_size(size);
        }
        Self {
            profile,
            store,
            driver,
            fs,
            clock,
            config: RwLock::new(config),
            in_flight: Mutex::default(),
            limiter,
            breaker: Mutex::new(Breaker {
                consecutive: 0,
                pause,
            }),
            hashers: Mutex::default(),
        }
    }

    /// Loads the persisted daily count and block into the limiter.
    pub fn restore_limits(&self) -> CoreResult<()> {
        if let Some(snap) = self.with_store(|s| s.load_rate_state(self.profile))? {
            self.limiter.restore(snap, self.clock.now());
        }
        Ok(())
    }

    fn persist_limits(&self) -> CoreResult<()> {
        let snap = self.limiter.snapshot(self.clock.now());
        self.with_store(|s| s.save_rate_state(self.profile, &snap))
    }

    fn breaker(&self) -> std::sync::MutexGuard<'_, Breaker> {
        self.breaker.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn breaker_status(&self) -> BreakerStatus {
        let b = self.breaker();
        BreakerStatus {
            paused: b.pause.paused,
            reason: b.pause.reason.clone(),
            consecutive_failures: b.consecutive,
            threshold: self.cfg().breaker_threshold,
        }
    }

    pub fn is_paused(&self) -> bool {
        self.breaker().pause.paused
    }

    fn set_pause(&self, pause: QueuePause) -> CoreResult<()> {
        self.with_store(|s| s.save_queue_pause(self.profile, &pause))?;
        let mut b = self.breaker();
        b.consecutive = 0;
        b.pause = pause;
        Ok(())
    }

    pub fn pause(&self, reason: &str) -> CoreResult<()> {
        self.set_pause(QueuePause {
            paused: true,
            reason: Some(reason.to_string()),
        })
    }

    pub fn resume(&self) -> CoreResult<()> {
        self.set_pause(QueuePause::default())
    }

    fn record_success(&self) {
        self.breaker().consecutive = 0;
    }

    fn record_failure(&self, msg: &str) -> CoreResult<()> {
        let threshold = self.cfg().breaker_threshold;
        let trip = {
            let mut b = self.breaker();
            b.consecutive += 1;
            threshold > 0 && b.consecutive >= threshold && !b.pause.paused
        };
        if trip {
            self.pause(&format!(
                "paused after {threshold} consecutive failures: {msg}"
            ))?;
        }
        Ok(())
    }

    /// Shares a limiter with other callers (e.g. the service's read/write actions).
    pub fn with_limiter(mut self, limiter: Arc<RateLimiter>) -> Self {
        self.limiter = limiter;
        self
    }

    pub fn limiter(&self) -> &Arc<RateLimiter> {
        &self.limiter
    }

    /// Consumes a token or returns the time the job should wait until.
    fn acquire(&self, job: &UploadJob, class: ActionClass) -> CoreResult<Option<Timestamp>> {
        match self.limiter.try_acquire(class, self.clock.now()) {
            Ok(()) => {
                if class == ActionClass::UploadStart {
                    self.persist_limits()?;
                }
                Ok(None)
            }
            Err(d) => {
                if let Denied::DailyLimit(_) = d {
                    self.event(job.id, "daily_limit", class.as_str())?;
                }
                Ok(Some(d.at()))
            }
        }
    }

    /// Returns jobs blocked by the daily limit to their previous state once the block expires.
    pub fn release_expired_limits(&self) -> CoreResult<usize> {
        let now = self.clock.now();
        if self.limiter.is_daily_blocked(now).is_some() {
            return Ok(0);
        }
        let jobs =
            self.with_store(|s| s.list_jobs(self.profile, Some(UploadState::BlockedLimit)))?;
        let mut n = 0;
        for mut j in jobs
            .into_iter()
            .filter(|j| j.next_attempt_at > 0 && j.next_attempt_at <= now)
        {
            j.state = j.resume_state.take().unwrap_or(UploadState::Queued);
            j.next_attempt_at = 0;
            j.attempts = 0;
            j.error = None;
            self.save(&mut j)?;
            self.event(j.id, "state", j.state.as_str())?;
            n += 1;
        }
        Ok(n)
    }

    pub fn config(&self) -> QueueConfig {
        self.cfg().clone()
    }

    fn cfg(&self) -> std::sync::RwLockReadGuard<'_, QueueConfig> {
        self.config.read().unwrap_or_else(|e| e.into_inner())
    }

    /// Applies a new config to running and future jobs. Rate limits are kept as-is.
    pub fn update_config(&self, mut config: QueueConfig) {
        let mut cur = self.config.write().unwrap_or_else(|e| e.into_inner());
        config.rate_limits = cur.rate_limits.clone();
        if let Some(size) = config.chunk_size
            && cur.chunk_size != Some(size)
        {
            self.driver.set_chunk_size(size);
        }
        *cur = config;
    }

    fn with_store<T>(&self, f: impl FnOnce(&Store) -> CoreResult<T>) -> CoreResult<T> {
        let guard = self
            .store
            .lock()
            .map_err(|_| CoreError::Invalid("store poisoned".into()))?;
        f(&guard)
    }

    fn save(&self, job: &mut UploadJob) -> CoreResult<()> {
        let (old, new) = self.with_store(|s| {
            let old = s.get_job(job.id).ok().map(|j| j.state);
            Ok((old, s.update_job(job)?))
        })?;
        if old != Some(new.state) {
            crate::log::write(
                "queue",
                &format!(
                    "job={} {:?} -> {:?} offset={}/{:?} attempts={}{}",
                    new.id,
                    old,
                    new.state,
                    new.upload_offset,
                    new.file_size,
                    new.attempts,
                    new.error
                        .as_deref()
                        .map(|e| format!(" error={e}"))
                        .unwrap_or_default()
                ),
            );
        }
        *job = new;
        Ok(())
    }

    fn event(&self, job: JobId, kind: &str, msg: &str) -> CoreResult<()> {
        self.with_store(|s| s.add_job_event(job, kind, msg).map(|_| ()))
    }

    fn is_runnable(&self, job: &UploadJob, now: Timestamp) -> bool {
        !job.is_finished() && !job.state.is_blocked() && job.next_attempt_at <= now
    }

    /// Jobs that a tick would start right now, respecting the concurrency limit.
    pub fn runnable_jobs(&self) -> CoreResult<Vec<UploadJob>> {
        let now = self.clock.now();
        let busy = self.in_flight.lock().unwrap().clone();
        let free = self.cfg().max_concurrent.saturating_sub(busy.len());
        let jobs = self.with_store(|s| s.list_jobs(self.profile, None))?;
        Ok(jobs
            .into_iter()
            .filter(|j| !busy.contains(&j.id) && self.is_runnable(j, now))
            .take(free)
            .collect())
    }

    /// Advances up to `max_concurrent` jobs until each one finishes, blocks or has to wait.
    pub async fn tick(&self) -> CoreResult<usize> {
        self.release_expired_limits()?;
        if self.is_paused() {
            return Ok(0);
        }
        let jobs = self.runnable_jobs()?;
        {
            let mut busy = self.in_flight.lock().unwrap();
            for j in &jobs {
                busy.insert(j.id);
            }
        }
        let results = join_all(jobs.iter().map(|j| self.run_job(j.id))).await;
        {
            let mut busy = self.in_flight.lock().unwrap();
            for j in &jobs {
                busy.remove(&j.id);
            }
        }
        results.into_iter().collect::<CoreResult<Vec<_>>>()?;
        Ok(jobs.len())
    }

    /// Next time any waiting job becomes runnable, if any.
    pub fn next_wakeup(&self) -> CoreResult<Option<Timestamp>> {
        if self.is_paused() {
            return Ok(None);
        }
        let jobs = self.with_store(|s| s.list_jobs(self.profile, None))?;
        Ok(jobs
            .iter()
            .filter(|j| {
                !j.is_finished()
                    && (!j.state.is_blocked()
                        || (j.state == UploadState::BlockedLimit && j.next_attempt_at > 0))
            })
            .map(|j| j.next_attempt_at)
            .min())
    }

    async fn run_job(&self, id: JobId) -> CoreResult<()> {
        loop {
            let mut job = self.with_store(|s| s.get_job(id))?;
            if self.is_paused() || !self.is_runnable(&job, self.clock.now()) {
                return Ok(());
            }
            let before = job.state;
            match self.step(&mut job).await {
                Ok(Step::Continue) => {
                    self.record_success();
                    job.attempts = 0;
                    job.error = None;
                    self.save(&mut job)?;
                    if job.state != before {
                        self.event(id, "state", job.state.as_str())?;
                    }
                }
                Ok(Step::Wait(at)) => {
                    job.next_attempt_at = at;
                    self.save(&mut job)?;
                    return Ok(());
                }
                Ok(Step::Done) => {
                    self.record_success();
                    self.save(&mut job)?;
                    return Ok(());
                }
                Err(CoreError::Storage(e)) => return Err(CoreError::Storage(e)),
                Err(e) => {
                    self.fail(&mut job, e)?;
                    return Ok(());
                }
            }
        }
    }

    fn fail(&self, job: &mut UploadJob, err: CoreError) -> CoreResult<()> {
        let msg = err.to_string();
        let now = self.clock.now();
        match err {
            CoreError::AuthRequired | CoreError::UploadLimit(_) => {
                job.resume_state = Some(job.state);
                job.state = if matches!(err, CoreError::AuthRequired) {
                    UploadState::BlockedAuth
                } else {
                    job.next_attempt_at = self.limiter.block_daily(now);
                    self.persist_limits()?;
                    UploadState::BlockedLimit
                };
            }
            CoreError::Transient(_)
            | CoreError::Driver(_)
            | CoreError::Io(_)
            | CoreError::NotFound(_) => {
                job.attempts += 1;
                if job.attempts >= self.cfg().max_attempts {
                    job.resume_state = Some(job.state);
                    job.state = UploadState::Failed;
                } else {
                    job.next_attempt_at = now + self.cfg().backoff(job.attempts);
                }
            }
            _ => {
                job.resume_state = Some(job.state);
                job.state = UploadState::Failed;
            }
        }
        job.error = Some(msg.clone());
        self.save(job)?;
        self.event(job.id, "error", &msg)?;
        if job.state.is_blocked() || job.state == UploadState::Failed {
            self.event(job.id, "state", job.state.as_str())?;
        }
        if !job.state.is_blocked() {
            self.record_failure(&msg)?;
        }
        Ok(())
    }

    async fn step(&self, job: &mut UploadJob) -> CoreResult<Step> {
        match job.state {
            UploadState::Queued => {
                let size = self
                    .fs
                    .file_size(&job.path)
                    .map_err(|e| CoreError::Invalid(format!("cannot read local file: {e}")))?;
                if size == 0 {
                    return Err(CoreError::Invalid("local file is empty".into()));
                }
                if self.link_duplicate(job, size).await? {
                    return Ok(Step::Continue);
                }
                if let Some(at) = self.acquire(job, ActionClass::UploadStart)? {
                    return Ok(Step::Wait(at));
                }
                let req = UploadRequest {
                    path: job.path.clone(),
                    file_size: size,
                    title: job.title.clone(),
                    made_for_kids: job.made_for_kids,
                    content_id: job.content_id.clone(),
                };
                let session = self.driver.start_upload(&req).await?;
                self.hashers().remove(&job.id);
                job.file_size = Some(size);
                job.upload_offset = 0;
                job.upload_session = Some(session);
                job.state = UploadState::Uploading;
                Ok(Step::Continue)
            }
            UploadState::Uploading => self.upload(job).await,
            UploadState::Created => {
                let id = job
                    .video_id
                    .clone()
                    .ok_or_else(|| CoreError::Invalid("created job has no video id".into()))?;
                self.ensure_content_id(job).await?;
                let (description, tags) = match &job.content_id {
                    Some(cid) => (
                        identity::with_marker(&job.description, cid),
                        Some(vec![identity::marker_tag(cid)]),
                    ),
                    None => (job.description.clone(), None),
                };
                let meta = VideoMetadata {
                    title: job.title.clone(),
                    description,
                    visibility: job.visibility,
                    made_for_kids: Some(job.made_for_kids),
                    tags,
                };
                if let Some(at) = self.acquire(job, ActionClass::Write)? {
                    return Ok(Step::Wait(at));
                }
                self.driver.set_metadata(&id, &meta).await?;
                job.state = UploadState::MetadataSet;
                Ok(Step::Continue)
            }
            UploadState::MetadataSet => {
                job.state = UploadState::Processing;
                job.processing_started_at = Some(self.clock.now());
                Ok(Step::Continue)
            }
            UploadState::Processing => {
                let id = job
                    .video_id
                    .clone()
                    .ok_or_else(|| CoreError::Invalid("processing job has no video id".into()))?;
                if let Some(at) = self.acquire(job, ActionClass::Read)? {
                    return Ok(Step::Wait(at));
                }
                let info = self.driver.processing_status(&id).await?;
                let rules = self.cfg().verification.clone();
                match evaluate(&info, &rules, &self.local_context(job)) {
                    Verdict::Verified => {
                        job.state = UploadState::Verified;
                        job.verified_at = Some(self.clock.now());
                        if !job.delete_local_after && self.folder_opted_in(job)? {
                            job.delete_local_after = true;
                            self.event(job.id, "auto_delete", "enabled by folder")?;
                        }
                        Ok(Step::Continue)
                    }
                    Verdict::Pending(_) => {
                        Ok(Step::Wait(self.clock.now() + self.cfg().poll_interval_secs))
                    }
                    Verdict::Failed(reason) => {
                        Err(CoreError::Invalid(format!("processing failed: {reason}")))
                    }
                }
            }
            UploadState::Verified if job.delete_local_after && !job.local_deleted => {
                self.delete_local(job).await
            }
            _ => Ok(Step::Done),
        }
    }

    fn local_context(&self, job: &UploadJob) -> LocalContext {
        LocalContext {
            local_duration_secs: job.local_duration_secs,
            waited_secs: self
                .clock
                .now()
                .saturating_sub(job.processing_started_at.unwrap_or(job.created_at)),
        }
    }

    fn folder_opted_in(&self, job: &UploadJob) -> CoreResult<bool> {
        match job.folder_id {
            Some(f) => self.with_store(|s| match s.folder_auto_delete(f) {
                Err(CoreError::NotFound(_)) => Ok(false),
                r => r,
            }),
            None => Ok(false),
        }
    }

    async fn delete_local(&self, job: &mut UploadJob) -> CoreResult<Step> {
        let policy = self.cfg().deletion.clone();
        let policy = &policy;
        let now = self.clock.now();
        if job.verified_at.is_none() {
            job.verified_at = Some(now);
        }
        if let Some(due) = policy.due_at(job)
            && now < due
        {
            return Ok(Step::Wait(due));
        }
        let id = job
            .video_id
            .clone()
            .ok_or_else(|| CoreError::Invalid("verified job has no video id".into()))?;
        if let Some(at) = self.acquire(job, ActionClass::Read)? {
            return Ok(Step::Wait(at));
        }
        let fresh = match self.driver.processing_status(&id).await {
            Ok(info) => Some(evaluate(
                &info,
                &self.cfg().verification,
                &self.local_context(job),
            )),
            Err(CoreError::NotFound(_)) => None,
            Err(e) => return Err(e),
        };
        let size = self.fs.file_size(&job.path).ok();
        match policy.decide(job, fresh.as_ref(), size, now) {
            DeleteDecision::Delete => {
                let how = if policy.use_recycle_bin {
                    self.fs.trash(&job.path)?;
                    "recycle_bin"
                } else {
                    self.fs.delete(&job.path)?;
                    "permanent"
                };
                self.event(job.id, "local_deleted", how)?;
                job.local_deleted = true;
                job.state = UploadState::LocalDeleted;
                Ok(Step::Continue)
            }
            DeleteDecision::WaitUntil(at) => Ok(Step::Wait(at)),
            DeleteDecision::Recheck(_) => Ok(Step::Wait(now + self.cfg().poll_interval_secs)),
            DeleteDecision::Keep(reason) => {
                self.event(job.id, "delete_skipped", &reason)?;
                job.delete_local_after = false;
                Ok(Step::Done)
            }
        }
    }

    async fn upload(&self, job: &mut UploadJob) -> CoreResult<Step> {
        let Some(session) = job.upload_session.clone() else {
            job.state = UploadState::Queued;
            return Ok(Step::Continue);
        };
        let total = job.file_size.unwrap_or(0);
        let mut progress = match self.driver.query_upload(&session).await {
            Ok(p) => p,
            Err(CoreError::NotFound(_)) => {
                self.event(job.id, "session_expired", &session)?;
                self.hashers().remove(&job.id);
                job.upload_session = None;
                job.upload_offset = 0;
                job.state = UploadState::Queued;
                return Ok(Step::Continue);
            }
            Err(e) => return Err(e),
        };
        loop {
            self.feed_hash(job, progress.offset.min(total), total);
            if progress.offset != job.upload_offset {
                job.upload_offset = progress.offset;
                self.save(job)?;
            }
            if let Some(id) = progress.video_id {
                self.feed_hash(job, total, total);
                job.video_id = Some(id);
                job.upload_offset = total.max(progress.offset);
                job.state = UploadState::Created;
                return Ok(Step::Continue);
            }
            progress = self
                .driver
                .upload_chunk(&session, &job.path, job.upload_offset, total)
                .await?;
        }
    }

    fn hashers(&self) -> std::sync::MutexGuard<'_, HashMap<JobId, Option<StreamHasher>>> {
        self.hashers.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Hashes the bytes sent so far; the content id is set once the whole file went through.
    fn feed_hash(&self, job: &mut UploadJob, to: u64, total: u64) {
        if job.content_id.is_some() || job.fingerprint.is_none() {
            return;
        }
        let path = Path::new(&job.path);
        let mut map = self.hashers();
        let slot = map
            .entry(job.id)
            .or_insert_with(|| Some(StreamHasher::default()));
        let Some(h) = slot else { return };
        if to.saturating_sub(h.offset()) > MAX_HASH_CATCHUP {
            *slot = None;
            return;
        }
        if h.feed_to(path, to).is_err() {
            *slot = None;
            return;
        }
        if total > 0 && h.offset() == total {
            job.content_id = Some(h.finish());
            map.remove(&job.id);
        }
    }

    async fn ensure_content_id(&self, job: &mut UploadJob) -> CoreResult<()> {
        self.hashers().remove(&job.id);
        if job.content_id.is_none() && job.fingerprint.is_some() {
            let path = PathBuf::from(&job.path);
            job.content_id = background(move || identity::content_id_of_file(&path).ok())
                .await
                .flatten();
        }
        if let (Some(fp), Some(cid)) = (&job.fingerprint, &job.content_id) {
            self.with_store(|s| s.record_fingerprint(self.profile, fp, cid))?;
        }
        Ok(())
    }

    /// Links the job to an existing video when the file's content id is already known.
    /// The full hash is only computed for a fingerprint match, or when the channel has ids
    /// no local fingerprint points to (e.g. after a reinstall).
    async fn link_duplicate(&self, job: &mut UploadJob, size: u64) -> CoreResult<bool> {
        if job.fingerprint.is_none() && Path::new(&job.path).is_file() {
            let path = PathBuf::from(&job.path);
            job.fingerprint = background(move || identity::fingerprint(&path).ok())
                .await
                .flatten();
        }
        let Some(fp) = job.fingerprint.clone() else {
            return Ok(false);
        };
        if job.content_id.is_none() {
            let need_full = self.with_store(|s| {
                let known = s
                    .content_ids_for_fingerprint(self.profile, &fp)?
                    .into_iter()
                    .any(|c| {
                        s.video_for_content_id(self.profile, &c, Some(job.id))
                            .ok()
                            .flatten()
                            .is_some()
                    });
                Ok(known || s.has_unfingerprinted_ids(self.profile)?)
            })?;
            if !need_full {
                return Ok(false);
            }
            let path = PathBuf::from(&job.path);
            job.content_id = background(move || identity::content_id_of_file(&path).ok())
                .await
                .flatten();
        }
        let Some(cid) = job.content_id.clone() else {
            return Ok(false);
        };
        let Some(video) = self.with_store(|s| {
            let v = s.video_for_content_id(self.profile, &cid, Some(job.id))?;
            if v.is_some() {
                s.record_fingerprint(self.profile, &fp, &cid)?;
            }
            Ok(v)
        })?
        else {
            return Ok(false);
        };
        self.event(job.id, "duplicate", &format!("linked to {video}"))?;
        job.video_id = Some(video);
        job.linked = true;
        job.file_size = Some(size);
        job.upload_offset = size;
        job.delete_local_after = false;
        job.state = UploadState::Verified;
        job.verified_at = Some(self.clock.now());
        Ok(true)
    }

    pub fn unblock(&self, state: UploadState) -> CoreResult<usize> {
        if state == UploadState::BlockedLimit {
            self.limiter.clear_daily_block();
            self.persist_limits()?;
        }
        let jobs = self.with_store(|s| s.list_jobs(self.profile, Some(state)))?;
        for mut j in jobs.iter().cloned() {
            j.state = j.resume_state.take().unwrap_or(UploadState::Queued);
            j.next_attempt_at = 0;
            j.attempts = 0;
            j.error = None;
            self.save(&mut j)?;
            self.event(j.id, "state", j.state.as_str())?;
        }
        Ok(jobs.len())
    }

    pub fn retry(&self, id: JobId) -> CoreResult<()> {
        let mut j = self.with_store(|s| s.get_job(id))?;
        if !matches!(
            j.state,
            UploadState::Failed | UploadState::BlockedAuth | UploadState::BlockedLimit
        ) {
            return Err(CoreError::Invalid(format!(
                "job {id} is not failed or blocked"
            )));
        }
        if j.state == UploadState::BlockedLimit {
            self.limiter.clear_daily_block();
            self.persist_limits()?;
        }
        j.state = match j.resume_state.take() {
            Some(s) if !s.is_terminal() && !s.is_blocked() => s,
            _ => UploadState::Queued,
        };
        j.attempts = 0;
        j.next_attempt_at = 0;
        j.error = None;
        self.save(&mut j)?;
        self.event(id, "state", j.state.as_str())
    }

    pub fn cancel(&self, id: JobId) -> CoreResult<()> {
        let mut j = self.with_store(|s| s.get_job(id))?;
        if j.is_finished() {
            return Err(CoreError::Invalid(format!("job {id} already finished")));
        }
        if j.video_id.is_some() {
            return Err(CoreError::Invalid(format!(
                "job {id} already created a video"
            )));
        }
        j.state = UploadState::Cancelled;
        self.save(&mut j)?;
        self.event(id, "state", j.state.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::{MockDriver, MockFailure, MockOp};
    use crate::models::{NewUploadJob, Visibility};
    use crate::rate_limit::SECS_PER_DAY;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicI64, Ordering};

    #[derive(Default)]
    struct TestClock(AtomicI64);
    impl Clock for TestClock {
        fn now(&self) -> Timestamp {
            self.0.load(Ordering::SeqCst)
        }
    }
    impl TestClock {
        fn advance(&self, s: i64) {
            self.0.fetch_add(s, Ordering::SeqCst);
        }
    }

    #[derive(Default)]
    struct MemFs(Mutex<HashMap<String, u64>>, Mutex<Vec<String>>);
    impl MemFs {
        fn with(files: &[(&str, u64)]) -> Self {
            Self(
                Mutex::new(files.iter().map(|(p, s)| (p.to_string(), *s)).collect()),
                Mutex::default(),
            )
        }
        fn exists(&self, p: &str) -> bool {
            self.0.lock().unwrap().contains_key(p)
        }
    }
    impl LocalFs for MemFs {
        fn file_size(&self, path: &str) -> CoreResult<u64> {
            self.0
                .lock()
                .unwrap()
                .get(path)
                .copied()
                .ok_or_else(|| CoreError::NotFound(path.into()))
        }
        fn delete(&self, path: &str) -> CoreResult<()> {
            self.0
                .lock()
                .unwrap()
                .remove(path)
                .map(|_| ())
                .ok_or_else(|| CoreError::Io(path.into()))
        }
        fn trash(&self, path: &str) -> CoreResult<()> {
            self.delete(path)?;
            self.1.lock().unwrap().push(path.into());
            Ok(())
        }
    }

    struct Env {
        store: Arc<Mutex<Store>>,
        driver: Arc<MockDriver>,
        fs: Arc<MemFs>,
        clock: Arc<TestClock>,
        profile: ProfileId,
    }

    impl Env {
        fn new(driver: MockDriver, files: &[(&str, u64)]) -> Self {
            let store = Store::open_in_memory().unwrap();
            let profile = store.create_profile("main", None).unwrap().id;
            Self {
                store: Arc::new(Mutex::new(store)),
                driver: Arc::new(driver),
                fs: Arc::new(MemFs::with(files)),
                clock: Arc::new(TestClock::default()),
                profile,
            }
        }

        fn queue(&self, config: QueueConfig) -> UploadQueue {
            UploadQueue::new(
                self.profile,
                self.store.clone(),
                self.driver.clone(),
                self.fs.clone(),
                self.clock.clone(),
                config,
            )
        }

        fn add(&self, path: &str, delete: bool) -> JobId {
            self.store
                .lock()
                .unwrap()
                .create_job(&NewUploadJob {
                    profile_id: self.profile,
                    path: path.into(),
                    title: format!("t {path}"),
                    description: "d".into(),
                    visibility: Visibility::Unlisted,
                    made_for_kids: false,
                    folder_id: None,
                    delete_local_after: delete,
                    local_duration_secs: None,
                })
                .unwrap()
                .id
        }

        fn job(&self, id: JobId) -> UploadJob {
            self.store.lock().unwrap().get_job(id).unwrap()
        }
    }

    fn cfg() -> QueueConfig {
        QueueConfig {
            deletion: DeletionPolicy {
                grace_period_secs: 0,
                ..Default::default()
            },
            rate_limits: RateLimits::unlimited(),
            breaker_threshold: 0,
            ..Default::default()
        }
    }

    #[test]
    fn breaker_pauses_queue_after_consecutive_failures_and_resumes() {
        let env = Env::new(MockDriver::default(), &[("a", 4), ("b", 4), ("c", 4)]);
        let q = env.queue(QueueConfig {
            breaker_threshold: 3,
            max_attempts: 10,
            ..cfg()
        });
        let a = env.add("a", false);
        for _ in 0..3 {
            env.driver.fail_next(MockOp::Start, MockFailure::Transient);
        }
        block(q.tick()).unwrap();
        assert!(!q.is_paused());
        env.clock.advance(10_000);
        block(q.tick()).unwrap();
        env.clock.advance(10_000);
        block(q.tick()).unwrap();
        let st = q.breaker_status();
        assert!(st.paused);
        assert!(st.reason.unwrap().contains("3 consecutive"));
        assert_eq!(q.next_wakeup().unwrap(), None);
        env.clock.advance(10_000);
        assert_eq!(block(q.tick()).unwrap(), 0);
        assert_eq!(env.job(a).state, UploadState::Queued);

        let reopened = env.queue(QueueConfig {
            breaker_threshold: 3,
            ..cfg()
        });
        assert!(reopened.is_paused());
        reopened.resume().unwrap();
        assert!(!reopened.is_paused());
        block(reopened.tick()).unwrap();
        assert_eq!(env.job(a).state, UploadState::Verified);
    }

    #[test]
    fn breaker_counter_resets_on_success() {
        let env = Env::new(MockDriver::default(), &[("a", 4), ("b", 4)]);
        let q = env.queue(QueueConfig {
            breaker_threshold: 2,
            max_concurrent: 1,
            ..cfg()
        });
        let a = env.add("a", false);
        env.driver.fail_next(MockOp::Start, MockFailure::Transient);
        block(q.tick()).unwrap();
        assert_eq!(q.breaker_status().consecutive_failures, 1);
        env.clock.advance(10_000);
        block(q.tick()).unwrap();
        assert_eq!(env.job(a).state, UploadState::Verified);
        assert_eq!(q.breaker_status().consecutive_failures, 0);
        assert!(!q.is_paused());
    }

    #[test]
    fn daily_usage_and_block_survive_restart() {
        let env = Env::new(MockDriver::default(), &[("a", 4), ("b", 4)]);
        let mut limits = RateLimits::unlimited();
        limits.daily_uploads = Some(1);
        let conf = QueueConfig {
            rate_limits: limits,
            ..cfg()
        };
        let q = env.queue(conf.clone());
        env.add("a", false);
        let b = env.add("b", false);
        block(q.tick()).unwrap();
        drop(q);
        let q2 = env.queue(conf.clone());
        q2.restore_limits().unwrap();
        assert_eq!(q2.limiter().daily_status(env.clock.now()).used, 1);
        block(q2.tick()).unwrap();
        assert_eq!(env.job(b).state, UploadState::Queued);
        assert!(env.job(b).next_attempt_at >= SECS_PER_DAY);

        env.driver.fail_next(MockOp::Start, MockFailure::Limit);
        env.clock.advance(SECS_PER_DAY);
        block(q2.tick()).unwrap();
        assert_eq!(env.job(b).state, UploadState::BlockedLimit);
        let q3 = env.queue(conf);
        q3.restore_limits().unwrap();
        assert_eq!(
            q3.limiter().is_daily_blocked(env.clock.now()),
            Some(2 * SECS_PER_DAY)
        );
    }

    #[test]
    fn upload_start_bucket_spaces_out_uploads() {
        use crate::rate_limit::BucketSpec;
        let env = Env::new(MockDriver::default(), &[("a", 4), ("b", 4)]);
        let limits =
            RateLimits::unlimited().with(ActionClass::UploadStart, BucketSpec::new(1, 120));
        let q = env.queue(QueueConfig {
            rate_limits: limits,
            ..cfg()
        });
        let a = env.add("a", false);
        let b = env.add("b", false);
        block(q.tick()).unwrap();
        assert_eq!(env.job(a).state, UploadState::Verified);
        let jb = env.job(b);
        assert_eq!(
            (jb.state, jb.next_attempt_at, jb.attempts),
            (UploadState::Queued, 120, 0)
        );
        assert_eq!(env.driver.calls(MockOp::Start), 1);
        assert_eq!(q.next_wakeup().unwrap(), Some(120));
        env.clock.advance(119);
        assert_eq!(block(q.tick()).unwrap(), 0);
        env.clock.advance(1);
        block(q.tick()).unwrap();
        assert_eq!(env.job(b).state, UploadState::Verified);
    }

    #[test]
    fn read_bucket_delays_processing_polls() {
        use crate::rate_limit::BucketSpec;
        let env = Env::new(MockDriver::default().with_polls(3), &[("a", 4)]);
        let limits = RateLimits::unlimited().with(ActionClass::Read, BucketSpec::new(1, 100));
        let q = env.queue(QueueConfig {
            poll_interval_secs: 10,
            rate_limits: limits,
            ..cfg()
        });
        let a = env.add("a", false);
        block(q.tick()).unwrap();
        assert_eq!(env.job(a).next_attempt_at, 10);
        env.clock.advance(10);
        block(q.tick()).unwrap();
        assert_eq!(env.job(a).next_attempt_at, 100);
        assert_eq!(env.job(a).state, UploadState::Processing);
    }

    #[test]
    fn local_daily_cap_waits_until_next_day() {
        use crate::rate_limit::SECS_PER_DAY;
        let env = Env::new(MockDriver::default(), &[("a", 4), ("b", 4)]);
        let mut limits = RateLimits::unlimited();
        limits.daily_uploads = Some(1);
        let q = env.queue(QueueConfig {
            rate_limits: limits,
            ..cfg()
        });
        let a = env.add("a", false);
        let b = env.add("b", false);
        block(q.tick()).unwrap();
        assert_eq!(env.job(a).state, UploadState::Verified);
        assert_eq!(env.job(b).next_attempt_at, SECS_PER_DAY);
        assert_eq!(q.limiter().daily_status(0).used, 1);
        env.clock.advance(SECS_PER_DAY);
        block(q.tick()).unwrap();
        assert_eq!(env.job(b).state, UploadState::Verified);
    }

    #[test]
    fn reported_limit_blocks_all_uploads_and_auto_releases_next_day() {
        use crate::rate_limit::SECS_PER_DAY;
        let env = Env::new(MockDriver::default(), &[("a", 4), ("b", 4)]);
        let q = env.queue(QueueConfig {
            max_concurrent: 1,
            ..cfg()
        });
        let a = env.add("a", false);
        let b = env.add("b", false);
        env.driver.fail_next(MockOp::Start, MockFailure::Limit);
        block(q.tick()).unwrap();
        let ja = env.job(a);
        assert_eq!(
            (ja.state, ja.next_attempt_at),
            (UploadState::BlockedLimit, SECS_PER_DAY)
        );
        block(q.tick()).unwrap();
        assert_eq!(env.job(b).state, UploadState::Queued);
        assert_eq!(env.job(b).next_attempt_at, SECS_PER_DAY);
        assert_eq!(env.driver.calls(MockOp::Start), 1);
        assert_eq!(q.next_wakeup().unwrap(), Some(SECS_PER_DAY));
        env.clock.advance(SECS_PER_DAY);
        block(q.tick()).unwrap();
        block(q.tick()).unwrap();
        assert_eq!(env.job(a).state, UploadState::Verified);
        assert_eq!(env.job(b).state, UploadState::Verified);
    }

    fn block<F: std::future::Future>(f: F) -> F::Output {
        futures::executor::block_on(f)
    }

    #[test]
    fn processing_start_drives_hd_wait_and_duration_mismatch_fails() {
        let env = Env::new(MockDriver::default().with_polls(1), &[("a.mp4", 10)]);
        let q = env.queue(cfg());
        let id = env.add("a.mp4", false);
        let mut j = env.job(id);
        j.local_duration_secs = Some(30.0);
        env.store.lock().unwrap().update_job(&j).unwrap();

        env.clock.advance(500);
        block(q.tick()).unwrap();
        let j = env.job(id);
        assert_eq!(j.state, UploadState::Processing);
        assert_eq!(j.processing_started_at, Some(env.clock.now()));
        env.clock.advance(7);
        let ctx = q.local_context(&j);
        assert_eq!(ctx.waited_secs, 7);
        assert_eq!(ctx.local_duration_secs, Some(30.0));

        env.clock.advance(q.config().poll_interval_secs);
        block(q.tick()).unwrap();
        let j = env.job(id);
        assert!(j.error.unwrap_or_default().contains("duration mismatch"));
        assert_ne!(j.state, UploadState::Verified);
    }

    #[test]
    fn full_lifecycle_deletes_local_after_verification() {
        let env = Env::new(MockDriver::default().with_polls(2), &[("a.mp4", 10)]);
        let q = env.queue(cfg());
        let id = env.add("a.mp4", true);

        block(q.tick()).unwrap();
        let j = env.job(id);
        assert_eq!(j.state, UploadState::Processing);
        assert_eq!(j.upload_offset, 10);
        assert_eq!(j.progress(), 1.0);
        assert!(env.fs.exists("a.mp4"));
        let vid = j.video_id.clone().unwrap();
        assert_eq!(
            env.driver.metadata_of(&vid).unwrap().visibility,
            Visibility::Unlisted
        );

        assert_eq!(block(q.tick()).unwrap(), 0);
        for _ in 0..2 {
            env.clock.advance(q.config().poll_interval_secs);
            block(q.tick()).unwrap();
        }
        let j = env.job(id);
        assert_eq!(j.state, UploadState::LocalDeleted);
        assert!(j.local_deleted && j.is_finished());
        assert!(!env.fs.exists("a.mp4"));

        let events: Vec<_> = env
            .store
            .lock()
            .unwrap()
            .list_job_events(id)
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == "state")
            .map(|e| e.message)
            .collect();
        assert_eq!(
            events,
            [
                "uploading",
                "created",
                "metadata_set",
                "processing",
                "verified",
                "local_deleted"
            ]
        );
    }

    #[test]
    fn keeps_local_file_when_not_requested() {
        let env = Env::new(MockDriver::default(), &[("a.mp4", 5)]);
        let q = env.queue(cfg());
        let id = env.add("a.mp4", false);
        block(q.tick()).unwrap();
        let j = env.job(id);
        assert_eq!(j.state, UploadState::Verified);
        assert!(j.is_finished());
        assert!(env.fs.exists("a.mp4"));
    }

    #[test]
    fn processing_failure_never_deletes_local() {
        let env = Env::new(MockDriver::default().with_polls(1), &[("a.mp4", 5)]);
        let q = env.queue(cfg());
        let id = env.add("a.mp4", true);
        block(q.tick()).unwrap();
        env.driver.set_final_status(
            env.job(id).video_id.as_deref().unwrap(),
            "VIDEO_STATUS_REJECTED",
        );
        env.clock.advance(60);
        block(q.tick()).unwrap();
        assert_eq!(env.job(id).state, UploadState::Failed);
        assert!(env.fs.exists("a.mp4"));
    }

    #[test]
    fn concurrency_limit_is_respected() {
        let env = Env::new(
            MockDriver::default().with_polls(5),
            &[("a", 4), ("b", 4), ("c", 4)],
        );
        let q = env.queue(QueueConfig {
            max_concurrent: 2,
            ..cfg()
        });
        let ids = [
            env.add("a", false),
            env.add("b", false),
            env.add("c", false),
        ];
        assert_eq!(q.runnable_jobs().unwrap().len(), 2);
        assert_eq!(block(q.tick()).unwrap(), 2);
        assert_eq!(env.job(ids[0]).state, UploadState::Processing);
        assert_eq!(env.job(ids[1]).state, UploadState::Processing);
        assert_eq!(env.job(ids[2]).state, UploadState::Queued);
        assert_eq!(block(q.tick()).unwrap(), 1);
        assert_eq!(env.job(ids[2]).state, UploadState::Processing);
    }

    #[test]
    fn transient_errors_back_off_then_fail() {
        let env = Env::new(MockDriver::default(), &[("a", 4)]);
        let cfg = QueueConfig {
            max_attempts: 3,
            backoff_base_secs: 10,
            ..cfg()
        };
        let q = env.queue(cfg.clone());
        let id = env.add("a", false);
        for _ in 0..3 {
            env.driver.fail_next(MockOp::Start, MockFailure::Transient);
        }
        block(q.tick()).unwrap();
        let j = env.job(id);
        assert_eq!(
            (j.state, j.attempts, j.next_attempt_at),
            (UploadState::Queued, 1, 10)
        );
        assert_eq!(block(q.tick()).unwrap(), 0);
        env.clock.advance(10);
        block(q.tick()).unwrap();
        assert_eq!(env.job(id).next_attempt_at, 30);
        env.clock.advance(20);
        block(q.tick()).unwrap();
        let j = env.job(id);
        assert_eq!(j.state, UploadState::Failed);
        assert!(j.error.is_some());

        q.retry(id).unwrap();
        block(q.tick()).unwrap();
        assert_eq!(env.job(id).state, UploadState::Verified);
        assert_eq!(cfg.backoff(30), cfg.backoff_max_secs);
    }

    #[test]
    fn transient_chunk_error_resets_after_progress() {
        let env = Env::new(MockDriver::default(), &[("a", 12)]);
        let q = env.queue(cfg());
        let id = env.add("a", false);
        env.driver.fail_next(MockOp::Chunk, MockFailure::Transient);
        block(q.tick()).unwrap();
        assert_eq!(env.job(id).attempts, 1);
        env.clock.advance(1000);
        block(q.tick()).unwrap();
        let j = env.job(id);
        assert_eq!((j.state, j.attempts), (UploadState::Verified, 0));
    }

    #[test]
    fn auth_and_limit_block_until_unblocked() {
        let env = Env::new(MockDriver::default(), &[("a", 8), ("b", 8)]);
        let q = env.queue(cfg());
        let a = env.add("a", false);
        let b = env.add("b", false);
        env.driver.fail_next(MockOp::Metadata, MockFailure::Auth);
        env.driver.fail_next(MockOp::Start, MockFailure::Limit);
        block(q.tick()).unwrap();
        assert_eq!(env.job(a).state, UploadState::BlockedAuth);
        assert_eq!(env.job(a).resume_state, Some(UploadState::Created));
        assert_eq!(env.job(b).state, UploadState::BlockedLimit);
        assert_eq!(block(q.tick()).unwrap(), 0);

        assert_eq!(q.unblock(UploadState::BlockedAuth).unwrap(), 1);
        block(q.tick()).unwrap();
        assert_eq!(env.job(a).state, UploadState::Verified);
        assert_eq!(env.driver.calls(MockOp::Start), 2);
        assert_eq!(env.job(b).state, UploadState::BlockedLimit);

        q.retry(b).unwrap();
        block(q.tick()).unwrap();
        assert_eq!(env.job(b).state, UploadState::Verified);
    }

    #[test]
    fn missing_file_fails_without_upload() {
        let env = Env::new(MockDriver::default(), &[]);
        let q = env.queue(cfg());
        let id = env.add("gone.mp4", true);
        block(q.tick()).unwrap();
        assert_eq!(env.job(id).state, UploadState::Failed);
        assert_eq!(env.driver.session_count(), 0);
    }

    #[test]
    fn cancel_only_before_video_exists() {
        let env = Env::new(MockDriver::default(), &[("a", 4), ("b", 4)]);
        let q = env.queue(cfg());
        let a = env.add("a", false);
        let b = env.add("b", false);
        q.cancel(a).unwrap();
        block(q.tick()).unwrap();
        assert_eq!(env.job(a).state, UploadState::Cancelled);
        assert!(q.cancel(b).is_err());
    }

    #[test]
    fn crash_mid_upload_resumes_from_server_offset() {
        let env = Env::new(MockDriver::default().with_chunk_size(4), &[("a", 20)]);
        let id = env.add("a", true);
        {
            let q = env.queue(cfg());
            env.driver.fail_next(MockOp::Chunk, MockFailure::Transient);
            block(q.tick()).unwrap();
        }
        let j = env.job(id);
        assert_eq!(j.state, UploadState::Uploading);
        let session = j.upload_session.clone().unwrap();
        env.driver.advance_session(&session, 8);

        let q = env.queue(cfg());
        env.clock.advance(3600);
        block(q.tick()).unwrap();
        let j = env.job(id);
        assert_eq!(j.state, UploadState::LocalDeleted);
        assert_eq!(env.driver.session_count(), 1);
        assert_eq!(env.driver.calls(MockOp::Chunk), 1 + 3);
    }

    #[test]
    fn crash_after_upload_completed_recovers_video_id() {
        let env = Env::new(MockDriver::default(), &[("a", 8)]);
        let id = env.add("a", false);
        {
            let q = env.queue(cfg());
            env.driver.fail_next(MockOp::Chunk, MockFailure::Transient);
            block(q.tick()).unwrap();
        }
        let session = env.job(id).upload_session.unwrap();
        env.driver.advance_session(&session, 8);

        let q = env.queue(cfg());
        env.clock.advance(3600);
        block(q.tick()).unwrap();
        let j = env.job(id);
        assert_eq!(j.state, UploadState::Verified);
        assert!(j.video_id.is_some());
        assert_eq!(env.driver.calls(MockOp::Chunk), 1);
    }

    #[test]
    fn expired_session_restarts_upload() {
        let env = Env::new(MockDriver::default(), &[("a", 8)]);
        let id = env.add("a", false);
        let q = env.queue(cfg());
        env.driver.fail_next(MockOp::Chunk, MockFailure::Transient);
        block(q.tick()).unwrap();
        env.driver
            .expire_session(&env.job(id).upload_session.unwrap());
        env.clock.advance(3600);
        block(q.tick()).unwrap();
        assert_eq!(env.job(id).state, UploadState::Verified);
        assert_eq!(env.driver.calls(MockOp::Start), 2);
    }

    #[test]
    fn crash_before_local_delete_deletes_on_resume() {
        let env = Env::new(MockDriver::default(), &[("a", 4)]);
        let id = env.add("a", true);
        {
            let mut j = env.job(id);
            j.state = UploadState::Verified;
            j.video_id = Some("vidX".into());
            j.file_size = Some(4);
            env.store.lock().unwrap().update_job(&j).unwrap();
        }
        env.driver.seed_processed("vidX");
        let q = env.queue(cfg());
        block(q.tick()).unwrap();
        assert_eq!(env.job(id).state, UploadState::LocalDeleted);
        assert!(!env.fs.exists("a"));
    }

    #[test]
    fn persisted_store_survives_reopen() {
        let path = std::env::temp_dir().join(format!("driveyt-queue-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let driver = Arc::new(MockDriver::default().with_polls(1));
        let fs = Arc::new(MemFs::with(&[("a", 6)]));
        let clock = Arc::new(TestClock::default());
        let (profile, id) = {
            let s = Store::open(&path).unwrap();
            let p = s.create_profile("p", None).unwrap().id;
            let j = s
                .create_job(&NewUploadJob {
                    profile_id: p,
                    path: "a".into(),
                    title: "t".into(),
                    description: String::new(),
                    visibility: Visibility::Private,
                    made_for_kids: false,
                    folder_id: None,
                    delete_local_after: true,
                    local_duration_secs: None,
                })
                .unwrap();
            let q = UploadQueue::new(
                p,
                Arc::new(Mutex::new(s)),
                driver.clone(),
                fs.clone(),
                clock.clone(),
                cfg(),
            );
            block(q.tick()).unwrap();
            (p, j.id)
        };
        let store = Arc::new(Mutex::new(Store::open(&path).unwrap()));
        assert_eq!(
            store.lock().unwrap().get_job(id).unwrap().state,
            UploadState::Processing
        );
        let q = UploadQueue::new(
            profile,
            store.clone(),
            driver,
            fs.clone(),
            clock.clone(),
            cfg(),
        );
        assert_eq!(q.next_wakeup().unwrap(), Some(30));
        clock.advance(30);
        block(q.tick()).unwrap();
        assert_eq!(
            store.lock().unwrap().get_job(id).unwrap().state,
            UploadState::LocalDeleted
        );
        assert!(!fs.exists("a"));
        drop(q);
        drop(store);
        let _ = std::fs::remove_file(&path);
    }

    fn verified_job(env: &Env, path: &str, size: u64) -> JobId {
        let id = env.add(path, true);
        let mut j = env.job(id);
        j.state = UploadState::Verified;
        j.video_id = Some(format!("vid-{path}"));
        j.file_size = Some(size);
        env.store.lock().unwrap().update_job(&j).unwrap();
        env.driver.seed_processed(&format!("vid-{path}"));
        id
    }

    fn events(env: &Env, id: JobId, kind: &str) -> Vec<String> {
        env.store
            .lock()
            .unwrap()
            .list_job_events(id)
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == kind)
            .map(|e| e.message)
            .collect()
    }

    #[test]
    fn update_config_applies_live() {
        let env = Env::new(
            MockDriver::default(),
            &[("a", 4), ("b", 4), ("c", 4), ("big", 40)],
        );
        let q = env.queue(QueueConfig {
            max_concurrent: 1,
            deletion: DeletionPolicy {
                grace_period_secs: 100,
                ..Default::default()
            },
            ..cfg()
        });
        let id = verified_job(&env, "a", 4);
        env.add("b", false);
        env.add("c", false);
        assert_eq!(q.runnable_jobs().unwrap().len(), 1);
        let mut c = q.config();
        c.max_concurrent = 3;
        q.update_config(c);
        assert_eq!(q.runnable_jobs().unwrap().len(), 3);

        block(q.tick()).unwrap();
        assert_eq!(env.job(id).state, UploadState::Verified);
        let mut c = q.config();
        c.deletion.grace_period_secs = 0;
        c.deletion.use_recycle_bin = false;
        c.chunk_size = Some(40);
        q.update_config(c);
        assert_eq!(
            env.driver
                .chunk_size
                .load(std::sync::atomic::Ordering::Relaxed),
            40
        );
        env.clock.advance(100);
        block(q.tick()).unwrap();
        assert_eq!(env.job(id).state, UploadState::LocalDeleted);
        assert!(env.fs.1.lock().unwrap().is_empty());
        assert_eq!(
            events(&env, id, "local_deleted"),
            vec!["permanent".to_string()]
        );

        let big = env.add("big", false);
        block(q.tick()).unwrap();
        let j = env.job(big);
        assert!(j.video_id.is_some(), "uploaded in one chunk: {j:?}");
    }

    #[test]
    fn grace_period_delays_deletion_and_uses_recycle_bin() {
        let env = Env::new(MockDriver::default(), &[("a", 4)]);
        let id = env.add("a", true);
        let config = QueueConfig {
            deletion: DeletionPolicy {
                grace_period_secs: 100,
                ..Default::default()
            },
            ..cfg()
        };
        let q = env.queue(config);
        block(q.tick()).unwrap();
        let j = env.job(id);
        assert_eq!(j.state, UploadState::Verified);
        assert_eq!(j.verified_at, Some(0));
        assert_eq!(j.next_attempt_at, 100);
        assert!(env.fs.exists("a"));
        env.clock.advance(99);
        assert_eq!(block(q.tick()).unwrap(), 0);
        env.clock.advance(1);
        block(q.tick()).unwrap();
        assert_eq!(env.job(id).state, UploadState::LocalDeleted);
        assert_eq!(*env.fs.1.lock().unwrap(), vec!["a".to_string()]);
        assert_eq!(
            events(&env, id, "local_deleted"),
            vec!["recycle_bin".to_string()]
        );
    }

    #[test]
    fn permanent_delete_when_recycle_bin_disabled() {
        let env = Env::new(MockDriver::default(), &[("a", 4)]);
        let id = verified_job(&env, "a", 4);
        let config = QueueConfig {
            deletion: DeletionPolicy {
                grace_period_secs: 0,
                use_recycle_bin: false,
                ..Default::default()
            },
            ..cfg()
        };
        block(env.queue(config).tick()).unwrap();
        assert_eq!(env.job(id).state, UploadState::LocalDeleted);
        assert!(env.fs.1.lock().unwrap().is_empty());
        assert!(!env.fs.exists("a"));
    }

    #[test]
    fn folder_opt_in_enables_deletion() {
        let env = Env::new(MockDriver::default(), &[("a", 4), ("b", 4)]);
        let (parent, plain) = {
            let s = env.store.lock().unwrap();
            let parent = s.create_folder(env.profile, None, "Backup").unwrap();
            let child = s
                .create_folder(env.profile, Some(parent.id), "2026")
                .unwrap();
            s.set_folder_auto_delete(parent.id, Some(true)).unwrap();
            let plain = s.create_folder(env.profile, None, "Keep").unwrap();
            (child.id, plain.id)
        };
        let a = env.add("a", false);
        let b = env.add("b", false);
        for (id, folder) in [(a, parent), (b, plain)] {
            let mut j = env.job(id);
            j.folder_id = Some(folder);
            env.store.lock().unwrap().update_job(&j).unwrap();
        }
        block(env.queue(cfg()).tick()).unwrap();
        assert_eq!(env.job(a).state, UploadState::LocalDeleted);
        assert_eq!(events(&env, a, "auto_delete").len(), 1);
        assert_eq!(env.job(b).state, UploadState::Verified);
        assert!(env.fs.exists("b"));
    }

    #[test]
    fn video_removed_from_channel_keeps_local() {
        let env = Env::new(MockDriver::default(), &[("a", 4)]);
        let id = verified_job(&env, "a", 4);
        env.driver.remove_video("vid-a");
        block(env.queue(cfg()).tick()).unwrap();
        let j = env.job(id);
        assert_eq!(j.state, UploadState::Verified);
        assert!(!j.delete_local_after && j.is_finished());
        assert!(env.fs.exists("a"));
        assert_eq!(events(&env, id, "delete_skipped").len(), 1);
    }

    #[test]
    fn changed_local_file_is_kept() {
        let env = Env::new(MockDriver::default(), &[("a", 5)]);
        let id = verified_job(&env, "a", 4);
        block(env.queue(cfg()).tick()).unwrap();
        assert_eq!(env.job(id).state, UploadState::Verified);
        assert!(env.fs.exists("a"));
    }

    #[test]
    fn failed_status_on_recheck_keeps_local() {
        let env = Env::new(MockDriver::default(), &[("a", 4)]);
        let id = verified_job(&env, "a", 4);
        env.driver
            .set_final_status("vid-a", "VIDEO_STATUS_REJECTED");
        block(env.queue(cfg()).tick()).unwrap();
        assert!(env.fs.exists("a"));
        assert!(!env.job(id).delete_local_after);
    }
}
