use crate::driver::ProcessingInfo;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Pending,
    Verified,
    Failed(String),
}

/// Only a fully processed, non-draft video is safe to treat as stored on the channel.
pub fn classify(info: &ProcessingInfo) -> Verdict {
    match info.status.as_str() {
        "VIDEO_STATUS_PROCESSED" => match info.draft_status.as_deref() {
            Some("DRAFT_STATUS_DRAFT") => Verdict::Pending,
            _ => Verdict::Verified,
        },
        "VIDEO_STATUS_FAILED" | "VIDEO_STATUS_REJECTED" | "VIDEO_STATUS_DELETED" => {
            Verdict::Failed(info.failure_reason.clone().unwrap_or_else(|| info.status.clone()))
        }
        _ => Verdict::Pending,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(status: &str, draft: Option<&str>) -> ProcessingInfo {
        ProcessingInfo { status: status.into(), draft_status: draft.map(Into::into), failure_reason: None }
    }

    #[test]
    fn classify_statuses() {
        assert_eq!(classify(&info("VIDEO_STATUS_PROCESSED", Some("DRAFT_STATUS_NONE"))), Verdict::Verified);
        assert_eq!(classify(&info("VIDEO_STATUS_PROCESSED", Some("DRAFT_STATUS_DRAFT"))), Verdict::Pending);
        assert_eq!(classify(&info("VIDEO_STATUS_UPLOADED", None)), Verdict::Pending);
        assert!(matches!(classify(&info("VIDEO_STATUS_REJECTED", None)), Verdict::Failed(_)));
        assert_eq!(classify(&info("", None)), Verdict::Pending);
    }
}
