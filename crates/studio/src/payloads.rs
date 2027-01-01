use driveyt_core::driver::{ProcessingInfo, VideoMetadata, VideoPage};
use driveyt_core::identity;
use driveyt_core::models::{Video, Visibility};
use driveyt_core::thumbnails::ThumbnailImage;
use driveyt_core::{CoreError, CoreResult};
use serde::Deserialize;
use serde_json::{Value, json};

pub const LIST_CREATOR_VIDEOS: &str = "creator/list_creator_videos";
pub const GET_CREATOR_VIDEOS: &str = "creator/get_creator_videos";
pub const METADATA_UPDATE: &str = "video_manager/metadata_update";
pub const CREATE_VIDEO: &str = "upload/createvideo";
pub const LIST_CREATOR_PLAYLISTS: &str = "creator/list_creator_playlists";
pub const PLAYLIST_CREATE: &str = "playlist/create";
pub const EDIT_PLAYLIST: &str = "browse/edit_playlist";
pub const VIDEO_DELETE: &str = "video/delete";
pub const LIST_CREATOR_PLAYLIST_VIDEOS: &str = "creator/list_creator_playlist_videos";
/// Unverified against a live call; mirrors playlist/create.
pub const PLAYLIST_DELETE: &str = "playlist/delete";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ListOrder {
    #[default]
    DateDesc,
    DateAsc,
    ViewsDesc,
    ViewsAsc,
}

impl ListOrder {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DateDesc => "VIDEO_ORDER_DISPLAY_TIME_DESC",
            Self::DateAsc => "VIDEO_ORDER_DISPLAY_TIME_ASC",
            Self::ViewsDesc => "VIDEO_ORDER_VIEW_COUNT_DESC",
            Self::ViewsAsc => "VIDEO_ORDER_VIEW_COUNT_ASC",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ListQuery {
    pub page_size: u32,
    pub page_token: Option<String>,
    pub order: ListOrder,
    pub visibility: Vec<Visibility>,
}

pub fn privacy_str(v: Visibility) -> &'static str {
    match v {
        Visibility::Private => "VIDEO_PRIVACY_PRIVATE",
        Visibility::Unlisted => "VIDEO_PRIVACY_UNLISTED",
        Visibility::Public => "VIDEO_PRIVACY_PUBLIC",
    }
}

pub fn parse_privacy(s: &str) -> Visibility {
    match s {
        "VIDEO_PRIVACY_PUBLIC" | "PUBLIC" => Visibility::Public,
        "VIDEO_PRIVACY_UNLISTED" | "UNLISTED" => Visibility::Unlisted,
        _ => Visibility::Private,
    }
}

fn video_mask() -> Value {
    json!({
        "videoId": true,
        "title": true,
        "description": true,
        "tags": { "all": true },
        "privacy": true,
        "channelId": true,
        "timePublishedSeconds": true,
        "timeCreatedSeconds": true,
        "lengthSeconds": true,
        "videoDurationMs": true,
        "status": true,
        "draftStatus": true,
        "thumbnailDetails": { "all": true },
        "metrics": { "all": true },
        "publicMetrics": { "all": true },
        "processingProgress": { "all": true },
        "videoResolutions": { "all": true },
        "videoPrechecks": { "all": true },
        "permissions": { "all": true },
        "statusDetails": { "all": true },
        "uploadErrorMessage": true,
        "processingFailureReason": true
    })
}

fn not_sponsors(privacy: &str) -> Value {
    json!({"and": {"operands": [
        {"privacyIs": {"value": privacy}},
        {"not": {"operand": {"isSponsorsOnly": {}}}},
        {"not": {"operand": {"isSuperfansOnly": {}}}}
    ]}})
}

pub fn list_videos_filter(channel_id: &str, visibility: &[Visibility]) -> Value {
    let mut inner = Vec::new();
    if !visibility.is_empty() {
        let ops: Vec<Value> = visibility
            .iter()
            .map(|v| not_sponsors(privacy_str(*v)))
            .collect();
        inner.push(json!({"or": {"operands": ops}}));
    }
    inner.push(json!({"and": {"operands": [
        {"videoOriginIs": {"value": "VIDEO_ORIGIN_UPLOAD"}},
        {"not": {"operand": {"contentTypeIs": {"value": "CREATOR_CONTENT_TYPE_SHORTS"}}}}
    ]}}));
    for t in ["MOVIE", "EPISODE", "EVENT"] {
        inner.push(json!({"not": {"operand": {"tvfilmTypeIs": {"value": format!("VIDEO_TVFILM_TYPE_{t}")}}}}));
    }
    json!({"and": {"operands": [
        {"channelIdIs": {"value": channel_id}},
        {"and": {"operands": inner}}
    ]}})
}

pub fn list_creator_videos(channel_id: &str, q: &ListQuery) -> Value {
    let mut body = json!({
        "filter": list_videos_filter(channel_id, &q.visibility),
        "order": q.order.as_str(),
        "pageSize": if q.page_size == 0 { 30 } else { q.page_size },
        "mask": video_mask(),
    });
    if let Some(t) = &q.page_token {
        body["pageToken"] = json!(t);
    }
    body
}

pub fn get_creator_videos(ids: &[&str]) -> Value {
    json!({ "videoIds": ids, "mask": video_mask() })
}

/// Audience shape is unverified; named after the Studio radio values.
pub fn made_for_kids_value(made_for_kids: bool) -> Value {
    json!({
        "newMfk": if made_for_kids {
            "VIDEO_MADE_FOR_KIDS_MFK"
        } else {
            "VIDEO_MADE_FOR_KIDS_NOT_MFK"
        }
    })
}

