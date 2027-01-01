use std::collections::HashMap;

use rusqlite::{OptionalExtension, params};

use super::Store;
use crate::error::CoreResult;
use crate::folder_index::{decode_key, encode_key};
use crate::models::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexPlaylist {
    pub part: usize,
    pub playlist_id: String,
    pub description: Option<String>,
}

impl Store {
    pub(super) fn assign_missing_folder_keys(&self) -> CoreResult<()> {
        let missing: Vec<(ProfileId, FolderId)> = {
            let mut st = self
                .conn
                .prepare("SELECT profile_id, id FROM folders WHERE key IS NULL ORDER BY id")?;
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?
        };
        for (p, id) in missing {
            self.assign_folder_key(p, id)?;
        }
        Ok(())
    }

    pub(super) fn assign_folder_key(&self, profile: ProfileId, id: FolderId) -> CoreResult<()> {
        let n = self.next_folder_key(profile)?;
        self.conn.execute(
            "UPDATE folders SET key = ?2 WHERE id = ?1",
            params![id, encode_key(n)],
        )?;
        self.conn.execute(
            "UPDATE profiles SET next_folder_key = ?2 WHERE id = ?1",
            params![profile, (n + 1) as i64],
        )?;
        Ok(())
    }

    pub fn next_folder_key(&self, profile: ProfileId) -> CoreResult<u64> {
        let n: i64 = self.conn.query_row(
            "SELECT next_folder_key FROM profiles WHERE id = ?1",
            [profile],
            |r| r.get(0),
        )?;
        Ok(n as u64)
    }

    /// Recreates a folder from the channel index with its permanent key.
    pub fn create_folder_with_key(
        &self,
        profile: ProfileId,
        parent: Option<FolderId>,
        name: &str,
        key: &str,
    ) -> CoreResult<Folder> {
        let n = decode_key(key)
            .ok_or_else(|| crate::error::CoreError::Invalid(format!("bad folder key '{key}'")))?;
        let base = Self::check_name(name).unwrap_or("Folder").to_string();
        let mut name = base.clone();
        let mut i = 2;
        while self
            .check_sibling_free(profile, parent, &name, None)
            .is_err()
        {
            name = format!("{base} ({i})");
            i += 1;
        }
        self.conn.execute(
            "INSERT INTO folders (profile_id, parent_id, name, key) VALUES (?1, ?2, ?3, ?4)",
            params![profile, parent, name, key],
        )?;
        let id = self.conn.last_insert_rowid();
        self.conn.execute(
            "UPDATE profiles SET next_folder_key = MAX(next_folder_key, ?2) WHERE id = ?1",
            params![profile, (n + 1) as i64],
        )?;
        self.get_folder(id)
    }

