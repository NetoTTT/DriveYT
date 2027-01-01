use crate::models::{Timestamp, UploadJob};
use crate::verification::Verdict;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletionPolicy {
    /// Seconds to wait after verification before the local file is removed.
    pub grace_period_secs: i64,
    /// Move to the OS recycle bin instead of deleting permanently.
    pub use_recycle_bin: bool,
    /// Skip deletion if the local file size no longer matches the uploaded size.
    pub require_size_match: bool,
}

impl Default for DeletionPolicy {
    fn default() -> Self {
        Self {
            grace_period_secs: 24 * 3600,
            use_recycle_bin: true,
            require_size_match: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeleteDecision {
    Delete,
    WaitUntil(Timestamp),
    /// Re-read the channel later; the fresh read was not conclusive.
    Recheck(String),
    /// Never delete this file; the reason is reported to the user.
    Keep(String),
}

impl DeletionPolicy {
    pub fn due_at(&self, job: &UploadJob) -> Option<Timestamp> {
        job.verified_at
            .map(|v| v.saturating_add(self.grace_period_secs.max(0)))
    }

    /// `fresh` is the verdict of a channel read taken right now, `local_size` the current file size.
    pub fn decide(
        &self,
        job: &UploadJob,
        fresh: Option<&Verdict>,
        local_size: Option<u64>,
        now: Timestamp,
    ) -> DeleteDecision {
        if job.local_deleted {
            return DeleteDecision::Keep("already deleted".into());
        }
        if !job.delete_local_after {
            return DeleteDecision::Keep("local deletion not enabled".into());
        }
        let Some(due) = self.due_at(job) else {
            return DeleteDecision::Keep("upload not verified".into());
        };
        if now < due {
            return DeleteDecision::WaitUntil(due);
        }
        match fresh {
            None => return DeleteDecision::Keep("video missing on channel".into()),
            Some(Verdict::Failed(r)) => {
                return DeleteDecision::Keep(format!("video no longer valid: {r}"));
            }
            Some(Verdict::Pending(r)) => return DeleteDecision::Recheck(r.clone()),
            Some(Verdict::Verified) => {}
        }
        let Some(size) = local_size else {
            return DeleteDecision::Keep("local file missing".into());
        };
        if self.require_size_match && job.file_size != Some(size) {
            return DeleteDecision::Keep(format!(
                "local file changed: {size} bytes, uploaded {:?}",
                job.file_size
            ));
        }
        DeleteDecision::Delete
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{UploadState, Visibility};

    fn job(verified_at: Option<Timestamp>) -> UploadJob {
        UploadJob {
            id: 1,
            profile_id: 1,
            path: "a.mp4".into(),
            title: "a".into(),
            description: String::new(),
            visibility: Visibility::Private,
            made_for_kids: false,
            folder_id: None,
            state: UploadState::Verified,
            video_id: Some("v".into()),
            delete_local_after: true,
            local_deleted: false,
            attempts: 0,
            error: None,
            file_size: Some(100),
            upload_offset: 100,
            upload_session: None,
            next_attempt_at: 0,
            resume_state: None,
            verified_at,
            local_duration_secs: None,
            processing_started_at: None,
            created_at: 0,
            updated_at: 0,
            fingerprint: None,
            content_id: None,
            linked: false,
        }
    }

    fn policy() -> DeletionPolicy {
        DeletionPolicy {
            grace_period_secs: 60,
            ..Default::default()
        }
    }

    const OK: Option<&Verdict> = Some(&Verdict::Verified);

    #[test]
    fn deletes_only_after_grace() {
        let j = job(Some(1000));
        assert_eq!(
            policy().decide(&j, OK, Some(100), 1059),
            DeleteDecision::WaitUntil(1060)
        );
        assert_eq!(
            policy().decide(&j, OK, Some(100), 1060),
            DeleteDecision::Delete
        );
    }

    #[test]
    fn opt_in_and_verification_required() {
        let mut j = job(Some(0));
        j.delete_local_after = false;
        assert!(matches!(
            policy().decide(&j, OK, Some(100), 999),
            DeleteDecision::Keep(_)
        ));
        assert!(matches!(
            policy().decide(&job(None), OK, Some(100), 999),
            DeleteDecision::Keep(_)
        ));
        let mut j = job(Some(0));
        j.local_deleted = true;
        assert!(matches!(
            policy().decide(&j, OK, Some(100), 999),
            DeleteDecision::Keep(_)
        ));
    }

    #[test]
    fn fresh_read_must_still_verify() {
        let j = job(Some(0));
        assert!(matches!(
            policy().decide(&j, None, Some(100), 999),
            DeleteDecision::Keep(_)
        ));
        let failed = Verdict::Failed("x".into());
        assert!(matches!(
            policy().decide(&j, Some(&failed), Some(100), 999),
            DeleteDecision::Keep(_)
        ));
        let pending = Verdict::Pending("x".into());
        assert!(matches!(
            policy().decide(&j, Some(&pending), Some(100), 999),
            DeleteDecision::Recheck(_)
        ));
    }

    #[test]
    fn local_file_must_be_unchanged() {
        let j = job(Some(0));
        assert!(matches!(
            policy().decide(&j, OK, None, 999),
            DeleteDecision::Keep(_)
        ));
        assert!(matches!(
            policy().decide(&j, OK, Some(99), 999),
            DeleteDecision::Keep(_)
        ));
        let lax = DeletionPolicy {
            require_size_match: false,
            ..policy()
        };
        assert_eq!(lax.decide(&j, OK, Some(99), 999), DeleteDecision::Delete);
    }

    #[test]
    fn defaults_are_safe() {
        let d = DeletionPolicy::default();
        assert!(d.use_recycle_bin && d.require_size_match && d.grace_period_secs > 0);
    }
}