pub fn metadata_update(video_id: &str, meta: &VideoMetadata) -> Value {
    let mut body = json!({
        "externalVideoId": video_id,
        "title": { "newTitle": meta.title },
        "description": { "newDescription": meta.description },
        "privacy": { "newPrivacy": privacy_str(meta.visibility) },
    });
    if let Some(k) = meta.made_for_kids {
        body["madeForKids"] = made_for_kids_value(k);
    }
    if let Some(t) = &meta.tags {
        body["tags"] = tags_value(t);
    }
    body
}

/// Tags shape is unverified; mirrors the other `new*` fields.
pub fn tags_value(tags: &[String]) -> Value {
    json!({ "newTags": tags })
}

/// Custom thumbnail upload through metadata_update. Shape is unverified against a live save.
pub fn metadata_update_thumbnail(video_id: &str, image: &ThumbnailImage) -> Value {
    use base64::Engine;
    let data = base64::engine::general_purpose::STANDARD.encode(&image.bytes);
    json!({
        "externalVideoId": video_id,
        "videoStill": {
            "operation": "UPLOAD_CUSTOM_THUMBNAIL",
            "image": { "dataUri": format!("data:{};base64,{data}", image.format.mime()) },
        },
    })
}

pub fn create_video(
    channel_id: &str,
    scotty_resource_id: &str,
    frontend_upload_id: &str,
    title: &str,
    made_for_kids: bool,
    content_id: Option<&str>,
) -> Value {
    let description = content_id.map(identity::marker_line).unwrap_or_default();
    let mut body = json!({
        "resourceId": { "scottyResourceId": { "id": scotty_resource_id } },
        "frontendUploadId": frontend_upload_id,
        "initialMetadata": {
            "title": { "newTitle": title },
            "description": { "newDescription": description, "shouldSegment": true },
            "privacy": { "newPrivacy": "PRIVATE" },
            "madeForKids": made_for_kids_value(made_for_kids),
            "draftState": { "isDraft": false }
        },
        "channelId": channel_id,
        "presumedShort": false,
    });
    if let Some(cid) = content_id {
        body["initialMetadata"]["tags"] = tags_value(&[identity::marker_tag(cid)]);
    }
    body
}

pub fn list_creator_playlists(channel_id: &str, page_token: Option<&str>) -> Value {
    let mut body = json!({
        "filter": { "and": { "operands": [ { "channelIdIs": { "value": channel_id } } ] } },
        "order": "PLAYLIST_ORDER_LAST_UPDATED_DESC",
        "pageSize": 50,
        "mask": { "playlistId": true, "title": true, "privacy": true, "videoCount": true, "description": true },
    });
    if let Some(t) = page_token {
        body["pageToken"] = json!(t);
    }
    body
}

pub fn playlist_create(title: &str, visibility: Visibility, video_ids: &[&str]) -> Value {
    json!({
        "title": title,
        "privacyStatus": visibility.as_str(),
        "videoIds": video_ids,
    })
}

pub fn playlist_add_videos(playlist_id: &str, video_ids: &[&str]) -> Value {
    let actions: Vec<Value> = video_ids
        .iter()
        .map(|id| json!({ "action": "ACTION_ADD_VIDEO", "addedVideoId": id }))
        .collect();
    json!({ "playlistId": playlist_id, "actions": actions })
}

pub fn playlist_remove_videos(playlist_id: &str, video_ids: &[&str]) -> Value {
    let actions: Vec<Value> = video_ids
        .iter()
        .map(|id| json!({ "action": "ACTION_REMOVE_VIDEO_BY_VIDEO_ID", "removedVideoId": id }))
        .collect();
    json!({ "playlistId": playlist_id, "actions": actions })
}

/// Unverified: action name and `playlistDescription` key follow the youtubei edit_playlist pattern.
pub fn playlist_set_description(playlist_id: &str, description: &str) -> Value {
    json!({
        "playlistId": playlist_id,
        "actions": [ { "action": "ACTION_SET_PLAYLIST_DESCRIPTION", "playlistDescription": description } ],
    })
}

pub fn list_creator_playlist_videos(playlist_id: &str, page_token: Option<&str>) -> Value {
    let mut body = json!({
        "playlistId": playlist_id,
        "pageSize": 100,
        "mask": { "videoId": true },
    });
    if let Some(t) = page_token {
        body["pageToken"] = json!(t);
    }
    body
}

pub fn playlist_delete(playlist_id: &str) -> Value {
    json!({ "playlistId": playlist_id })
}

pub fn video_delete(video_id: &str) -> Value {
    json!({ "videoId": video_id })
}

fn value_u64(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n
            .as_u64()
            .or_else(|| n.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64)),
        Value::String(s) => {
            let s = s.trim();
            s.parse().ok().or_else(|| {
                s.parse::<f64>()
                    .ok()
                    .filter(|f| *f >= 0.0)
                    .map(|f| f as u64)
            })
        }
        _ => None,
    }
}

fn lenient_u64<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    Ok(Option::<Value>::deserialize(d)?
        .as_ref()
        .and_then(value_u64))
}

fn value_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn lenient_string<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(Option::<Value>::deserialize(d)?
        .as_ref()
        .and_then(value_string)
        .unwrap_or_default())
}

fn lenient_opt_string<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(Option::<Value>::deserialize(d)?
        .as_ref()
        .and_then(value_string)
        .filter(|s| !s.is_empty()))
}

/// Accepts `["a"]`, `{"tags": [...]}`, `[{"tag"|"value"|"text": "a"}]` or `"a,b"`.
fn value_tags(v: &Value) -> Vec<String> {
    match v {
        Value::Array(a) => a
            .iter()
            .filter_map(|t| match t {
                Value::Object(o) => ["tag", "value", "text", "name"]
                    .iter()
                    .find_map(|k| o.get(*k).and_then(value_string)),
                other => value_string(other),
            })
            .filter(|t| !t.trim().is_empty())
            .collect(),
        Value::Object(o) => ["tags", "newTags", "values", "items"]
            .iter()
            .find_map(|k| o.get(*k))
            .map(value_tags)
            .unwrap_or_default(),
        Value::String(s) => s
            .split(',')
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

fn lenient_tags<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    Ok(Option::<Value>::deserialize(d)?
        .as_ref()
        .map(value_tags)
        .unwrap_or_default())
}

fn lenient_vec<'de, D, T>(d: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    Ok(match Option::<Value>::deserialize(d)? {
        Some(Value::Array(a)) => a
            .into_iter()
            .filter_map(|v| serde_json::from_value(v).ok())
            .collect(),
        _ => Vec::new(),
    })
}