    pub fn folder_keys(&self, profile: ProfileId) -> CoreResult<HashMap<FolderId, String>> {
        let mut st = self
            .conn
            .prepare("SELECT id, key FROM folders WHERE profile_id = ?1 AND key IS NOT NULL")?;
        let rows = st
            .query_map([profile], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }

    pub fn mark_index_dirty(&self, profile: ProfileId, at: Timestamp) -> CoreResult<()> {
        self.conn.execute(
            "UPDATE profiles SET index_dirty_at = ?2 WHERE id = ?1",
            params![profile, at],
        )?;
        Ok(())
    }

    pub fn clear_index_dirty(&self, profile: ProfileId) -> CoreResult<()> {
        self.conn.execute(
            "UPDATE profiles SET index_dirty_at = NULL WHERE id = ?1",
            [profile],
        )?;
        Ok(())
    }

    pub fn index_dirty_at(&self, profile: ProfileId) -> CoreResult<Option<Timestamp>> {
        Ok(self
            .conn
            .query_row(
                "SELECT index_dirty_at FROM profiles WHERE id = ?1",
                [profile],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
    }

    pub fn index_playlists(&self, profile: ProfileId) -> CoreResult<Vec<IndexPlaylist>> {
        let mut st = self.conn.prepare(
            "SELECT part, playlist_id, description FROM index_playlists
             WHERE profile_id = ?1 ORDER BY part",
        )?;
        let rows = st
            .query_map([profile], |r| {
                Ok(IndexPlaylist {
                    part: r.get::<_, i64>(0)? as usize,
                    playlist_id: r.get(1)?,
                    description: r.get(2)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }

    pub fn set_index_playlists(
        &self,
        profile: ProfileId,
        list: &[IndexPlaylist],
    ) -> CoreResult<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM index_playlists WHERE profile_id = ?1",
            [profile],
        )?;
        for p in list {
            tx.execute(
                "INSERT INTO index_playlists (profile_id, part, playlist_id, description)
                 VALUES (?1, ?2, ?3, ?4)",
                params![profile, p.part as i64, p.playlist_id, p.description],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Queues marker saves; re-queuing a pending video bumps its sequence so it is saved again.
    pub fn queue_markers(&self, profile: ProfileId, videos: &[VideoId]) -> CoreResult<()> {
        for v in videos {
            self.conn.execute(
                "INSERT INTO marker_pending (profile_id, video_id, queued_at)
                 VALUES (?1, ?2, (SELECT COALESCE(MAX(queued_at), 0) + 1 FROM marker_pending))
                 ON CONFLICT(profile_id, video_id) DO UPDATE SET queued_at = excluded.queued_at",
                params![profile, v],
            )?;
        }
        Ok(())
    }

    /// Oldest pending marker saves as (video, sequence).
    pub fn pending_markers(
        &self,
        profile: ProfileId,
        limit: u32,
    ) -> CoreResult<Vec<(VideoId, i64)>> {
        let mut st = self.conn.prepare(
            "SELECT video_id, queued_at FROM marker_pending WHERE profile_id = ?1
             ORDER BY queued_at LIMIT ?2",
        )?;
        let rows = st
            .query_map(params![profile, limit], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }

    pub fn pending_marker_count(&self, profile: ProfileId) -> CoreResult<u64> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM marker_pending WHERE profile_id = ?1",
            [profile],
            |r| r.get(0),
        )?;
        Ok(n as u64)
    }

    pub fn is_marker_pending(&self, profile: ProfileId, video: &str) -> CoreResult<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM marker_pending WHERE profile_id = ?1 AND video_id = ?2)",
            params![profile, video],
            |r| r.get(0),
        )?)
    }

    /// Drops the pending save unless it was re-queued after `seq`.
    pub fn finish_marker(&self, profile: ProfileId, video: &str, seq: i64) -> CoreResult<()> {
        self.conn.execute(
            "DELETE FROM marker_pending WHERE profile_id = ?1 AND video_id = ?2 AND queued_at <= ?3",
            params![profile, video, seq],
        )?;
        Ok(())
    }

    /// Replaces the video's memberships with `folders`.
    pub fn set_video_folders(
        &self,
        profile: ProfileId,
        video: &str,
        folders: &[FolderId],
    ) -> CoreResult<()> {
        let current = self.folders_of_video(profile, video)?;
        for f in current.iter().filter(|f| !folders.contains(f)) {
            self.remove_from_folder(*f, video)?;
        }
        for f in folders.iter().filter(|f| !current.contains(f)) {
            self.add_to_folder(*f, video)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_monotonic_and_never_reused() {
        let s = Store::open_in_memory().unwrap();
        let p = s.create_profile("p", None).unwrap().id;
        let a = s.create_folder(p, None, "A").unwrap();
        let b = s.create_folder(p, Some(a.id), "B").unwrap();
        let keys = s.folder_keys(p).unwrap();
        assert_eq!(keys[&a.id], "0");
        assert_eq!(keys[&b.id], "1");
        s.delete_folder(b.id).unwrap();
        let c = s.create_folder(p, None, "C").unwrap();
        assert_eq!(s.folder_keys(p).unwrap()[&c.id], "2");
        let d = s.create_folder_with_key(p, None, "A", "z").unwrap();
        assert_eq!(d.name, "A (2)");
        assert_eq!(s.next_folder_key(p).unwrap(), 36);
        let e = s.create_folder(p, None, "E").unwrap();
        assert_eq!(s.folder_keys(p).unwrap()[&e.id], "A");
    }

    #[test]
    fn migration_assigns_keys_in_existing_order() {
        let path = std::env::temp_dir().join(format!("driveyt-keys-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            for sql in &super::super::MIGRATIONS[..super::super::MIGRATIONS.len() - 1] {
                conn.execute_batch(sql).unwrap();
            }
            conn.pragma_update(
                None,
                "user_version",
                (super::super::MIGRATIONS.len() - 1) as u32,
            )
            .unwrap();
            conn.execute_batch(
                "INSERT INTO profiles (id, name, created_at) VALUES (1, 'p', 0);
                 INSERT INTO folders (id, profile_id, parent_id, name) VALUES (5, 1, NULL, 'x');
                 INSERT INTO folders (id, profile_id, parent_id, name) VALUES (9, 1, 5, 'y');
                 INSERT INTO folders (id, profile_id, parent_id, name) VALUES (7, 1, NULL, 'z');",
            )
            .unwrap();
        }
        let s = Store::open(&path).unwrap();
        let k = s.folder_keys(1).unwrap();
        assert_eq!(
            (k[&5].as_str(), k[&7].as_str(), k[&9].as_str()),
            ("0", "1", "2")
        );
        assert_eq!(s.next_folder_key(1).unwrap(), 3);
        drop(s);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn pending_markers_coalesce_and_survive_requeue() {
        let s = Store::open_in_memory().unwrap();
        let p = s.create_profile("p", None).unwrap().id;
        s.queue_markers(p, &["a".into(), "b".into(), "a".into()])
            .unwrap();
        assert_eq!(s.pending_marker_count(p).unwrap(), 2);
        let first = s.pending_markers(p, 10).unwrap();
        assert_eq!(first[0].0, "b");
        let (v, seq) = first[1].clone();
        s.queue_markers(p, std::slice::from_ref(&v)).unwrap();
        s.finish_marker(p, &v, seq).unwrap();
        assert!(s.is_marker_pending(p, &v).unwrap());
        let seq2 = s.pending_markers(p, 10).unwrap()[1].1;
        s.finish_marker(p, &v, seq2).unwrap();
        assert!(!s.is_marker_pending(p, &v).unwrap());
    }
}
