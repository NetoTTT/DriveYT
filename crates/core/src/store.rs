use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::error::{CoreError, CoreResult};
use crate::models::*;
use crate::rate_limit::RateSnapshot;

const MIGRATIONS: &[&str] = &[
    r#"
CREATE TABLE profiles (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    channel_id TEXT,
    browser_profile_dir TEXT,
    created_at INTEGER NOT NULL
);
CREATE TABLE folders (
    id INTEGER PRIMARY KEY,
    profile_id INTEGER NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,
    parent_id INTEGER REFERENCES folders(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    playlist_id TEXT
);
CREATE INDEX folders_parent ON folders(profile_id, parent_id);
CREATE TABLE videos (
    profile_id INTEGER NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    title TEXT NOT NULL,
    description TEXT NOT NULL,
    visibility TEXT NOT NULL,
    duration_secs INTEGER,
    thumbnail_url TEXT,
    status TEXT,
    published_at INTEGER,
    view_count INTEGER,
    synced_at INTEGER NOT NULL,
    PRIMARY KEY (profile_id, id)
);
CREATE TABLE folder_videos (
    folder_id INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
    video_id TEXT NOT NULL,
    added_at INTEGER NOT NULL,
    PRIMARY KEY (folder_id, video_id)
);
CREATE INDEX folder_videos_video ON folder_videos(video_id);
CREATE TABLE upload_jobs (
    id INTEGER PRIMARY KEY,
    profile_id INTEGER NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,
    path TEXT NOT NULL,
    title TEXT NOT NULL,
    description TEXT NOT NULL,
    visibility TEXT NOT NULL,
    folder_id INTEGER REFERENCES folders(id) ON DELETE SET NULL,
    state TEXT NOT NULL,
    video_id TEXT,
    delete_local_after INTEGER NOT NULL,
    local_deleted INTEGER NOT NULL DEFAULT 0,
    attempts INTEGER NOT NULL DEFAULT 0,
    error TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX upload_jobs_state ON upload_jobs(profile_id, state);
CREATE TABLE job_events (
    id INTEGER PRIMARY KEY,
    job_id INTEGER NOT NULL REFERENCES upload_jobs(id) ON DELETE CASCADE,
    at INTEGER NOT NULL,
    kind TEXT NOT NULL,
    message TEXT NOT NULL
);
CREATE INDEX job_events_job ON job_events(job_id);
"#,
    r#"
ALTER TABLE upload_jobs ADD COLUMN file_size INTEGER;
ALTER TABLE upload_jobs ADD COLUMN upload_offset INTEGER NOT NULL DEFAULT 0;
ALTER TABLE upload_jobs ADD COLUMN upload_session TEXT;
ALTER TABLE upload_jobs ADD COLUMN next_attempt_at INTEGER NOT NULL DEFAULT 0;
ALTER TABLE upload_jobs ADD COLUMN resume_state TEXT;
"#,
    r#"
ALTER TABLE folders ADD COLUMN auto_delete_local INTEGER;
ALTER TABLE upload_jobs ADD COLUMN verified_at INTEGER;
"#,
    r#"
CREATE TABLE playlist_mirror (
    folder_id INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
    video_id TEXT NOT NULL,
    PRIMARY KEY (folder_id, video_id)
);
"#,
    r#"
CREATE TABLE rate_state (
    profile_id INTEGER PRIMARY KEY REFERENCES profiles(id) ON DELETE CASCADE,
    utc_day INTEGER NOT NULL DEFAULT 0,
    upload_count INTEGER NOT NULL DEFAULT 0,
    blocked_until INTEGER,
    queue_paused INTEGER NOT NULL DEFAULT 0,
    pause_reason TEXT
);
"#,
    r#"
CREATE TABLE settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
"#,
    r#"
ALTER TABLE upload_jobs ADD COLUMN local_duration_secs REAL;
ALTER TABLE upload_jobs ADD COLUMN processing_started_at INTEGER;
"#,
    r#"
ALTER TABLE upload_jobs ADD COLUMN made_for_kids INTEGER NOT NULL DEFAULT 0;
ALTER TABLE videos ADD COLUMN made_for_kids INTEGER;
"#,
    r#"
CREATE TABLE watched_folders (
    id INTEGER PRIMARY KEY,
    profile_id INTEGER NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,
    path TEXT NOT NULL,
    folder_id INTEGER REFERENCES folders(id) ON DELETE SET NULL,
    parent_folder_id INTEGER REFERENCES folders(id) ON DELETE SET NULL,
    visibility TEXT NOT NULL,
    made_for_kids INTEGER NOT NULL DEFAULT 0,
    title_from_filename INTEGER NOT NULL DEFAULT 1,
    delete_local_after INTEGER NOT NULL DEFAULT 0,
    paused INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    UNIQUE (profile_id, path)
);
CREATE TABLE watch_files (
    id INTEGER PRIMARY KEY,
    watch_id INTEGER NOT NULL REFERENCES watched_folders(id) ON DELETE CASCADE,
    rel_path TEXT NOT NULL,
    size INTEGER NOT NULL,
    mtime INTEGER NOT NULL,
    enqueued INTEGER NOT NULL DEFAULT 0,
    job_id INTEGER,
    video_id TEXT,
    last_state TEXT,
    updated_at INTEGER NOT NULL,
    UNIQUE (watch_id, rel_path)
);
"#,
    r#"
ALTER TABLE watched_folders ADD COLUMN pending_confirm INTEGER NOT NULL DEFAULT 0;
ALTER TABLE watched_folders ADD COLUMN bulk_approved INTEGER NOT NULL DEFAULT 0;
"#,
    r#"
ALTER TABLE videos ADD COLUMN tags TEXT;
ALTER TABLE videos ADD COLUMN content_id TEXT;
CREATE INDEX videos_content_id ON videos(profile_id, content_id);
ALTER TABLE upload_jobs ADD COLUMN fingerprint TEXT;
ALTER TABLE upload_jobs ADD COLUMN content_id TEXT;
ALTER TABLE upload_jobs ADD COLUMN linked INTEGER NOT NULL DEFAULT 0;
CREATE TABLE fingerprints (
    profile_id INTEGER NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,
    fingerprint TEXT NOT NULL,
    content_id TEXT NOT NULL,
    PRIMARY KEY (profile_id, fingerprint, content_id)
);
"#,
    r#"
ALTER TABLE folders ADD COLUMN key TEXT;
CREATE UNIQUE INDEX folders_key ON folders(profile_id, key);
ALTER TABLE profiles ADD COLUMN next_folder_key INTEGER NOT NULL DEFAULT 0;
ALTER TABLE profiles ADD COLUMN index_dirty_at INTEGER;
CREATE TABLE index_playlists (
    profile_id INTEGER NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,
    part INTEGER NOT NULL,
    playlist_id TEXT NOT NULL,
    description TEXT,
    PRIMARY KEY (profile_id, part)
);
CREATE TABLE marker_pending (
    profile_id INTEGER NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,
    video_id TEXT NOT NULL,
    queued_at INTEGER NOT NULL,
    PRIMARY KEY (profile_id, video_id)
);
"#,
];

mod persist;
mod watch;

pub use persist::IndexPlaylist;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueuePause {
    pub paused: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VideoSort {
    #[default]
    PublishedDesc,
    PublishedAsc,
    TitleAsc,
    TitleDesc,
    ViewsDesc,
}

#[derive(Debug, Clone, Default)]
pub struct VideoQuery {
    pub search: Option<String>,
    pub visibility: Option<Visibility>,
    pub folder_id: Option<FolderId>,
    pub unfiled: bool,
    pub sort: VideoSort,
    pub limit: u32,
    pub offset: u32,
}

pub fn now() -> Timestamp {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn parse_visibility(s: String) -> Visibility {
    Visibility::parse(&s).unwrap_or_default()
}

pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open(path: impl AsRef<Path>) -> CoreResult<Self> {
        Self::init(Connection::open(path)?)
    }

    pub fn open_in_memory() -> CoreResult<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> CoreResult<Self> {
        conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL;")?;
        let mut store = Self { conn };
        store.migrate()?;
        store.assign_missing_folder_keys()?;
        Ok(store)
    }

    pub fn schema_version(&self) -> CoreResult<u32> {
        Ok(self
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?)
    }

    fn migrate(&mut self) -> CoreResult<()> {
        let current = self.schema_version()? as usize;
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(current) {
            let tx = self.conn.transaction()?;
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", (i + 1) as u32)?;
            tx.commit()?;
        }
        Ok(())
    }

    // Settings

    pub fn load_settings(&self) -> CoreResult<crate::settings::Settings> {
        let mut stmt = self.conn.prepare("SELECT key, value FROM settings")?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(crate::settings::Settings::from_pairs(
            rows.iter().map(|(k, v)| (k.as_str(), v.as_str())),
        ))
    }

    pub fn save_settings(&mut self, s: &crate::settings::Settings) -> CoreResult<()> {
        s.validate()?;
        let tx = self.conn.transaction()?;
        for (k, v) in s.to_pairs() {
            tx.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                rusqlite::params![k, v],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    // Profiles

    pub fn create_profile(&self, name: &str, channel_id: Option<&str>) -> CoreResult<Profile> {
        let at = now();
        self.conn.execute(
            "INSERT INTO profiles (name, channel_id, created_at) VALUES (?1, ?2, ?3)",
            params![name, channel_id, at],
        )?;
        self.get_profile(self.conn.last_insert_rowid())
    }

    fn profile_row(r: &Row) -> rusqlite::Result<Profile> {
        Ok(Profile {
            id: r.get(0)?,
            name: r.get(1)?,
            channel_id: r.get(2)?,
            browser_profile_dir: r.get(3)?,
            created_at: r.get(4)?,
        })
    }

    pub fn get_profile(&self, id: ProfileId) -> CoreResult<Profile> {
        self.conn
            .query_row(
                "SELECT id, name, channel_id, browser_profile_dir, created_at FROM profiles WHERE id = ?1",
                [id],
                Self::profile_row,
            )
            .optional()?
            .ok_or_else(|| CoreError::NotFound(format!("profile {id}")))
    }

    pub fn list_profiles(&self) -> CoreResult<Vec<Profile>> {
        let mut st = self
            .conn
            .prepare("SELECT id, name, channel_id, browser_profile_dir, created_at FROM profiles ORDER BY id")?;
        Ok(st
            .query_map([], Self::profile_row)?
            .collect::<Result<_, _>>()?)
    }

    pub fn update_profile(&self, p: &Profile) -> CoreResult<()> {
        let n = self.conn.execute(
            "UPDATE profiles SET name = ?2, channel_id = ?3, browser_profile_dir = ?4 WHERE id = ?1",
            params![p.id, p.name, p.channel_id, p.browser_profile_dir],
        )?;
        Self::expect_one(n, || format!("profile {}", p.id))
    }

    pub fn delete_profile(&self, id: ProfileId) -> CoreResult<()> {
        let n = self
            .conn
            .execute("DELETE FROM profiles WHERE id = ?1", [id])?;
        Self::expect_one(n, || format!("profile {id}"))
    }

    fn expect_one(n: usize, what: impl FnOnce() -> String) -> CoreResult<()> {
        if n == 0 {
            Err(CoreError::NotFound(what()))
        } else {
            Ok(())
        }
    }

    // Folders

    fn folder_row(r: &Row) -> rusqlite::Result<Folder> {
        Ok(Folder {
            id: r.get(0)?,
            parent: r.get(1)?,
            name: r.get(2)?,
            playlist_id: r.get(3)?,
        })
    }

    fn folder_profile(&self, id: FolderId) -> CoreResult<ProfileId> {
        self.conn
            .query_row("SELECT profile_id FROM folders WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?
            .ok_or_else(|| CoreError::NotFound(format!("folder {id}")))
    }

    fn check_name(name: &str) -> CoreResult<&str> {
        let name = name.trim();
        if name.is_empty() {
            Err(CoreError::Invalid("empty folder name".into()))
        } else {
            Ok(name)
        }
    }

    fn check_sibling_free(
        &self,
        profile: ProfileId,
        parent: Option<FolderId>,
        name: &str,
        except: Option<FolderId>,
    ) -> CoreResult<()> {
        let exists: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM folders WHERE profile_id = ?1 AND parent_id IS ?2
             AND name = ?3 COLLATE NOCASE AND id IS NOT ?4)",
            params![profile, parent, name, except],
            |r| r.get(0),
        )?;
        if exists {
            Err(CoreError::Invalid(format!(
                "folder '{name}' already exists"
            )))
        } else {
            Ok(())
        }
    }

    pub fn create_folder(
        &self,
        profile: ProfileId,
        parent: Option<FolderId>,
        name: &str,
    ) -> CoreResult<Folder> {
        let name = Self::check_name(name)?;
        if let Some(p) = parent
            && self.folder_profile(p)? != profile
        {
            return Err(CoreError::Invalid(
                "parent belongs to another profile".into(),
            ));
        }
        self.check_sibling_free(profile, parent, name, None)?;
        self.conn.execute(
            "INSERT INTO folders (profile_id, parent_id, name) VALUES (?1, ?2, ?3)",
            params![profile, parent, name],
        )?;
        let id = self.conn.last_insert_rowid();
        self.assign_folder_key(profile, id)?;
        self.get_folder(id)
    }

    pub fn get_folder(&self, id: FolderId) -> CoreResult<Folder> {
        self.conn
            .query_row(
                "SELECT id, parent_id, name, playlist_id FROM folders WHERE id = ?1",
                [id],
                Self::folder_row,
            )
            .optional()?
            .ok_or_else(|| CoreError::NotFound(format!("folder {id}")))
    }

    pub fn list_folders(&self, profile: ProfileId) -> CoreResult<Vec<Folder>> {
        let mut st = self.conn.prepare(
            "SELECT id, parent_id, name, playlist_id FROM folders WHERE profile_id = ?1
             ORDER BY name COLLATE NOCASE",
        )?;
        Ok(st
            .query_map([profile], Self::folder_row)?
            .collect::<Result<_, _>>()?)
    }

    pub fn list_child_folders(
        &self,
        profile: ProfileId,
        parent: Option<FolderId>,
    ) -> CoreResult<Vec<Folder>> {
        let mut st = self.conn.prepare(
            "SELECT id, parent_id, name, playlist_id FROM folders WHERE profile_id = ?1
             AND parent_id IS ?2 ORDER BY name COLLATE NOCASE",
        )?;
        Ok(st
            .query_map(params![profile, parent], Self::folder_row)?
            .collect::<Result<_, _>>()?)
    }

    pub fn rename_folder(&self, id: FolderId, name: &str) -> CoreResult<()> {
        let name = Self::check_name(name)?;
        let folder = self.get_folder(id)?;
        self.check_sibling_free(self.folder_profile(id)?, folder.parent, name, Some(id))?;
        self.conn.execute(
            "UPDATE folders SET name = ?2 WHERE id = ?1",
            params![id, name],
        )?;
        Ok(())
    }

    /// Every (folder, video) membership pair of the profile.
    pub fn folder_memberships(&self, profile: ProfileId) -> CoreResult<Vec<(FolderId, VideoId)>> {
        let mut st = self.conn.prepare(
            "SELECT fv.folder_id, fv.video_id FROM folder_videos fv JOIN folders f ON f.id = fv.folder_id
             WHERE f.profile_id = ?1",
        )?;
        let rows = st
            .query_map([profile], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn move_folder(&self, id: FolderId, new_parent: Option<FolderId>) -> CoreResult<()> {
        let folder = self.get_folder(id)?;
        let profile = self.folder_profile(id)?;
        let mut cursor = new_parent;
        while let Some(c) = cursor {
            if c == id {
                return Err(CoreError::Invalid(
                    "cannot move a folder into itself".into(),
                ));
            }
            if self.folder_profile(c)? != profile {
                return Err(CoreError::Invalid(
                    "target belongs to another profile".into(),
                ));
            }
            cursor = self.get_folder(c)?.parent;
        }
        self.check_sibling_free(profile, new_parent, &folder.name, Some(id))?;
        self.conn.execute(
            "UPDATE folders SET parent_id = ?2 WHERE id = ?1",
            params![id, new_parent],
        )?;
        Ok(())
    }

    pub fn set_folder_playlist(&self, id: FolderId, playlist_id: Option<&str>) -> CoreResult<()> {
        let n = self.conn.execute(
            "UPDATE folders SET playlist_id = ?2 WHERE id = ?1",
            params![id, playlist_id],
        )?;
        Self::expect_one(n, || format!("folder {id}"))
    }

    /// `None` means inherit from the parent folder.
    pub fn set_folder_auto_delete(&self, id: FolderId, value: Option<bool>) -> CoreResult<()> {
        let n = self.conn.execute(
            "UPDATE folders SET auto_delete_local = ?2 WHERE id = ?1",
            params![id, value],
        )?;
        Self::expect_one(n, || format!("folder {id}"))
    }

    pub fn folder_auto_delete_setting(&self, id: FolderId) -> CoreResult<Option<bool>> {
        self.conn
            .query_row(
                "SELECT auto_delete_local FROM folders WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| CoreError::NotFound(format!("folder {id}")))
    }

    /// Effective opt-in: nearest folder (self or ancestor) with an explicit setting, default off.
    pub fn folder_auto_delete(&self, id: FolderId) -> CoreResult<bool> {
        let mut cursor = Some(id);
        while let Some(c) = cursor {
            if let Some(v) = self.folder_auto_delete_setting(c)? {
                return Ok(v);
            }
            cursor = self.get_folder(c)?.parent;
        }
        Ok(false)
    }

    pub fn delete_folder(&self, id: FolderId) -> CoreResult<()> {
        let n = self
            .conn
            .execute("DELETE FROM folders WHERE id = ?1", [id])?;
        Self::expect_one(n, || format!("folder {id}"))
    }

    // Membership

    pub fn add_to_folder(&self, folder: FolderId, video: &str) -> CoreResult<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO folder_videos (folder_id, video_id, added_at) VALUES (?1, ?2, ?3)",
            params![folder, video, now()],
        )?;
        Ok(())
    }

    pub fn remove_from_folder(&self, folder: FolderId, video: &str) -> CoreResult<()> {
        self.conn.execute(
            "DELETE FROM folder_videos WHERE folder_id = ?1 AND video_id = ?2",
            params![folder, video],
        )?;
        Ok(())
    }

    pub fn move_video(&self, video: &str, from: FolderId, to: FolderId) -> CoreResult<()> {
        let tx = self.conn.unchecked_transaction()?;
        self.remove_from_folder(from, video)?;
        self.add_to_folder(to, video)?;
        tx.commit()?;
        Ok(())
    }

    pub fn folder_video_ids(&self, folder: FolderId) -> CoreResult<Vec<VideoId>> {
        let mut st = self.conn.prepare(
            "SELECT video_id FROM folder_videos WHERE folder_id = ?1 ORDER BY added_at, video_id",
        )?;
        Ok(st
            .query_map([folder], |r| r.get(0))?
            .collect::<Result<_, _>>()?)
    }

    /// Videos already pushed to the folder's linked playlist.
    pub fn mirrored_video_ids(&self, folder: FolderId) -> CoreResult<Vec<VideoId>> {
        let mut st = self.conn.prepare(
            "SELECT video_id FROM playlist_mirror WHERE folder_id = ?1 ORDER BY video_id",
        )?;
        Ok(st
            .query_map([folder], |r| r.get(0))?
            .collect::<Result<_, _>>()?)
    }

    pub fn set_mirrored(&self, folder: FolderId, video: &str, mirrored: bool) -> CoreResult<()> {
        let sql = if mirrored {
            "INSERT OR IGNORE INTO playlist_mirror (folder_id, video_id) VALUES (?1, ?2)"
        } else {
            "DELETE FROM playlist_mirror WHERE folder_id = ?1 AND video_id = ?2"
        };
        self.conn.execute(sql, params![folder, video])?;
        Ok(())
    }

    pub fn clear_mirrored(&self, folder: FolderId) -> CoreResult<()> {
        self.conn
            .execute("DELETE FROM playlist_mirror WHERE folder_id = ?1", [folder])?;
        Ok(())
    }

    pub fn folders_of_video(&self, profile: ProfileId, video: &str) -> CoreResult<Vec<FolderId>> {
        let mut st = self.conn.prepare(
            "SELECT fv.folder_id FROM folder_videos fv JOIN folders f ON f.id = fv.folder_id
             WHERE f.profile_id = ?1 AND fv.video_id = ?2 ORDER BY fv.folder_id",
        )?;
        Ok(st
            .query_map(params![profile, video], |r| r.get(0))?
            .collect::<Result<_, _>>()?)
    }

    // Video cache

    pub fn upsert_videos(&self, profile: ProfileId, videos: &[Video]) -> CoreResult<()> {
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut st = tx.prepare(
                "INSERT INTO videos (profile_id, id, title, description, visibility, duration_secs,
                 thumbnail_url, status, published_at, view_count, synced_at, made_for_kids,
                 tags, content_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
                 ON CONFLICT(profile_id, id) DO UPDATE SET title = excluded.title,
                 description = excluded.description, visibility = excluded.visibility,
                 duration_secs = excluded.duration_secs, thumbnail_url = excluded.thumbnail_url,
                 status = excluded.status, published_at = excluded.published_at,
                 view_count = excluded.view_count, synced_at = excluded.synced_at,
                 made_for_kids = COALESCE(excluded.made_for_kids, videos.made_for_kids),
                 tags = COALESCE(excluded.tags, videos.tags),
                 content_id = COALESCE(excluded.content_id, videos.content_id)",
            )?;
            let at = now();
            for v in videos {
                st.execute(params![
                    profile,
                    v.id,
                    v.title,
                    v.description,
                    v.visibility.as_str(),
                    v.duration_secs.map(|d| d as i64),
                    v.thumbnail_url,
                    v.status,
                    v.published_at,
                    v.view_count.map(|c| c as i64),
                    at,
                    v.made_for_kids,
                    (!v.tags.is_empty()).then(|| v.tags.join("\n")),
                    v.content_id
                        .clone()
                        .filter(|c| crate::identity::is_valid_id(c))
                        .or_else(|| crate::identity::parse_marker(&v.tags, &v.description))
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    fn video_row(r: &Row) -> rusqlite::Result<Video> {
        Ok(Video {
            id: r.get(0)?,
            title: r.get(1)?,
            description: r.get(2)?,
            visibility: parse_visibility(r.get(3)?),
            duration_secs: r.get::<_, Option<i64>>(4)?.map(|d| d as u64),
            thumbnail_url: r.get(5)?,
            status: r.get(6)?,
            published_at: r.get(7)?,
            view_count: r.get::<_, Option<i64>>(8)?.map(|c| c as u64),
            made_for_kids: r.get(9)?,
            tags: r
                .get::<_, Option<String>>(10)?
                .map(|t| t.split('\n').map(str::to_string).collect())
                .unwrap_or_default(),
            content_id: r.get(11)?,
        })
    }

    const VIDEO_COLS: &'static str = "v.id, v.title, v.description, v.visibility, v.duration_secs,
        v.thumbnail_url, v.status, v.published_at, v.view_count, v.made_for_kids, v.tags,
        v.content_id";

    pub fn get_video(&self, profile: ProfileId, id: &str) -> CoreResult<Video> {
        let sql = format!(
            "SELECT {} FROM videos v WHERE v.profile_id = ?1 AND v.id = ?2",
            Self::VIDEO_COLS
        );
        self.conn
            .query_row(&sql, params![profile, id], Self::video_row)
            .optional()?
            .ok_or_else(|| CoreError::NotFound(format!("video {id}")))
    }

    fn video_filter(q: &VideoQuery) -> (String, Vec<Box<dyn rusqlite::ToSql>>) {
        let mut sql = String::from(" FROM videos v WHERE v.profile_id = ?1");
        let mut args: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
        if let Some(s) = &q.search {
            args.push(Box::new(format!(
                "%{}%",
                s.replace('%', "\\%").replace('_', "\\_")
            )));
            sql += &format!(
                " AND (v.title LIKE ?{0} ESCAPE '\\' OR v.description LIKE ?{0} ESCAPE '\\')",
                args.len() + 1
            );
        }
        if let Some(vis) = q.visibility {
            args.push(Box::new(vis.as_str()));
            sql += &format!(" AND v.visibility = ?{}", args.len() + 1);
        }
        if let Some(f) = q.folder_id {
            args.push(Box::new(f));
            sql += &format!(
                " AND v.id IN (SELECT video_id FROM folder_videos WHERE folder_id = ?{})",
                args.len() + 1
            );
        }
        if q.unfiled {
            sql += " AND v.id NOT IN (SELECT fv.video_id FROM folder_videos fv JOIN folders f ON f.id = fv.folder_id WHERE f.profile_id = ?1)";
        }
        (sql, args)
    }

    pub fn list_videos(&self, profile: ProfileId, q: &VideoQuery) -> CoreResult<Vec<Video>> {
        let (filter, args) = Self::video_filter(q);
        let order = match q.sort {
            VideoSort::PublishedDesc => "v.published_at DESC, v.id",
            VideoSort::PublishedAsc => "v.published_at ASC, v.id",
            VideoSort::TitleAsc => "v.title COLLATE NOCASE ASC, v.id",
            VideoSort::TitleDesc => "v.title COLLATE NOCASE DESC, v.id",
            VideoSort::ViewsDesc => "v.view_count DESC, v.id",
        };
        let limit = if q.limit == 0 { -1 } else { q.limit as i64 };
        let sql = format!(
            "SELECT {}{filter} ORDER BY {order} LIMIT {limit} OFFSET {}",
            Self::VIDEO_COLS,
            q.offset
        );
        let mut all: Vec<&dyn rusqlite::ToSql> = vec![&profile];
        all.extend(args.iter().map(|a| a.as_ref()));
        let mut st = self.conn.prepare(&sql)?;
        Ok(st
            .query_map(all.as_slice(), Self::video_row)?
            .collect::<Result<_, _>>()?)
    }

    pub fn count_videos(&self, profile: ProfileId, q: &VideoQuery) -> CoreResult<u64> {
        let (filter, args) = Self::video_filter(q);
        let mut all: Vec<&dyn rusqlite::ToSql> = vec![&profile];
        all.extend(args.iter().map(|a| a.as_ref()));
        let n: i64 =
            self.conn
                .query_row(&format!("SELECT COUNT(*){filter}"), all.as_slice(), |r| {
                    r.get(0)
                })?;
        Ok(n as u64)
    }

    pub fn delete_video(&self, profile: ProfileId, id: &str) -> CoreResult<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM playlist_mirror WHERE video_id = ?2 AND folder_id IN
             (SELECT id FROM folders WHERE profile_id = ?1)",
            params![profile, id],
        )?;
        tx.execute(
            "DELETE FROM folder_videos WHERE video_id = ?2 AND folder_id IN
             (SELECT id FROM folders WHERE profile_id = ?1)",
            params![profile, id],
        )?;
        let n = tx.execute(
            "DELETE FROM videos WHERE profile_id = ?1 AND id = ?2",
            params![profile, id],
        )?;
        tx.commit()?;
        Self::expect_one(n, || format!("video {id}"))
    }

    // Video identity

    pub fn record_fingerprint(
        &self,
        profile: ProfileId,
        fingerprint: &str,
        content_id: &str,
    ) -> CoreResult<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO fingerprints (profile_id, fingerprint, content_id)
             VALUES (?1, ?2, ?3)",
            params![profile, fingerprint, content_id],
        )?;
        Ok(())
    }

    pub fn content_ids_for_fingerprint(
        &self,
        profile: ProfileId,
        fingerprint: &str,
    ) -> CoreResult<Vec<String>> {
        let mut st = self.conn.prepare(
            "SELECT content_id FROM fingerprints WHERE profile_id = ?1 AND fingerprint = ?2",
        )?;
        Ok(st
            .query_map(params![profile, fingerprint], |r| r.get(0))?
            .collect::<Result<_, _>>()?)
    }

    /// Video carrying `content_id`: a cached channel video first, else a job that created one.
    pub fn video_for_content_id(
        &self,
        profile: ProfileId,
        content_id: &str,
        exclude_job: Option<JobId>,
    ) -> CoreResult<Option<VideoId>> {
        let cached: Option<VideoId> = self
            .conn
            .query_row(
                "SELECT id FROM videos WHERE profile_id = ?1 AND content_id = ?2 ORDER BY id LIMIT 1",
                params![profile, content_id],
                |r| r.get(0),
            )
            .optional()?;
        if cached.is_some() {
            return Ok(cached);
        }
        Ok(self
            .conn
            .query_row(
                "SELECT video_id FROM upload_jobs WHERE profile_id = ?1 AND content_id = ?2
                 AND video_id IS NOT NULL AND state NOT IN ('failed', 'cancelled')
                 AND id != ?3 ORDER BY id LIMIT 1",
                params![profile, content_id, exclude_job.unwrap_or(-1)],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Whether some channel video has a content id that no local fingerprint points to
    /// (e.g. after a reinstall), so a fingerprint miss still needs the full hash.
    pub fn has_unfingerprinted_ids(&self, profile: ProfileId) -> CoreResult<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM videos v WHERE v.profile_id = ?1
             AND v.content_id IS NOT NULL AND NOT EXISTS (SELECT 1 FROM fingerprints f
             WHERE f.profile_id = ?1 AND f.content_id = v.content_id))",
            [profile],
            |r| r.get(0),
        )?)
    }

    // Upload jobs

    pub fn create_job(&self, j: &NewUploadJob) -> CoreResult<UploadJob> {
        let at = now();
        self.conn.execute(
            "INSERT INTO upload_jobs (profile_id, path, title, description, visibility, folder_id,
             state, delete_local_after, created_at, updated_at, local_duration_secs, made_for_kids)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, ?10, ?11)",
            params![
                j.profile_id,
                j.path,
                j.title,
                j.description,
                j.visibility.as_str(),
                j.folder_id,
                UploadState::Queued.as_str(),
                j.delete_local_after,
                at,
                j.local_duration_secs,
                j.made_for_kids
            ],
        )?;
        self.get_job(self.conn.last_insert_rowid())
    }

    const JOB_COLS: &'static str =
        "id, profile_id, path, title, description, visibility, folder_id,
        state, video_id, delete_local_after, local_deleted, attempts, error, created_at, updated_at,
        file_size, upload_offset, upload_session, next_attempt_at, resume_state, verified_at,
        local_duration_secs, processing_started_at, made_for_kids, fingerprint, content_id, linked";

    fn job_row(r: &Row) -> rusqlite::Result<UploadJob> {
        let state: String = r.get(7)?;
        Ok(UploadJob {
            id: r.get(0)?,
            profile_id: r.get(1)?,
            path: r.get(2)?,
            title: r.get(3)?,
            description: r.get(4)?,
            visibility: parse_visibility(r.get(5)?),
            folder_id: r.get(6)?,
            state: UploadState::parse(&state).unwrap_or(UploadState::Failed),
            video_id: r.get(8)?,
            delete_local_after: r.get(9)?,
            local_deleted: r.get(10)?,
            attempts: r.get(11)?,
            error: r.get(12)?,
            created_at: r.get(13)?,
            updated_at: r.get(14)?,
            file_size: r.get::<_, Option<i64>>(15)?.map(|v| v as u64),
            upload_offset: r.get::<_, i64>(16)? as u64,
            upload_session: r.get(17)?,
            next_attempt_at: r.get(18)?,
            resume_state: r
                .get::<_, Option<String>>(19)?
                .and_then(|s| UploadState::parse(&s)),
            verified_at: r.get(20)?,
            local_duration_secs: r.get(21)?,
            processing_started_at: r.get(22)?,
            made_for_kids: r.get(23)?,
            fingerprint: r.get(24)?,
            content_id: r.get(25)?,
            linked: r.get(26)?,
        })
    }

    pub fn get_job(&self, id: JobId) -> CoreResult<UploadJob> {
        let sql = format!("SELECT {} FROM upload_jobs WHERE id = ?1", Self::JOB_COLS);
        self.conn
            .query_row(&sql, [id], Self::job_row)
            .optional()?
            .ok_or_else(|| CoreError::NotFound(format!("job {id}")))
    }

    pub fn list_jobs(
        &self,
        profile: ProfileId,
        state: Option<UploadState>,
    ) -> CoreResult<Vec<UploadJob>> {
        let sql = format!(
            "SELECT {} FROM upload_jobs WHERE profile_id = ?1 AND (?2 IS NULL OR state = ?2) ORDER BY id",
            Self::JOB_COLS
        );
        let mut st = self.conn.prepare(&sql)?;
        Ok(st
            .query_map(params![profile, state.map(|s| s.as_str())], Self::job_row)?
            .collect::<Result<_, _>>()?)
    }

    pub fn update_job(&self, j: &UploadJob) -> CoreResult<UploadJob> {
        let n = self.conn.execute(
            "UPDATE upload_jobs SET path = ?2, title = ?3, description = ?4, visibility = ?5,
             folder_id = ?6, state = ?7, video_id = ?8, delete_local_after = ?9, local_deleted = ?10,
             attempts = ?11, error = ?12, updated_at = ?13, file_size = ?14, upload_offset = ?15,
             upload_session = ?16, next_attempt_at = ?17, resume_state = ?18, verified_at = ?19,
             local_duration_secs = ?20, processing_started_at = ?21, made_for_kids = ?22,
             fingerprint = ?23, content_id = ?24, linked = ?25
             WHERE id = ?1",
            params![
                j.id,
                j.path,
                j.title,
                j.description,
                j.visibility.as_str(),
                j.folder_id,
                j.state.as_str(),
                j.video_id,
                j.delete_local_after,
                j.local_deleted,
                j.attempts,
                j.error,
                now(),
                j.file_size.map(|v| v as i64),
                j.upload_offset as i64,
                j.upload_session,
                j.next_attempt_at,
                j.resume_state.map(|s| s.as_str()),
                j.verified_at,
                j.local_duration_secs,
                j.processing_started_at,
                j.made_for_kids,
                j.fingerprint,
                j.content_id,
                j.linked
            ],
        )?;
        Self::expect_one(n, || format!("job {}", j.id))?;
        self.get_job(j.id)
    }

    pub fn set_job_state(
        &self,
        id: JobId,
        state: UploadState,
        error: Option<&str>,
    ) -> CoreResult<()> {
        let n = self.conn.execute(
            "UPDATE upload_jobs SET state = ?2, error = ?3, updated_at = ?4 WHERE id = ?1",
            params![id, state.as_str(), error, now()],
        )?;
        Self::expect_one(n, || format!("job {id}"))
    }

    pub fn delete_job(&self, id: JobId) -> CoreResult<()> {
        let n = self
            .conn
            .execute("DELETE FROM upload_jobs WHERE id = ?1", [id])?;
        Self::expect_one(n, || format!("job {id}"))
    }

    // Job events

    pub fn load_rate_state(&self, profile: ProfileId) -> CoreResult<Option<RateSnapshot>> {
        Ok(self
            .conn
            .query_row(
                "SELECT utc_day, upload_count, blocked_until FROM rate_state WHERE profile_id = ?1",
                params![profile],
                |r| {
                    Ok(RateSnapshot {
                        day: r.get(0)?,
                        uploads: r.get(1)?,
                        blocked_until: r.get(2)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn save_rate_state(&self, profile: ProfileId, snap: &RateSnapshot) -> CoreResult<()> {
        self.conn.execute(
            "INSERT INTO rate_state (profile_id, utc_day, upload_count, blocked_until)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(profile_id) DO UPDATE SET utc_day = ?2, upload_count = ?3, blocked_until = ?4",
            params![profile, snap.day, snap.uploads, snap.blocked_until],
        )?;
        Ok(())
    }

    pub fn load_queue_pause(&self, profile: ProfileId) -> CoreResult<QueuePause> {
        Ok(self
            .conn
            .query_row(
                "SELECT queue_paused, pause_reason FROM rate_state WHERE profile_id = ?1",
                params![profile],
                |r| {
                    Ok(QueuePause {
                        paused: r.get(0)?,
                        reason: r.get(1)?,
                    })
                },
            )
            .optional()?
            .unwrap_or_default())
    }

    pub fn save_queue_pause(&self, profile: ProfileId, pause: &QueuePause) -> CoreResult<()> {
        self.conn.execute(
            "INSERT INTO rate_state (profile_id, queue_paused, pause_reason) VALUES (?1, ?2, ?3)
             ON CONFLICT(profile_id) DO UPDATE SET queue_paused = ?2, pause_reason = ?3",
            params![profile, pause.paused, pause.reason],
        )?;
        Ok(())
    }

    pub fn add_job_event(&self, job: JobId, kind: &str, message: &str) -> CoreResult<JobEvent> {
        let at = now();
        self.conn.execute(
            "INSERT INTO job_events (job_id, at, kind, message) VALUES (?1, ?2, ?3, ?4)",
            params![job, at, kind, message],
        )?;
        Ok(JobEvent {
            id: self.conn.last_insert_rowid(),
            job_id: job,
            at,
            kind: kind.into(),
            message: message.into(),
        })
    }

    pub fn list_job_events(&self, job: JobId) -> CoreResult<Vec<JobEvent>> {
        let mut st = self.conn.prepare(
            "SELECT id, job_id, at, kind, message FROM job_events WHERE job_id = ?1 ORDER BY id",
        )?;
        Ok(st
            .query_map([job], |r| {
                Ok(JobEvent {
                    id: r.get(0)?,
                    job_id: r.get(1)?,
                    at: r.get(2)?,
                    kind: r.get(3)?,
                    message: r.get(4)?,
                })
            })?
            .collect::<Result<_, _>>()?)
    }
}

#[cfg(test)]
mod settings_tests {
    use super::*;
    use crate::settings::{BackendMode, Settings};

    #[test]
    fn settings_persist_and_default() {
        let dir = std::env::temp_dir().join(format!("driveyt-settings-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("s.db");
        let _ = std::fs::remove_file(&path);
        {
            let mut st = Store::open(&path).unwrap();
            assert_eq!(st.load_settings().unwrap(), Settings::default());
            let s = Settings {
                backend: BackendMode::Webview,
                max_concurrent: 5,
                ..Default::default()
            };
            st.save_settings(&s).unwrap();
            let bad = Settings {
                max_concurrent: 0,
                ..Default::default()
            };
            assert!(st.save_settings(&bad).is_err());
        }
        let st = Store::open(&path).unwrap();
        let s = st.load_settings().unwrap();
        assert_eq!(s.backend, BackendMode::Webview);
        assert_eq!(s.max_concurrent, 5);
        assert_eq!(s.default_visibility, crate::models::Visibility::Unlisted);
        assert!(s.default_title_from_filename);
        let upl = Settings {
            default_visibility: crate::models::Visibility::Private,
            default_made_for_kids: true,
            delete_local_default: true,
            default_title_from_filename: false,
            default_folder_id: Some(4),
            ..s.clone()
        };
        drop(st);
        {
            let mut st = Store::open(&path).unwrap();
            st.save_settings(&upl).unwrap();
        }
        let st = Store::open(&path).unwrap();
        assert_eq!(st.load_settings().unwrap(), upl);
        drop(st);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (Store, ProfileId) {
        let s = Store::open_in_memory().unwrap();
        let p = s.create_profile("main", Some("UC1")).unwrap();
        (s, p.id)
    }

    fn video(id: &str, title: &str, published: i64, views: u64, vis: Visibility) -> Video {
        Video {
            id: id.into(),
            title: title.into(),
            visibility: vis,
            published_at: Some(published),
            view_count: Some(views),
            ..Default::default()
        }
    }

    #[test]
    fn migrations_are_idempotent() {
        let dir = std::env::temp_dir().join(format!("driveyt-store-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&dir);
        {
            let s = Store::open(&dir).unwrap();
            assert_eq!(s.schema_version().unwrap(), MIGRATIONS.len() as u32);
            s.create_profile("a", None).unwrap();
        }
        let s = Store::open(&dir).unwrap();
        assert_eq!(s.list_profiles().unwrap().len(), 1);
        drop(s);
        for ext in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{ext}", dir.display()));
        }
    }

    #[test]
    fn profile_crud() {
        let (s, id) = setup();
        let mut p = s.get_profile(id).unwrap();
        p.name = "renamed".into();
        p.browser_profile_dir = Some("C:/p".into());
        s.update_profile(&p).unwrap();
        assert_eq!(s.get_profile(id).unwrap(), p);
        s.delete_profile(id).unwrap();
        assert!(matches!(s.get_profile(id), Err(CoreError::NotFound(_))));
    }

    #[test]
    fn folder_tree_ops() {
        let (s, p) = setup();
        let a = s.create_folder(p, None, "A").unwrap();
        let b = s.create_folder(p, Some(a.id), "B").unwrap();
        let c = s.create_folder(p, Some(b.id), "C").unwrap();
        assert!(matches!(
            s.create_folder(p, None, "a"),
            Err(CoreError::Invalid(_))
        ));
        assert!(matches!(
            s.create_folder(p, None, "  "),
            Err(CoreError::Invalid(_))
        ));
        assert!(matches!(
            s.move_folder(a.id, Some(c.id)),
            Err(CoreError::Invalid(_))
        ));
        assert!(matches!(
            s.move_folder(a.id, Some(a.id)),
            Err(CoreError::Invalid(_))
        ));
        s.move_folder(c.id, None).unwrap();
        assert_eq!(s.list_child_folders(p, None).unwrap().len(), 2);
        s.rename_folder(c.id, "Z").unwrap();
        assert_eq!(s.get_folder(c.id).unwrap().name, "Z");
        s.set_folder_playlist(a.id, Some("PL1")).unwrap();
        assert_eq!(
            s.get_folder(a.id).unwrap().playlist_id.as_deref(),
            Some("PL1")
        );
        s.delete_folder(a.id).unwrap();
        assert!(s.get_folder(b.id).is_err());
        assert_eq!(s.list_folders(p).unwrap().len(), 1);
    }

    #[test]
    fn folder_auto_delete_inherits() {
        let (s, p) = setup();
        let a = s.create_folder(p, None, "A").unwrap();
        let b = s.create_folder(p, Some(a.id), "B").unwrap();
        let c = s.create_folder(p, Some(b.id), "C").unwrap();
        assert!(!s.folder_auto_delete(c.id).unwrap());
        s.set_folder_auto_delete(a.id, Some(true)).unwrap();
        assert!(s.folder_auto_delete(c.id).unwrap());
        s.set_folder_auto_delete(b.id, Some(false)).unwrap();
        assert!(!s.folder_auto_delete(c.id).unwrap());
        assert!(s.folder_auto_delete(a.id).unwrap());
        s.set_folder_auto_delete(b.id, None).unwrap();
        assert_eq!(s.folder_auto_delete_setting(b.id).unwrap(), None);
        assert!(s.folder_auto_delete(c.id).unwrap());
        assert!(s.set_folder_auto_delete(999, Some(true)).is_err());
    }

    #[test]
    fn folders_are_scoped_per_profile() {
        let (s, p) = setup();
        let q = s.create_profile("other", None).unwrap().id;
        let a = s.create_folder(p, None, "A").unwrap();
        assert!(s.create_folder(q, Some(a.id), "X").is_err());
        s.create_folder(q, None, "A").unwrap();
        assert_eq!(s.list_folders(q).unwrap().len(), 1);
    }

    #[test]
    fn membership_and_video_queries() {
        let (s, p) = setup();
        s.upsert_videos(
            p,
            &[
                video("v1", "Alpha", 10, 5, Visibility::Public),
                video("v2", "beta 100%", 30, 50, Visibility::Private),
                video("v3", "Gamma", 20, 1, Visibility::Public),
            ],
        )
        .unwrap();
        let mut upd = video("v1", "Alpha 2", 10, 7, Visibility::Unlisted);
        upd.duration_secs = Some(61);
        s.upsert_videos(p, &[upd.clone()]).unwrap();
        assert_eq!(s.get_video(p, "v1").unwrap(), upd);

        let f = s.create_folder(p, None, "F").unwrap();
        let g = s.create_folder(p, None, "G").unwrap();
        s.add_to_folder(f.id, "v1").unwrap();
        s.add_to_folder(f.id, "v1").unwrap();
        s.add_to_folder(f.id, "v3").unwrap();
        assert_eq!(s.folder_video_ids(f.id).unwrap().len(), 2);
        s.move_video("v3", f.id, g.id).unwrap();
        assert_eq!(s.folders_of_video(p, "v3").unwrap(), vec![g.id]);

        let ids = |q: &VideoQuery| -> Vec<String> {
            s.list_videos(p, q)
                .unwrap()
                .into_iter()
                .map(|v| v.id)
                .collect()
        };
        assert_eq!(ids(&VideoQuery::default()), ["v2", "v3", "v1"]);
        assert_eq!(
            ids(&VideoQuery {
                sort: VideoSort::TitleAsc,
                ..Default::default()
            }),
            ["v1", "v2", "v3"]
        );
        assert_eq!(
            ids(&VideoQuery {
                sort: VideoSort::ViewsDesc,
                limit: 2,
                offset: 1,
                ..Default::default()
            }),
            ["v1", "v3"]
        );
        assert_eq!(
            ids(&VideoQuery {
                search: Some("100%".into()),
                ..Default::default()
            }),
            ["v2"]
        );
        assert_eq!(
            ids(&VideoQuery {
                search: Some("0%".into()),
                ..Default::default()
            }),
            ["v2"]
        );
        assert_eq!(
            ids(&VideoQuery {
                visibility: Some(Visibility::Public),
                ..Default::default()
            }),
            ["v3"]
        );
        assert_eq!(
            ids(&VideoQuery {
                folder_id: Some(f.id),
                ..Default::default()
            }),
            ["v1"]
        );
        assert_eq!(
            s.count_videos(
                p,
                &VideoQuery {
                    search: Some("a".into()),
                    ..Default::default()
                }
            )
            .unwrap(),
            3
        );

        s.delete_video(p, "v3").unwrap();
        assert!(s.folder_video_ids(g.id).unwrap().is_empty());
        assert_eq!(s.count_videos(p, &VideoQuery::default()).unwrap(), 2);
    }

    #[test]
    fn upload_jobs_and_events() {
        let (s, p) = setup();
        let f = s.create_folder(p, None, "F").unwrap();
        let mut j = s
            .create_job(&NewUploadJob {
                profile_id: p,
                path: "C:/v.mp4".into(),
                title: "v".into(),
                description: String::new(),
                visibility: Visibility::Unlisted,
                made_for_kids: false,
                folder_id: Some(f.id),
                delete_local_after: true,
                local_duration_secs: None,
            })
            .unwrap();
        assert_eq!(j.state, UploadState::Queued);
        assert_eq!(s.list_jobs(p, Some(UploadState::Queued)).unwrap().len(), 1);

        j.state = UploadState::Processing;
        j.video_id = Some("vid".into());
        j.attempts = 1;
        let j = s.update_job(&j).unwrap();
        assert_eq!(s.get_job(j.id).unwrap(), j);
        s.set_job_state(j.id, UploadState::Failed, Some("boom"))
            .unwrap();
        assert_eq!(s.get_job(j.id).unwrap().error.as_deref(), Some("boom"));
        assert!(
            s.list_jobs(p, Some(UploadState::Queued))
                .unwrap()
                .is_empty()
        );
        assert_eq!(s.list_jobs(p, None).unwrap().len(), 1);

        s.add_job_event(j.id, "state", "uploading").unwrap();
        s.add_job_event(j.id, "error", "boom").unwrap();
        let ev = s.list_job_events(j.id).unwrap();
        assert_eq!(
            ev.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(),
            ["state", "error"]
        );

        s.delete_folder(f.id).unwrap();
        assert_eq!(s.get_job(j.id).unwrap().folder_id, None);
        s.delete_job(j.id).unwrap();
        assert!(s.list_job_events(j.id).unwrap().is_empty());
    }

    #[test]
    fn rate_state_and_pause_persist() {
        let (s, p) = setup();
        assert_eq!(s.load_rate_state(p).unwrap(), None);
        assert_eq!(s.load_queue_pause(p).unwrap(), QueuePause::default());
        let snap = RateSnapshot {
            day: 3,
            uploads: 7,
            blocked_until: Some(4 * 86_400),
        };
        s.save_rate_state(p, &snap).unwrap();
        let pause = QueuePause {
            paused: true,
            reason: Some("x".into()),
        };
        s.save_queue_pause(p, &pause).unwrap();
        assert_eq!(s.load_rate_state(p).unwrap(), Some(snap));
        assert_eq!(s.load_queue_pause(p).unwrap(), pause);
        let snap2 = RateSnapshot {
            day: 4,
            uploads: 1,
            blocked_until: None,
        };
        s.save_rate_state(p, &snap2).unwrap();
        assert_eq!(s.load_rate_state(p).unwrap(), Some(snap2));
        assert_eq!(s.load_queue_pause(p).unwrap(), pause);
    }
}