fn lenient_obj<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned + Default,
{
    Ok(Option::<Value>::deserialize(d)?
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default())
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RawThumb {
    #[serde(deserialize_with = "lenient_string")]
    pub url: String,
    #[serde(deserialize_with = "lenient_u64")]
    pub width: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RawThumbDetails {
    #[serde(deserialize_with = "lenient_vec")]
    pub thumbnails: Vec<RawThumb>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RawMetrics {
    #[serde(deserialize_with = "lenient_u64")]
    pub view_count: Option<u64>,
    #[serde(deserialize_with = "lenient_u64")]
    pub external_view_count: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RawResolutions {
    #[serde(deserialize_with = "lenient_opt_string")]
    pub status_sd: Option<String>,
    #[serde(deserialize_with = "lenient_opt_string")]
    pub status_hd: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RawVideo {
    #[serde(deserialize_with = "lenient_string")]
    pub video_id: String,
    #[serde(deserialize_with = "lenient_string")]
    pub title: String,
    #[serde(deserialize_with = "lenient_string")]
    pub description: String,
    #[serde(deserialize_with = "lenient_tags")]
    pub tags: Vec<String>,
    #[serde(deserialize_with = "lenient_string")]
    pub privacy: String,
    #[serde(deserialize_with = "lenient_opt_string")]
    pub status: Option<String>,
    #[serde(deserialize_with = "lenient_opt_string")]
    pub draft_status: Option<String>,
    #[serde(deserialize_with = "lenient_u64")]
    pub length_seconds: Option<u64>,
    #[serde(deserialize_with = "lenient_u64")]
    pub video_duration_ms: Option<u64>,
    #[serde(deserialize_with = "lenient_u64")]
    pub time_published_seconds: Option<u64>,
    #[serde(deserialize_with = "lenient_u64")]
    pub time_created_seconds: Option<u64>,
    #[serde(deserialize_with = "lenient_obj")]
    pub thumbnail_details: RawThumbDetails,
    #[serde(deserialize_with = "lenient_obj")]
    pub metrics: RawMetrics,
    #[serde(deserialize_with = "lenient_obj")]
    pub public_metrics: RawMetrics,
    #[serde(deserialize_with = "lenient_obj")]
    pub video_resolutions: RawResolutions,
    pub video_prechecks: Value,
    pub processing_progress: Option<Value>,
    pub status_details: Value,
    pub upload_error_message: Value,
    pub processing_failure_reason: Value,
}

impl RawVideo {
    pub fn into_video(self) -> Video {
        let thumbs = &self.thumbnail_details.thumbnails;
        let thumbnail_url = thumbs
            .iter()
            .filter(|t| t.width.unwrap_or(0) >= 320)
            .min_by_key(|t| t.width.unwrap_or(0))
            .or_else(|| thumbs.iter().max_by_key(|t| t.width.unwrap_or(0)))
            .map(|t| t.url.clone())
            .filter(|u| !u.is_empty());
        Video {
            visibility: parse_privacy(&self.privacy),
            duration_secs: self.length_seconds,
            thumbnail_url,
            status: self.status.clone(),
            published_at: self
                .time_published_seconds
                .filter(|s| *s > 0)
                .or(self.time_created_seconds.filter(|s| *s > 0))
                .map(|s| s as i64),
            view_count: self
                .public_metrics
                .external_view_count
                .or(self.public_metrics.view_count)
                .or(self.metrics.view_count),
            content_id: identity::parse_marker(&self.tags, &self.description),
            id: self.video_id,
            title: self.title,
            description: self.description,
            made_for_kids: None,
            tags: self.tags,
        }
    }

    fn checks_status(&self) -> Option<String> {
        [
            "videoUploadChecksNotMonetized",
            "videoUploadChecksMonetized",
        ]
        .iter()
        .find_map(|k| {
            self.video_prechecks
                .get(k)?
                .get("checksSummary")?
                .get("status")
                .and_then(value_string)
        })
        .or_else(|| {
            (self.video_prechecks.get("copyrightPrechecksDone")? == &Value::Bool(false))
                .then(|| "UPLOAD_CHECKS_DATA_SUMMARY_STATUS_IN_PROGRESS".to_string())
        })
    }

    fn failure_reason(&self) -> Option<String> {
        let text = |v: &Value| -> Option<String> {
            match v {
                Value::String(s) if !s.is_empty() => Some(s.clone()),
                Value::Object(_) => ["/message", "/reason", "/simpleText", "/runs/0/text"]
                    .iter()
                    .find_map(|p| v.pointer(p).and_then(value_string))
                    .filter(|s| !s.is_empty()),
                _ => None,
            }
        };
        ["failureReason", "rejectionReason", "uploadStatusReason"]
            .iter()
            .find_map(|k| self.status_details.get(k).and_then(text))
            .or_else(|| text(&self.processing_failure_reason))
            .or_else(|| text(&self.upload_error_message))
    }

    fn progress_active(&self) -> bool {
        match &self.processing_progress {
            None | Some(Value::Null) => false,
            Some(Value::Object(m)) if m.is_empty() => false,
            Some(p) => {
                let status = p
                    .get("processingStatus")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                !(status.ends_with("_SUCCEEDED") || status.ends_with("_COMPLETED"))
            }
        }
    }

    pub fn processing_info(&self) -> ProcessingInfo {
        let length_secs = self
            .video_duration_ms
            .filter(|ms| *ms > 0)
            .map(|ms| ms as f64 / 1000.0)
            .or(self.length_seconds.map(|s| s as f64));
        ProcessingInfo {
            status: self.status.clone().unwrap_or_default(),
            draft_status: self.draft_status.clone(),
            failure_reason: self.failure_reason(),
            processing_in_progress: self.progress_active(),
            resolution_sd: self.video_resolutions.status_sd.clone(),
            resolution_hd: self.video_resolutions.status_hd.clone(),
            checks_status: self.checks_status(),
            length_secs,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct VideosResponse {
    #[serde(deserialize_with = "lenient_vec")]
    pub videos: Vec<RawVideo>,
    #[serde(deserialize_with = "lenient_opt_string")]
    pub next_page_token: Option<String>,
    #[serde(deserialize_with = "lenient_u64")]
    pub videos_total_size: Option<u64>,
}

pub use driveyt_core::driver::{PlaylistInfo, PlaylistItemsPage, PlaylistPage};

fn parse_json<T: for<'de> Deserialize<'de>>(text: &str) -> CoreResult<T> {
    serde_json::from_str(text).map_err(|e| CoreError::Driver(format!("bad response: {e}")))
}

fn looks_signed_out(body: &str, v: &Value) -> bool {
    let t = body.trim_start();
    if t.starts_with('<') {
        let lower = t.to_ascii_lowercase();
        return lower.contains("accounts.google.com") || lower.contains("servicelogin");
    }
    v.pointer("/responseContext/mainAppWebResponseContext/loggedOut")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || v.pointer("/responseContext/mainAppWebResponseContext/loggedIn")
            .and_then(Value::as_bool)
            == Some(false)
}

fn error_fields(v: &Value) -> Option<(String, String, Option<u64>)> {
    if let Some(e) = v.get("error").filter(|e| e.is_object()) {
        let msg = e.get("message").and_then(value_string).unwrap_or_default();
        let mut status = e.get("status").and_then(value_string).unwrap_or_default();
        if let Some(reason) = e.pointer("/errors/0/reason").and_then(value_string) {
            status = format!("{status} {reason}");
        }
        if let Some(reason) = e.pointer("/details/0/reason").and_then(value_string) {
            status = format!("{status} {reason}");
        }
        return Some((status, msg, e.get("code").and_then(value_u64)));
    }
    let em = v.get("errorMessage")?;
    let msg = ["/simpleText", "/runs/0/text", "/message"]
        .iter()
        .find_map(|p| em.pointer(p).and_then(value_string))
        .or_else(|| value_string(em))
        .unwrap_or_default();
    let reason = v
        .get("errorReason")
        .or_else(|| v.get("reason"))
        .and_then(value_string)
        .unwrap_or_default();
    Some((reason, msg, None))
}

fn classify_error(status: &str, msg: &str, code: u64) -> CoreError {
    let s = status.to_ascii_uppercase();
    let m = msg.to_ascii_lowercase();
    let text = if msg.is_empty() { status.trim() } else { msg };
    if s.contains("UNAUTHENTICATED")
        || s.contains("LOGIN_REQUIRED")
        || s.contains("AUTH")
        || code == 401
        || m.contains("sign in")
        || m.contains("session expired")
        || m.contains("not logged in")
    {
        return CoreError::AuthRequired;
    }
    if s.contains("RESOURCE_EXHAUSTED")
        || s.contains("QUOTA")
        || s.contains("LIMIT")
        || s.contains("RATE_LIMIT")
        || code == 429
        || m.contains("quota")
        || m.contains("upload limit")
        || m.contains("daily limit")
        || m.contains("too many")
    {
        return CoreError::UploadLimit(text.to_string());
    }
    if s.contains("PERMISSION_DENIED") || code == 403 {
        return CoreError::AuthRequired;
    }
    if s.contains("NOT_FOUND") || code == 404 {
        return CoreError::NotFound(text.to_string());
    }
    if s.contains("INVALID_ARGUMENT") || s.contains("FAILED_PRECONDITION") || code == 400 {
        return CoreError::Invalid(text.to_string());
    }
    if s.contains("UNAVAILABLE")
        || s.contains("INTERNAL")
        || s.contains("DEADLINE_EXCEEDED")
        || (500..=599).contains(&code)
    {
        return CoreError::Transient(text.to_string());
    }
    CoreError::Driver(format!("studio error: {}", text))
}

/// Maps an HTTP status + youtubei body to a CoreError when the call failed.
/// Also catches errors, signed-out pages and error payloads sent with a 2xx status.
pub fn check_response(status: u16, body: &str) -> CoreResult<Value> {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    if looks_signed_out(body, &v) {
        return Err(CoreError::AuthRequired);
    }
    let err = error_fields(&v);
    match status {
        200..=299 => match err {
            Some((s, m, c)) => Err(classify_error(&s, &m, c.unwrap_or(0))),
            None => Ok(v),
        },
        401 => Err(CoreError::AuthRequired),
        _ => {
            let (s, m, _) = err.unwrap_or_default();
            match classify_error(&s, &m, status as u64) {
                CoreError::Driver(_) => Err(CoreError::Driver(format!("http {status}: {m}"))),
                e => Err(e),
            }
        }
    }
}

pub fn parse_video_page(body: &str) -> CoreResult<VideoPage> {
    let r: VideosResponse = parse_json(body)?;
    Ok(VideoPage {
        videos: r.videos.into_iter().map(RawVideo::into_video).collect(),
        next_token: r.next_page_token.filter(|t| !t.is_empty()),
    })
}

pub fn parse_raw_videos(body: &str) -> CoreResult<Vec<RawVideo>> {
    Ok(parse_json::<VideosResponse>(body)?.videos)
}

pub fn parse_created_video_id(body: &str) -> CoreResult<String> {
    let v: Value = parse_json(body)?;
    v.get("videoId")
        .or_else(|| {
            v.pointer(
                "/contents/uploadFeedbackItemRenderer/contents/0/uploadStatus/uploadStatus/videoId",
            )
        })
        .and_then(Value::as_str)
        .map(String::from)
        .ok_or_else(|| CoreError::Driver("createvideo: no videoId".into()))
}

pub fn parse_scotty_resource_id(body: &str) -> CoreResult<String> {
    let v: Value = parse_json(body)?;
    v.get("scottyResourceId")
        .and_then(Value::as_str)
        .map(String::from)
        .ok_or_else(|| CoreError::Driver("upload: no scottyResourceId".into()))
}

/// Fails when any field in a metadata_update response reports a non-OK resultCode.
pub fn check_metadata_update(body: &str) -> CoreResult<()> {
    let v: Value = parse_json(body)?;
    if let Some(obj) = v.as_object() {
        for (k, field) in obj {
            if let Some(code) = field.get("resultCode").and_then(Value::as_str)
                && code != "UPDATE_SUCCESS"
                && code != "OK"
            {
                return Err(CoreError::Invalid(format!("{k}: {code}")));
            }
        }
    }
    Ok(())
}

fn text_value(v: &Value) -> Option<String> {
    v.as_str()
        .map(String::from)
        .or_else(|| v.get("simpleText")?.as_str().map(String::from))
        .or_else(|| {
            v.get("runs")?.as_array().map(|runs| {
                runs.iter()
                    .filter_map(|r| r.get("text")?.as_str())
                    .collect::<String>()
            })
        })
}

pub fn parse_playlist_page(body: &str) -> CoreResult<PlaylistPage> {
    let v: Value = parse_json(body)?;
    let playlists = v
        .get("playlists")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|p| {
                    Some(PlaylistInfo {
                        id: p.get("playlistId")?.as_str()?.to_string(),
                        title: p
                            .get("title")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        visibility: parse_privacy(
                            p.get("privacy").and_then(Value::as_str).unwrap_or(""),
                        ),
                        video_count: p.get("videoCount").and_then(|c| {
                            c.as_u64()
                                .or_else(|| c.as_str().and_then(|s| s.parse().ok()))
                        }),
                        description: p.get("description").and_then(text_value),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let next_token = v
        .get("nextPageToken")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .map(String::from);
    Ok(PlaylistPage {
        playlists,
        next_token,
    })
}

fn item_video_id(item: &Value) -> Option<String> {
    [
        "/videoId",
        "/video/videoId",
        "/playlistVideo/videoId",
        "/playlistItem/videoId",
    ]
    .iter()
    .find_map(|p| item.pointer(p)?.as_str())
    .filter(|s| !s.is_empty())
    .map(String::from)
}

pub fn parse_playlist_items_page(body: &str) -> CoreResult<PlaylistItemsPage> {
    let v: Value = parse_json(body)?;
    let video_ids = ["videos", "items", "playlistVideos"]
        .iter()
        .find_map(|k| v.get(k)?.as_array())
        .map(|arr| arr.iter().filter_map(item_video_id).collect())
        .unwrap_or_default();
    let next_token = v
        .get("nextPageToken")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .map(String::from);
    Ok(PlaylistItemsPage {
        video_ids,
        next_token,
    })
}

pub fn parse_playlist_id(body: &str) -> CoreResult<String> {
    let v: Value = parse_json(body)?;
    v.get("playlistId")
        .and_then(Value::as_str)
        .map(String::from)
        .ok_or_else(|| CoreError::Driver("playlist/create: no playlistId".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = include_str!("../tests/fixtures/list_creator_videos.json");
    const GET: &str = include_str!("../tests/fixtures/get_creator_videos_processing.json");
    const THUMB: &str = include_str!("../tests/fixtures/metadata_update_thumbnail.json");
    const PLAYLISTS: &str = include_str!("../tests/fixtures/list_creator_playlists.json");
    const PLAYLIST_ITEMS: &str =
        include_str!("../tests/fixtures/list_creator_playlist_videos.json");

    #[test]
    fn playlist_items_body_and_parsing() {
        let b = list_creator_playlist_videos("PL1", Some("tok"));
        assert_eq!(b["playlistId"], "PL1");
        assert_eq!(b["pageToken"], "tok");
        assert!(
            list_creator_playlist_videos("PL1", None)
                .get("pageToken")
                .is_none()
        );
        assert_eq!(playlist_delete("PL1"), json!({"playlistId": "PL1"}));

        let page = parse_playlist_items_page(PLAYLIST_ITEMS).unwrap();
        assert_eq!(page.video_ids, ["abc123", "def456", "ghi789"]);
        assert_eq!(page.next_token.as_deref(), Some("NEXT"));

        let alt = parse_playlist_items_page(
            r#"{"items":[{"video":{"videoId":"z"}},{"bad":1}],"nextPageToken":""}"#,
        )
        .unwrap();
        assert_eq!(alt.video_ids, ["z"]);
        assert!(alt.next_token.is_none());
        assert!(
            parse_playlist_items_page("{}")
                .unwrap()
                .video_ids
                .is_empty()
        );
        assert!(parse_playlist_items_page("not json").is_err());
    }

    #[test]
    fn list_body_has_filter_order_and_token() {
        let q = ListQuery {
            page_size: 10,
            page_token: Some("tok".into()),
            order: ListOrder::ViewsAsc,
            visibility: vec![Visibility::Public],
        };
        let b = list_creator_videos("UC1", &q);
        assert_eq!(b["order"], "VIDEO_ORDER_VIEW_COUNT_ASC");
        assert_eq!(b["pageSize"], 10);
        assert_eq!(b["pageToken"], "tok");
        assert_eq!(
            b["filter"]["and"]["operands"][0]["channelIdIs"]["value"],
            "UC1"
        );
        let s = b["filter"].to_string();
        assert!(s.contains("VIDEO_PRIVACY_PUBLIC"));
        assert!(s.contains("VIDEO_TVFILM_TYPE_EVENT"));
    }

    #[test]
    fn list_body_defaults() {
        let b = list_creator_videos("UC1", &ListQuery::default());
        assert_eq!(b["pageSize"], 30);
        assert!(b.get("pageToken").is_none());
        assert!(!b["filter"].to_string().contains("privacyIs"));
    }

    #[test]
    fn parses_video_page() {
        let page = parse_video_page(LIST).unwrap();
        assert_eq!(page.next_token.as_deref(), Some("NEXT"));
        assert_eq!(page.videos.len(), 2);
        let v = &page.videos[0];
        assert_eq!(v.id, "abc123");
        assert_eq!(v.visibility, Visibility::Public);
        assert_eq!(v.duration_secs, Some(61));
        assert_eq!(v.view_count, Some(42));
        assert_eq!(
            v.thumbnail_url.as_deref(),
            Some("https://i.ytimg.com/big.jpg")
        );
        assert_eq!(page.videos[1].visibility, Visibility::Unlisted);
        assert_eq!(page.videos[1].view_count, None);
    }

    #[test]
    fn processed_video_passes_verification() {
        let raw = parse_raw_videos(LIST).unwrap();
        let info = raw[0].processing_info();
        assert_eq!(info.status, "VIDEO_STATUS_PROCESSED");
        assert_eq!(
            info.checks_status.as_deref(),
            Some("UPLOAD_CHECKS_DATA_SUMMARY_STATUS_COMPLETED")
        );
        assert!(!info.processing_in_progress);
        assert_eq!(info.length_secs, Some(61.5));
    }

    #[test]
    fn in_flight_video_is_processing() {
        let raw = parse_raw_videos(GET).unwrap();
        let info = raw[0].processing_info();
        assert_eq!(info.status, "VIDEO_STATUS_UPLOADED");
        assert!(info.processing_in_progress);
        assert_eq!(
            info.checks_status.as_deref(),
            Some("UPLOAD_CHECKS_DATA_SUMMARY_STATUS_IN_PROGRESS")
        );
        assert_eq!(info.draft_status.as_deref(), Some("DRAFT_STATUS_DRAFT"));
    }

    #[test]
    fn metadata_update_body() {
        let meta = VideoMetadata {
            title: "T".into(),
            description: "D".into(),
            visibility: Visibility::Unlisted,
            made_for_kids: None,
            tags: None,
        };
        let b = metadata_update("v1", &meta);
        assert!(b.get("tags").is_none());
        let tagged = VideoMetadata {
            tags: Some(vec!["dytx".into()]),
            ..meta.clone()
        };
        assert_eq!(
            metadata_update("v1", &tagged)["tags"]["newTags"],
            json!(["dytx"])
        );
        assert_eq!(b["externalVideoId"], "v1");
        assert_eq!(b["title"]["newTitle"], "T");
        assert_eq!(b["description"]["newDescription"], "D");
        assert_eq!(b["privacy"]["newPrivacy"], "VIDEO_PRIVACY_UNLISTED");
        assert!(b.get("madeForKids").is_none());
        let kids = VideoMetadata {
            made_for_kids: Some(false),
            ..meta
        };
        assert_eq!(
            metadata_update("v1", &kids)["madeForKids"]["newMfk"],
            "VIDEO_MADE_FOR_KIDS_NOT_MFK"
        );
    }

    #[test]
    fn thumbnail_update_body_matches_fixture() {
        let img = driveyt_core::thumbnails::validate_thumbnail_bytes(
            "t.png",
            vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0],
        )
        .unwrap();
        let expected: Value = serde_json::from_str(THUMB).unwrap();
        assert_eq!(metadata_update_thumbnail("v1", &img), expected);
    }

    #[test]
    fn metadata_update_result_codes() {
        assert!(check_metadata_update(r#"{"title":{"resultCode":"UPDATE_SUCCESS"}}"#).is_ok());
        let err =
            check_metadata_update(r#"{"privacy":{"resultCode":"UPDATE_FAILED"}}"#).unwrap_err();
        assert!(matches!(err, CoreError::Invalid(_)));
    }

    #[test]
    fn create_video_roundtrip() {
        let b = create_video("UC1", "scotty", "fe-1", "Title", false, None);
        assert_eq!(b["initialMetadata"]["description"]["newDescription"], "");
        assert!(b["initialMetadata"].get("tags").is_none());
        let id = "a".repeat(32);
        let m = create_video("UC1", "s", "f", "T", false, Some(&id));
        assert_eq!(
            m["initialMetadata"]["description"]["newDescription"],
            format!("dyt:{id}")
        );
        assert_eq!(
            m["initialMetadata"]["tags"]["newTags"],
            json!([format!("dyt{id}")])
        );
        assert_eq!(
            b["initialMetadata"]["madeForKids"]["newMfk"],
            "VIDEO_MADE_FOR_KIDS_NOT_MFK"
        );
        assert_eq!(
            create_video("UC1", "s", "f", "T", true, None)["initialMetadata"]["madeForKids"]["newMfk"],
            "VIDEO_MADE_FOR_KIDS_MFK"
        );
        assert_eq!(b["resourceId"]["scottyResourceId"]["id"], "scotty");
        assert_eq!(b["frontendUploadId"], "fe-1");
        assert_eq!(b["initialMetadata"]["title"]["newTitle"], "Title");
        assert_eq!(b["channelId"], "UC1");
        assert_eq!(
            parse_created_video_id(r#"{"videoId":"new1"}"#).unwrap(),
            "new1"
        );
        assert!(parse_created_video_id("{}").is_err());
        assert_eq!(
            parse_scotty_resource_id(r#"{"scottyResourceId":"s1"}"#).unwrap(),
            "s1"
        );
    }

    #[test]
    fn tags_and_marker_parse_leniently() {
        let id = "b".repeat(32);
        for tags in [
            json!([format!("dyt{id}"), "x"]),
            json!({"tags": [format!("dyt{id}")]}),
            json!([{"tag": format!("dyt{id}")}]),
            json!(format!("x, dyt{id}")),
        ] {
            let body = json!({"videos": [{"videoId": "v", "tags": tags}]}).to_string();
            let v = parse_raw_videos(&body).unwrap().remove(0).into_video();
            assert_eq!(v.content_id.as_deref(), Some(id.as_str()), "{body}");
        }
        let body = json!({"videos": [{"videoId": "v", "tags": 5,
            "description": format!("Hi
dyt:{id}")}]})
        .to_string();
        let v = parse_raw_videos(&body).unwrap().remove(0).into_video();
        assert!(v.tags.is_empty());
        assert_eq!(v.content_id.as_deref(), Some(id.as_str()));
        assert_eq!(
            get_creator_videos(&["v"])["mask"]["tags"],
            json!({"all": true})
        );
    }

    #[test]
    fn get_and_delete_bodies() {
        let b = get_creator_videos(&["a", "b"]);
        assert_eq!(b["videoIds"], json!(["a", "b"]));
        assert!(b["mask"]["videoPrechecks"]["all"].as_bool().unwrap());
        assert_eq!(video_delete("a"), json!({"videoId": "a"}));
    }

    #[test]
    fn playlist_bodies_and_parsing() {
        let c = playlist_create("F", Visibility::Private, &["a"]);
        assert_eq!(c["privacyStatus"], "PRIVATE");
        let add = playlist_add_videos("PL1", &["a", "b"]);
        assert_eq!(add["actions"][1]["addedVideoId"], "b");
        let rm = playlist_remove_videos("PL1", &["a"]);
        assert_eq!(
            rm["actions"][0]["action"],
            "ACTION_REMOVE_VIDEO_BY_VIDEO_ID"
        );
        let page = parse_playlist_page(PLAYLISTS).unwrap();
        assert_eq!(page.playlists.len(), 2);
        assert_eq!(page.playlists[0].video_count, Some(3));
        assert_eq!(page.playlists[1].video_count, Some(7));
        assert_eq!(page.playlists[1].visibility, Visibility::Unlisted);
        assert!(page.next_token.is_none());
        assert_eq!(parse_playlist_id(r#"{"playlistId":"PL9"}"#).unwrap(), "PL9");
        assert_eq!(page.playlists[0].description, None);
        let desc = playlist_set_description(
            "PL1",
            "dyt1 1/1
0 A",
        );
        assert_eq!(
            desc["actions"][0]["action"],
            "ACTION_SET_PLAYLIST_DESCRIPTION"
        );
        assert_eq!(
            desc["actions"][0]["playlistDescription"],
            "dyt1 1/1
0 A"
        );
        let page = parse_playlist_page(
            r#"{"playlists":[{"playlistId":"P1","title":"DriveYT index","description":"dyt1 1/1"},
            {"playlistId":"P2","title":"x","description":{"simpleText":"s"}}]}"#,
        )
        .unwrap();
        assert_eq!(page.playlists[0].description.as_deref(), Some("dyt1 1/1"));
        assert_eq!(page.playlists[1].description.as_deref(), Some("s"));
    }

    #[test]
    fn response_status_mapping() {
        assert!(check_response(200, "{}").is_ok());
        assert!(matches!(
            check_response(401, ""),
            Err(CoreError::AuthRequired)
        ));
        assert!(matches!(
            check_response(503, ""),
            Err(CoreError::Transient(_))
        ));
        assert!(matches!(
            check_response(400, r#"{"error":{"message":"bad"}}"#),
            Err(CoreError::Invalid(m)) if m.contains("bad")
        ));
        assert!(matches!(
            check_response(418, r#"{"error":{"message":"teapot"}}"#),
            Err(CoreError::Driver(m)) if m.contains("teapot")
        ));
        assert!(matches!(
            check_response(403, ""),
            Err(CoreError::AuthRequired)
        ));
    }

    const VARIANCE: &str = include_str!("../tests/fixtures/variance_video.json");
    const ERR_QUOTA: &str = include_str!("../tests/fixtures/error_quota.json");
    const ERR_AUTH: &str = include_str!("../tests/fixtures/error_auth_200.json");
    const SIGNED_OUT: &str = include_str!("../tests/fixtures/signed_out.json");
    const SIGNED_OUT_HTML: &str = include_str!("../tests/fixtures/signed_out.html");
    const CREATE_LIMIT: &str = include_str!("../tests/fixtures/createvideo_limit.json");

    #[test]
    fn processing_info_fills_every_field() {
        let raw = parse_raw_videos(GET).unwrap();
        let info = raw[0].processing_info();
        assert_eq!(
            info.resolution_sd.as_deref(),
            Some("RESOLUTION_STATUS_UNKNOWN")
        );
        assert_eq!(info.resolution_hd, None);
        assert_eq!(info.length_secs, Some(0.0));
        assert!(info.failure_reason.is_none());

        let raw = parse_raw_videos(VARIANCE).unwrap();
        let ok = raw[0].processing_info();
        assert_eq!(ok.status, "VIDEO_STATUS_PROCESSED");
        assert_eq!(ok.draft_status.as_deref(), Some("DRAFT_STATUS_NONE"));
        assert_eq!(ok.resolution_sd.as_deref(), Some("RESOLUTION_STATUS_DONE"));
        assert_eq!(ok.resolution_hd.as_deref(), Some("RESOLUTION_STATUS_DONE"));
        assert_eq!(
            ok.checks_status.as_deref(),
            Some("UPLOAD_CHECKS_DATA_SUMMARY_STATUS_COMPLETED")
        );
        assert!(
            !ok.processing_in_progress,
            "empty processingProgress is not active"
        );
        assert_eq!(ok.length_secs, Some(61.5));
        assert!(ok.failure_reason.is_none());
    }

    #[test]
    fn numbers_as_strings_and_nulls_are_tolerated() {
        let page = parse_video_page(VARIANCE).unwrap();
        assert!(page.next_token.is_none());
        let v = &page.videos[0];
        assert_eq!(v.title, "");
        assert_eq!(v.duration_secs, Some(61));
        assert_eq!(v.view_count, Some(1234));
        assert_eq!(v.published_at, Some(1_700_000_000));
        let unpublished = json!({"videos": [{"videoId": "u", "timePublishedSeconds": "0", "timeCreatedSeconds": "1600000000"}]}).to_string();
        assert_eq!(
            parse_raw_videos(&unpublished)
                .unwrap()
                .remove(0)
                .into_video()
                .published_at,
            Some(1_600_000_000)
        );
        assert_eq!(
            v.thumbnail_url.as_deref(),
            Some("https://i.ytimg.com/l.jpg")
        );
    }

    #[test]
    fn missing_fields_default_safely() {
        let raw = parse_raw_videos(VARIANCE).unwrap();
        let failed = raw[1].processing_info();
        assert_eq!(failed.status, "VIDEO_STATUS_FAILED");
        assert_eq!(
            failed.failure_reason.as_deref(),
            Some("Processing abandoned")
        );
        assert!(failed.resolution_sd.is_none());
        assert!(failed.checks_status.is_none());
        assert!(failed.length_secs.is_none());
        assert!(!failed.processing_in_progress);
        let v = raw.into_iter().nth(1).unwrap().into_video();
        assert_eq!(v.visibility, Visibility::Private);
        assert!(v.view_count.is_none());

        let empty = parse_raw_videos(r#"{"videos":[{}]}"#).unwrap();
        let info = empty[0].processing_info();
        assert_eq!(info.status, "");
        assert!(
            parse_video_page(r#"{"videos":null}"#)
                .unwrap()
                .videos
                .is_empty()
        );
        let progress = parse_raw_videos(
            r#"{"videos":[{"processingProgress":{"processingStatus":"PROGRESS_STATUS_SUCCEEDED"}}]}"#,
        )
        .unwrap();
        assert!(!progress[0].processing_info().processing_in_progress);
    }

    #[test]
    fn error_bodies_map_to_core_errors() {
        assert!(matches!(
            check_response(429, ERR_QUOTA),
            Err(CoreError::UploadLimit(m)) if m.contains("Quota")
        ));
        assert!(matches!(
            check_response(200, ERR_QUOTA),
            Err(CoreError::UploadLimit(_))
        ));
        assert!(matches!(
            check_response(200, ERR_AUTH),
            Err(CoreError::AuthRequired)
        ));
        assert!(matches!(
            check_response(400, ERR_AUTH),
            Err(CoreError::AuthRequired)
        ));
        assert!(matches!(
            check_response(200, CREATE_LIMIT),
            Err(CoreError::UploadLimit(m)) if m.contains("daily upload limit")
        ));
        assert!(matches!(
            check_response(503, r#"{"error":{"status":"UNAVAILABLE"}}"#),
            Err(CoreError::Transient(_))
        ));
        assert!(matches!(
            check_response(404, r#"{"error":{"status":"NOT_FOUND","message":"gone"}}"#),
            Err(CoreError::NotFound(m)) if m == "gone"
        ));
    }

    #[test]
    fn signed_out_responses_require_auth() {
        assert!(matches!(
            check_response(200, SIGNED_OUT),
            Err(CoreError::AuthRequired)
        ));
        assert!(matches!(
            check_response(200, SIGNED_OUT_HTML),
            Err(CoreError::AuthRequired)
        ));
        assert!(matches!(
            check_response(302, SIGNED_OUT_HTML),
            Err(CoreError::AuthRequired)
        ));
        assert!(check_response(200, r#"{"responseContext":{}}"#).is_ok());
    }
}

/// Field name from an "Invalid value at 'mask.<field>'" error, so the request can be retried without it.
pub fn rejected_mask_field(err: &str) -> Option<String> {
    let start = err.find("'mask.")? + "'mask.".len();
    let rest = &err[start..];
    let end = rest.find(['\x27', '.'])?;
    Some(rest[..end].to_string()).filter(|f| !f.is_empty())
}

/// Top-level keys of the first video and of its metric objects, for diagnosing response shapes.
pub fn video_shape(body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body).ok()?;
    let first = v.get("videos")?.as_array()?.first()?.as_object()?;
    let mut keys: Vec<String> = first.keys().cloned().collect();
    for k in ["metrics", "publicMetrics"] {
        if let Some(o) = first.get(k).and_then(|m| m.as_object()) {
            keys.push(format!(
                "{k}{{{}}}",
                o.keys().cloned().collect::<Vec<_>>().join(",")
            ));
        }
    }
    Some(keys.join(","))
}

#[cfg(test)]
mod mask_retry_tests {
    use super::*;

    #[test]
    fn finds_rejected_mask_field() {
        let e = "invalid: Invalid value at 'mask.publicMetrics' (type...), true";
        assert_eq!(rejected_mask_field(e).as_deref(), Some("publicMetrics"));
        assert_eq!(rejected_mask_field("other error"), None);
    }

    #[test]
    fn public_metrics_view_count_is_used() {
        let b =
            json!({"videos": [{"videoId": "a", "publicMetrics": {"viewCount": "77"}}]}).to_string();
        assert_eq!(
            parse_raw_videos(&b)
                .unwrap()
                .remove(0)
                .into_video()
                .view_count,
            Some(77)
        );
        assert!(
            video_shape(&b)
                .unwrap()
                .contains("publicMetrics{viewCount}")
        );
    }
}
