use driveyt_core::{CoreError, CoreResult};
use serde::Deserialize;

pub const STUDIO_HOST: &str = "studio.youtube.com";

/// Result of `window.__driveyt.session()` (ytcfg LOGGED_IN, CHANNEL_ID, DELEGATION_CONTEXT).
#[derive(Debug, Default, Clone, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct SessionInfo {
    pub host: Option<String>,
    pub logged_in: bool,
    pub channel_id: Option<String>,
    pub delegation_channel_id: Option<String>,
    pub role: Option<String>,
}

impl SessionInfo {
    /// Signed-in channel id. `AuthRequired` when the page is not a signed-in Studio page.
    pub fn channel(&self) -> CoreResult<String> {
        if let Some(h) = &self.host
            && h != STUDIO_HOST
        {
            return Err(CoreError::AuthRequired);
        }
        if !self.logged_in {
            return Err(CoreError::AuthRequired);
        }
        let channel = self
            .channel_id
            .clone()
            .filter(|c| !c.is_empty())
            .ok_or(CoreError::AuthRequired)?;
        if let Some(d) = &self.delegation_channel_id
            && d != &channel
        {
            return Err(CoreError::Driver(
                "Studio reports two different channels; reload Studio".into(),
            ));
        }
        Ok(channel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(json: &str) -> SessionInfo {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn maps_session_states() {
        let ok = info(
            r#"{"host":"studio.youtube.com","loggedIn":true,"channelId":"UC1","delegationChannelId":"UC1","role":"CREATOR_CHANNEL_ROLE_TYPE_OWNER"}"#,
        );
        assert_eq!(ok.channel().unwrap(), "UC1");
        assert_eq!(
            info(r#"{"loggedIn":true,"channelId":"UC2"}"#)
                .channel()
                .unwrap(),
            "UC2"
        );
        for signed_out in [
            r#"{"host":"accounts.google.com","loggedIn":true,"channelId":"UC1"}"#,
            r#"{"host":"studio.youtube.com","loggedIn":false,"channelId":"UC1"}"#,
            r#"{"host":"studio.youtube.com","loggedIn":true,"channelId":null}"#,
            r#"{"host":"studio.youtube.com","loggedIn":true,"channelId":""}"#,
        ] {
            assert!(matches!(
                info(signed_out).channel(),
                Err(CoreError::AuthRequired)
            ));
        }
        assert!(matches!(
            info(r#"{"loggedIn":true,"channelId":"UC1","delegationChannelId":"UC9"}"#).channel(),
            Err(CoreError::Driver(_))
        ));
    }
}
