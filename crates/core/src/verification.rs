use crate::driver::ProcessingInfo;

pub const STATUS_PROCESSED: &str = "VIDEO_STATUS_PROCESSED";
pub const DRAFT_DRAFT: &str = "DRAFT_STATUS_DRAFT";
pub const RESOLUTION_DONE: &str = "RESOLUTION_STATUS_DONE";
pub const RESOLUTION_UNKNOWN: &str = "RESOLUTION_STATUS_UNKNOWN";
pub const CHECKS_COMPLETED: &str = "UPLOAD_CHECKS_DATA_SUMMARY_STATUS_COMPLETED";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Pending(String),
    Verified,
    Failed(String),
}

impl Verdict {
    pub fn is_verified(&self) -> bool {
        matches!(self, Self::Verified)
    }
}

/// Rules from docs/studio/upload-completion-signals.md, section 5.
#[derive(Debug, Clone, PartialEq)]
pub struct VerificationRules {
    pub allow_drafts: bool,
    pub require_checks: bool,
    pub wait_for_hd: bool,
    /// After this many seconds a still-pending HD transcode no longer blocks verification.
    pub hd_wait_max_secs: i64,
    pub duration_tolerance_secs: f64,
}

impl Default for VerificationRules {
    fn default() -> Self {
        Self {
            allow_drafts: false,
            require_checks: true,
            wait_for_hd: true,
            hd_wait_max_secs: 6 * 3600,
            duration_tolerance_secs: 1.5,
        }
    }
}

/// Local facts known when evaluating a video.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LocalContext {
    pub local_duration_secs: Option<f64>,
    pub waited_secs: i64,
}

fn resolution_final(s: &str) -> bool {
    s == RESOLUTION_DONE || s == RESOLUTION_UNKNOWN
}

pub fn evaluate(info: &ProcessingInfo, rules: &VerificationRules, ctx: &LocalContext) -> Verdict {
    let pending = |why: &str| Verdict::Pending(why.to_string());
    match info.status.as_str() {
        STATUS_PROCESSED => {}
        "VIDEO_STATUS_FAILED" | "VIDEO_STATUS_REJECTED" | "VIDEO_STATUS_DELETED" => {
            return Verdict::Failed(
                info.failure_reason
                    .clone()
                    .unwrap_or_else(|| info.status.clone()),
            );
        }
        "" => return pending("status unknown"),
        _ => return pending("processing"),
    }
    if info.processing_in_progress {
        return pending("processing in progress");
    }
    if !rules.allow_drafts && info.draft_status.as_deref() == Some(DRAFT_DRAFT) {
        return pending("draft not finished");
    }
    if info.resolution_sd.as_deref() != Some(RESOLUTION_DONE) {
        return pending("SD not ready");
    }
    if rules.wait_for_hd
        && ctx.waited_secs < rules.hd_wait_max_secs
        && info
            .resolution_hd
            .as_deref()
            .is_some_and(|s| !resolution_final(s))
    {
        return pending("HD not ready");
    }
    if rules.require_checks && info.checks_status.as_deref() != Some(CHECKS_COMPLETED) {
        return pending("checks not complete");
    }
    let remote = match info.length_secs {
        Some(l) if l > 0.0 => l,
        _ => return pending("duration not decoded"),
    };
    if let Some(local) = ctx.local_duration_secs
        && (local - remote).abs() > rules.duration_tolerance_secs
    {
        return Verdict::Failed(format!(
            "duration mismatch: local {local:.1}s, remote {remote:.1}s"
        ));
    }
    Verdict::Verified
}

