use rusqlite::{OptionalExtension, Row, params};

use super::{Store, now, parse_visibility};
use crate::error::{CoreError, CoreResult};
use crate::models::*;

const WATCH_COLS: &str = "id, profile_id, path, folder_id, parent_folder_id, visibility,
    made_for_kids, title_from_filename, delete_local_after, paused, created_at, pending_confirm, bulk_approved";

const FILE_COLS: &str =
    "id, watch_id, rel_path, size, mtime, enqueued, job_id, video_id, last_state";

fn watch_row(r: &Row) -> rusqlite::Result<WatchedFolder> {
    Ok(WatchedFolder {
        id: r.get(0)?,
        profile_id: r.get(1)?,
        path: r.get(2)?,
        folder_id: r.get(3)?,
        options: WatchOptions {
            parent_folder_id: r.get(4)?,
            visibility: parse_visibility(r.get(5)?),
            made_for_kids: r.get(6)?,
            title_from_filename: r.get(7)?,
            delete_local_after: r.get(8)?,
        },
        paused: r.get(9)?,
        created_at: r.get(10)?,
        pending_confirm: r.get::<_, i64>(11)?.max(0) as usize,
        bulk_approved: r.get(12)?,
    })
}

fn file_row(r: &Row) -> rusqlite::Result<WatchFile> {
    Ok(WatchFile {
        id: r.get(0)?,
        watch_id: r.get(1)?,
        rel_path: r.get(2)?,
        size: r.get::<_, i64>(3)? as u64,
        mtime: r.get(4)?,
        enqueued: r.get(5)?,
        job_id: r.get(6)?,
        video_id: r.get(7)?,
        last_state: r
            .get::<_, Option<String>>(8)?
            .and_then(|s| UploadState::parse(&s)),
    })
}

impl Store {
    pub fn create_watch(
        &self,
        profile: ProfileId,
        path: &str,
        folder_id: Option<FolderId>,
        o: &WatchOptions,
    ) -> CoreResult<WatchedFolder> {
        let exists: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM watched_folders WHERE profile_id = ?1 AND path = ?2 COLLATE NOCASE)",
            params![profile, path],
            |r| r.get(0),
        )?;
        if exists {
            return Err(CoreError::Invalid(format!("{path} is already watched")));
        }
        self.conn.execute(
            "INSERT INTO watched_folders (profile_id, path, folder_id, parent_folder_id, visibility,
             made_for_kids, title_from_filename, delete_local_after, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                profile,
                path,
                folder_id,
                o.parent_folder_id,
                o.visibility.as_str(),
                o.made_for_kids,
                o.title_from_filename,
                o.delete_local_after,
                now()
            ],
        )?;
        self.get_watch(self.conn.last_insert_rowid())
    }

    pub fn get_watch(&self, id: WatchId) -> CoreResult<WatchedFolder> {
        let sql = format!("SELECT {WATCH_COLS} FROM watched_folders WHERE id = ?1");
        self.conn
            .query_row(&sql, [id], watch_row)
            .optional()?
            .ok_or_else(|| CoreError::NotFound(format!("watched folder {id}")))
    }

    pub fn list_watches(&self, profile: ProfileId) -> CoreResult<Vec<WatchedFolder>> {
        let sql =
            format!("SELECT {WATCH_COLS} FROM watched_folders WHERE profile_id = ?1 ORDER BY id");
        let mut st = self.conn.prepare(&sql)?;
        Ok(st
            .query_map([profile], watch_row)?
            .collect::<Result<_, _>>()?)
    }

    pub fn update_watch(&self, w: &WatchedFolder) -> CoreResult<()> {
        self.conn.execute(
            "UPDATE watched_folders SET folder_id = ?2, parent_folder_id = ?3, visibility = ?4,
             made_for_kids = ?5, title_from_filename = ?6, delete_local_after = ?7, paused = ?8,
             pending_confirm = ?9, bulk_approved = ?10 WHERE id = ?1",
            params![
                w.id,
                w.folder_id,
                w.options.parent_folder_id,
                w.options.visibility.as_str(),
                w.options.made_for_kids,
                w.options.title_from_filename,
                w.options.delete_local_after,
                w.paused,
                w.pending_confirm as i64,
                w.bulk_approved
            ],
        )?;
        Ok(())
    }

    /// Runs `f` in one transaction; committed only when it succeeds.
    pub fn in_tx<T>(&self, f: impl FnOnce(&Store) -> CoreResult<T>) -> CoreResult<T> {
        let tx = self.conn.unchecked_transaction()?;
        let out = f(self)?;
        tx.commit()?;
        Ok(out)
    }

    pub fn delete_watch(&self, id: WatchId) -> CoreResult<()> {
        self.conn
            .execute("DELETE FROM watched_folders WHERE id = ?1", [id])?;
        Ok(())
    }

    pub fn list_watch_files(&self, watch: WatchId) -> CoreResult<Vec<WatchFile>> {
        let sql =
            format!("SELECT {FILE_COLS} FROM watch_files WHERE watch_id = ?1 ORDER BY rel_path");
        let mut st = self.conn.prepare(&sql)?;
        Ok(st.query_map([watch], file_row)?.collect::<Result<_, _>>()?)
    }

    /// Inserts when `id` is 0, otherwise updates; returns the stored row.
    pub fn save_watch_file(&self, f: &WatchFile) -> CoreResult<WatchFile> {
        let state = f.last_state.map(|s| s.as_str());
        let id = if f.id == 0 {
            self.conn.execute(
                "INSERT INTO watch_files (watch_id, rel_path, size, mtime, enqueued, job_id,
                 video_id, last_state, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    f.watch_id,
                    f.rel_path,
                    f.size as i64,
                    f.mtime,
                    f.enqueued,
                    f.job_id,
                    f.video_id,
                    state,
                    now()
                ],
            )?;
            self.conn.last_insert_rowid()
        } else {
            self.conn.execute(
                "UPDATE watch_files SET size = ?2, mtime = ?3, enqueued = ?4, job_id = ?5,
                 video_id = ?6, last_state = ?7, updated_at = ?8 WHERE id = ?1",
                params![
                    f.id,
                    f.size as i64,
                    f.mtime,
                    f.enqueued,
                    f.job_id,
                    f.video_id,
                    state,
                    now()
                ],
            )?;
            f.id
        };
        let sql = format!("SELECT {FILE_COLS} FROM watch_files WHERE id = ?1");
        Ok(self.conn.query_row(&sql, [id], file_row)?)
    }
}
