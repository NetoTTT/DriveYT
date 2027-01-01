use super::tests::{TestClock, block};
use super::*;
use crate::driver::{MockDriver, MockOp};
use crate::identity;
use crate::models::WatchOptions;
use std::sync::atomic::AtomicI64;
use std::time::Duration;

fn with_deadline(f: impl FnOnce() + Send + 'static) {
    let (tx, rx) = std::sync::mpsc::channel();
    let h = std::thread::spawn(move || {
        f();
        let _ = tx.send(());
    });
    match rx.recv_timeout(Duration::from_secs(120)) {
        Ok(()) => h.join().unwrap(),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            if let Err(e) = h.join() {
                std::panic::resume_unwind(e);
            }
        }
        Err(_) => panic!("identity test timed out (possible hang)"),
    }
}

struct FixedProbe(f64);
impl MediaProbe for FixedProbe {
    fn duration_secs(&self, _path: &str) -> Option<f64> {
        Some(self.0)
    }
}

struct World {
    driver: Arc<MockDriver>,
    clock: Arc<TestClock>,
    dir: PathBuf,
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl World {
    fn new(tag: &str, driver: MockDriver) -> Self {
        let dir = std::env::temp_dir().join(format!("driveyt-ident-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self {
            driver: Arc::new(driver.with_chunk_size(1 << 20)),
            clock: Arc::new(TestClock(AtomicI64::new(1_000_000))),
            dir,
        }
    }

    /// A service on a fresh store, like a new install talking to the same channel.
    fn service(&self) -> AppService {
        let store = Store::open_in_memory().unwrap();
        let profile = store.create_profile("p", None).unwrap().id;
        AppService::with_parts(
            profile,
            Arc::new(Mutex::new(store)),
            self.driver.clone(),
            Arc::new(RealFs),
            self.clock.clone(),
            QueueConfig::default(),
        )
    }

    fn file(&self, rel: &str, data: &[u8]) -> PathBuf {
        let p = self.dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, data).unwrap();
        p
    }

    fn drain(&self, svc: &AppService) {
        for _ in 0..40 {
            block(svc.run_queue_tick()).unwrap();
            self.clock.0.fetch_add(600, Ordering::SeqCst);
        }
    }

    fn upload(&self, svc: &AppService, path: &Path) -> JobRow {
        let r = svc
            .enqueue(&[path.to_path_buf()], &EnqueueOptions::default())
            .unwrap();
        assert_eq!(r.added.len(), 1, "{r:?}");
        self.drain(svc);
        svc.job(r.added[0]).unwrap()
    }
}

fn data(seed: u32, n: usize) -> Vec<u8> {
    let mut x = seed.wrapping_mul(2_654_435_761).max(1);
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect()
}

#[test]
fn upload_adds_marker_and_renamed_moved_copy_is_linked() {
    with_deadline(|| {
        let w = World::new("link", MockDriver::default());
        let svc = w.service();
        let bytes = data(1, 300_000);
        let first = w.upload(&svc, &w.file("a.mp4", &bytes));
        assert_eq!(first.state, UploadState::Verified);
        assert!(!first.linked);
        let vid = first.video_id.clone().unwrap();
        let cid = identity::encode_id(&blake3::hash(&bytes));
        let meta = w.driver.metadata_of(&vid).unwrap();
        assert_eq!(meta.description, identity::marker_line(&cid));
        assert_eq!(meta.tags, Some(vec![identity::marker_tag(&cid)]));
        assert_eq!(w.driver.calls(MockOp::Start), 1);

        let copy = w.file("elsewhere/renamed clip.mp4", &bytes);
        let second = w.upload(&svc, &copy);
        assert!(second.linked, "{second:?}");
        assert_eq!(second.state, UploadState::Verified);
        assert_eq!(second.video_id.as_deref(), Some(vid.as_str()));
        assert_eq!(second.progress, 1.0);
        assert_eq!(w.driver.calls(MockOp::Start), 1);
        assert!(copy.exists());
    });
}

#[test]
fn fingerprint_collision_with_different_content_still_uploads() {
    with_deadline(|| {
        let w = World::new("collide", MockDriver::default());
        let svc = w.service();
        let bytes = data(2, 13 << 20);
        let a = w.file("a.mp4", &bytes);
        let first = w.upload(&svc, &a);
        let mut other = bytes.clone();
        other[(4 << 20) + 12_345] ^= 0xff;
        let b = w.file("b.mp4", &other);
        assert_eq!(
            identity::fingerprint(&a).unwrap(),
            identity::fingerprint(&b).unwrap()
        );
        let second = w.upload(&svc, &b);
        assert!(!second.linked);
        assert_eq!(second.state, UploadState::Verified);
        assert_ne!(second.video_id, first.video_id);
        assert_eq!(w.driver.calls(MockOp::Start), 2);
        let cid = identity::encode_id(&blake3::hash(&other));
        let meta = w
            .driver
            .metadata_of(second.video_id.as_ref().unwrap())
            .unwrap();
        assert_eq!(identity::id_from_description(&meta.description), Some(cid));
    });
}

#[test]
fn description_edits_keep_a_single_marker_line() {
    with_deadline(|| {
        let w = World::new("edit", MockDriver::default());
        let svc = w.service();
        let bytes = data(3, 50_000);
        let vid = w.upload(&svc, &w.file("a.mp4", &bytes)).video_id.unwrap();
        let cid = identity::encode_id(&blake3::hash(&bytes));
        block(svc.refresh_videos()).unwrap();
        assert_eq!(svc.video(&vid).unwrap().description, "");
        let page = svc.cached_videos(&VideoListRequest::default()).unwrap();
        assert!(!page.rows[0].description.contains("dyt:"));

        let edit = |desc: &str| VideoMetadata {
            title: "T".into(),
            description: desc.into(),
            visibility: Visibility::Private,
            made_for_kids: None,
            tags: None,
        };
        block(svc.edit_metadata(&vid, edit("Hello\nworld"))).unwrap();
        let current = identity::Marker::new(Some(&cid), &[]);
        let expected = format!("Hello\nworld\n\n{}", current.line());
        assert_eq!(w.driver.metadata_of(&vid).unwrap().description, expected);
        assert_eq!(svc.video(&vid).unwrap().description, "Hello\nworld");

        let pasted = format!("Hello\nworld\n{}", identity::marker_line(&cid));
        block(svc.edit_metadata(&vid, edit(&pasted))).unwrap();
        assert_eq!(w.driver.metadata_of(&vid).unwrap().description, expected);

        let r = block(svc.bulk_set_visibility(std::slice::from_ref(&vid), Visibility::Unlisted))
            .unwrap();
        assert_eq!(r.failed(), 0);
        let meta = w.driver.metadata_of(&vid).unwrap();
        assert_eq!(meta.description, expected);
        assert_eq!(meta.description.matches("dyt:").count(), 1);
        assert_eq!(meta.tags, Some(vec![current.tag()]));
    });
}

#[test]
fn fresh_store_rebuilds_index_from_sync() {
    with_deadline(|| {
        let mut driver = MockDriver::default();
        driver.list_omits_details = true;
        let w = World::new("fresh", driver);
        let bytes = data(4, 200_000);
        let vid = {
            let old = w.service();
            w.upload(&old, &w.file("orig.mp4", &bytes))
                .video_id
                .unwrap()
        };
        let svc = w.service();
        block(svc.refresh_videos()).unwrap();
        let cached = svc.with_store(|s| s.get_video(svc.profile, &vid)).unwrap();
        assert_eq!(
            cached.content_id,
            Some(identity::encode_id(&blake3::hash(&bytes)))
        );
        let job = w.upload(&svc, &w.file("new name.mp4", &bytes));
        assert!(job.linked, "{job:?}");
        assert_eq!(job.video_id.as_deref(), Some(vid.as_str()));
        assert_eq!(w.driver.calls(MockOp::Start), 1);

        let other = w.upload(&svc, &w.file("other.mp4", &data(5, 1000)));
        assert!(!other.linked);
        assert_eq!(w.driver.calls(MockOp::Start), 2);
    });
}

#[test]
fn watched_folder_duplicate_shows_as_uploaded() {
    with_deadline(|| {
        let w = World::new("watch", MockDriver::default());
        let svc = w.service();
        let bytes = data(6, 80_000);
        let vid = w
            .upload(&svc, &w.file("manual/a.mp4", &bytes))
            .video_id
            .unwrap();
        let root = w.dir.join("Cam");
        w.file("Cam/copy_of_a.mp4", &bytes);
        let watch = svc
            .add_watched_folder(
                &root,
                WatchOptions {
                    title_from_filename: true,
                    ..Default::default()
                },
            )
            .unwrap();
        svc.scan_watched_folders().unwrap();
        assert_eq!(svc.scan_watched_folders().unwrap(), 1);
        w.drain(&svc);
        svc.scan_watched_folders().unwrap();
        let files = svc.watched_files(watch.id).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].status, WatchFileStatus::UploadedOnDisk);
        assert_eq!(files[0].video_id.as_deref(), Some(vid.as_str()));
        assert_eq!(w.driver.calls(MockOp::Start), 1);
    });
}

#[test]
fn unmarked_video_with_same_title_and_duration_is_flagged_not_blocked() {
    with_deadline(|| {
        let mut driver = MockDriver::default();
        driver.videos = vec![Video {
            id: "old1".into(),
            title: "holiday".into(),
            duration_secs: Some(75),
            ..Default::default()
        }];
        let w = World::new("maybe", driver);
        let svc = w.service().with_media_probe(Arc::new(FixedProbe(75.6)));
        block(svc.refresh_videos()).unwrap();
        let r = svc
            .enqueue(
                &[w.file("holiday.mp4", &data(7, 1000))],
                &EnqueueOptions::default(),
            )
            .unwrap();
        assert_eq!(r.added.len(), 1);
        assert_eq!(r.possible_duplicates.len(), 1);
        assert_eq!(r.possible_duplicates[0].1, "old1");
        w.drain(&svc);
        let job = svc.job(r.added[0]).unwrap();
        assert!(!job.linked);
        assert_eq!(w.driver.calls(MockOp::Start), 1);

        let r = svc
            .enqueue(
                &[w.file("trip.mp4", &data(8, 1000))],
                &EnqueueOptions::default(),
            )
            .unwrap();
        assert!(r.possible_duplicates.is_empty());
    });
}