pub fn classify(info: &ProcessingInfo) -> Verdict {
    evaluate(
        info,
        &VerificationRules::default(),
        &LocalContext::default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn done() -> ProcessingInfo {
        ProcessingInfo::processed(12.0)
    }

    fn eval(info: &ProcessingInfo) -> Verdict {
        classify(info)
    }

    #[test]
    fn fully_processed_is_verified() {
        assert_eq!(eval(&done()), Verdict::Verified);
    }

    #[test]
    fn failure_statuses_fail() {
        for s in [
            "VIDEO_STATUS_FAILED",
            "VIDEO_STATUS_REJECTED",
            "VIDEO_STATUS_DELETED",
        ] {
            let i = ProcessingInfo {
                status: s.into(),
                ..done()
            };
            assert!(matches!(eval(&i), Verdict::Failed(_)));
        }
        let i = ProcessingInfo {
            status: "VIDEO_STATUS_REJECTED".into(),
            failure_reason: Some("duplicate".into()),
            ..done()
        };
        assert_eq!(eval(&i), Verdict::Failed("duplicate".into()));
    }

    #[test]
    fn uploaded_or_unknown_is_pending() {
        for s in ["VIDEO_STATUS_UPLOADED", ""] {
            let i = ProcessingInfo {
                status: s.into(),
                ..done()
            };
            assert!(matches!(eval(&i), Verdict::Pending(_)));
        }
    }

    #[test]
    fn progress_object_blocks() {
        let i = ProcessingInfo {
            processing_in_progress: true,
            ..done()
        };
        assert!(matches!(eval(&i), Verdict::Pending(_)));
    }

    #[test]
    fn drafts_depend_on_rule() {
        let i = ProcessingInfo {
            draft_status: Some(DRAFT_DRAFT.into()),
            ..done()
        };
        assert!(matches!(eval(&i), Verdict::Pending(_)));
        let rules = VerificationRules {
            allow_drafts: true,
            ..Default::default()
        };
        assert_eq!(
            evaluate(&i, &rules, &LocalContext::default()),
            Verdict::Verified
        );
    }

    #[test]
    fn sd_must_be_done() {
        for sd in [
            None,
            Some("RESOLUTION_STATUS_IN_PROGRESS"),
            Some(RESOLUTION_UNKNOWN),
        ] {
            let i = ProcessingInfo {
                resolution_sd: sd.map(Into::into),
                ..done()
            };
            assert!(matches!(eval(&i), Verdict::Pending(_)));
        }
    }

    #[test]
    fn hd_waits_until_timeout() {
        let i = ProcessingInfo {
            resolution_hd: Some("RESOLUTION_STATUS_IN_PROGRESS".into()),
            ..done()
        };
        let rules = VerificationRules::default();
        assert!(matches!(
            evaluate(&i, &rules, &LocalContext::default()),
            Verdict::Pending(_)
        ));
        let late = LocalContext {
            waited_secs: rules.hd_wait_max_secs,
            ..Default::default()
        };
        assert_eq!(evaluate(&i, &rules, &late), Verdict::Verified);
        let no_wait = VerificationRules {
            wait_for_hd: false,
            ..Default::default()
        };
        assert_eq!(
            evaluate(&i, &no_wait, &LocalContext::default()),
            Verdict::Verified
        );
        for hd in [None, Some(RESOLUTION_UNKNOWN), Some(RESOLUTION_DONE)] {
            let i = ProcessingInfo {
                resolution_hd: hd.map(Into::into),
                ..done()
            };
            assert_eq!(eval(&i), Verdict::Verified);
        }
    }

    #[test]
    fn checks_required_unless_disabled() {
        let i = ProcessingInfo {
            checks_status: None,
            ..done()
        };
        assert!(matches!(eval(&i), Verdict::Pending(_)));
        let rules = VerificationRules {
            require_checks: false,
            ..Default::default()
        };
        assert_eq!(
            evaluate(&i, &rules, &LocalContext::default()),
            Verdict::Verified
        );
    }

    #[test]
    fn duration_rules() {
        for l in [None, Some(0.0)] {
            let i = ProcessingInfo {
                length_secs: l,
                ..done()
            };
            assert!(matches!(eval(&i), Verdict::Pending(_)));
        }
        let rules = VerificationRules::default();
        let close = LocalContext {
            local_duration_secs: Some(12.8),
            ..Default::default()
        };
        assert_eq!(evaluate(&done(), &rules, &close), Verdict::Verified);
        let far = LocalContext {
            local_duration_secs: Some(20.0),
            ..Default::default()
        };
        assert!(matches!(
            evaluate(&done(), &rules, &far),
            Verdict::Failed(_)
        ));
    }
}
