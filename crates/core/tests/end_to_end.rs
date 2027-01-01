use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use driveyt_core::driver::VideoMetadata;
use driveyt_core::models::{FolderId, UploadState, Video, Visibility};
use driveyt_core::queue::{Clock, QueueConfig, RealFs};
use driveyt_core::{
    AppService, DeletionPolicy, EnqueueOptions, MockDriver, NoProbe, PlaylistLink, Store,
    VerificationRules, VideoFilter, VideoListRequest,
};

const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0];

struct FakeClock(AtomicI64);

impl Clock for FakeClock {
    fn now(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn block<F: std::future::Future>(f: F) -> F::Output {
    futures::executor::block_on(f)
}

fn config() -> QueueConfig {
    QueueConfig {
        verification: VerificationRules {
            wait_for_hd: false,
            ..Default::default()
        },
        deletion: DeletionPolicy {
            grace_period_secs: 0,
            use_recycle_bin: false,
            require_size_match: true,
        },
        ..Default::default()
    }
}

fn service(db: &Path, driver: Arc<MockDriver>, clock: Arc<FakeClock>) -> AppService {
    let store = Store::open(db).unwrap();
    let profile = match store.list_profiles().unwrap().into_iter().next() {
        Some(p) => p.id,
        None => store.create_profile("e2e", None).unwrap().id,
    };
    AppService::with_parts(
        profile,
        Arc::new(Mutex::new(store)),
        driver,
        Arc::new(RealFs),
        clock,
        config(),
    )
    .with_media_probe(Arc::new(NoProbe))
}

fn in_folder(svc: &AppService, folder: FolderId) -> Vec<String> {
    let req = VideoListRequest {
        filter: VideoFilter {
            folder_id: Some(folder),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut ids: Vec<String> = svc
        .cached_videos(&req)
        .unwrap()
        .rows
        .into_iter()
        .map(|r| r.id)
        .collect();
    ids.sort();
    ids
}

#[test]
fn full_user_flow_survives_restart() {
    let root = std::env::temp_dir().join(format!("driveyt-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let tmp = TempDir(root.clone());
    let media = tmp.0.join("media");
    std::fs::create_dir_all(media.join("nested")).unwrap();
    for (name, size) in [
        ("clip1.mp4", 10),
        ("clip2.mov", 20),
        ("nested/clip3.mkv", 5),
    ] {
        std::fs::write(media.join(name), vec![0u8; size]).unwrap();
    }
    std::fs::write(media.join("readme.txt"), b"x").unwrap();
    let db = tmp.0.join("driveyt.db");

    let mut d = MockDriver::default();
    d.videos = vec![Video {
        id: "old".into(),
        title: "Old video".into(),
        visibility: Visibility::Public,
        ..Default::default()
    }];
    let driver = Arc::new(d.with_chunk_size(8));
    let clock = Arc::new(FakeClock(AtomicI64::new(1_700_000_000)));
    let svc = service(&db, driver.clone(), clock.clone());

    let trips = svc.create_folder(None, "Trips").unwrap();
    let archive = svc.create_folder(None, "Archive").unwrap();
    let inner = svc.create_folder(Some(trips), "2026").unwrap();
    let tree = svc.folder_tree().unwrap();
    assert_eq!(tree.len(), 3);
    assert!(tree.iter().any(|n| n.id == inner && n.depth == 1));

    let pl = block(svc.link_folder_playlist(
        trips,
        PlaylistLink::New {
            title: "Trips".into(),
            visibility: Visibility::Private,
        },
    ))
    .unwrap();

    let report = svc
        .enqueue(
            std::slice::from_ref(&media),
            &EnqueueOptions {
                folder_id: Some(trips),
                visibility: Visibility::Unlisted,
                delete_local_after: true,
                recursive: true,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(report.added.len(), 3);

    for _ in 0..200 {
        block(svc.run_queue_tick()).unwrap();
        clock.0.fetch_add(120, Ordering::SeqCst);
        let snap = svc.queue_snapshot().unwrap();
        if snap.jobs.iter().all(|j| j.local_deleted) {
            break;
        }
    }
    let snap = svc.queue_snapshot().unwrap();
    assert_eq!(snap.finished, 3, "{snap:?}");
    assert!(
        snap.jobs
            .iter()
            .all(|j| j.state == UploadState::LocalDeleted)
    );
    assert!(snap.jobs.iter().all(|j| j.local_deleted), "{snap:?}");
    for name in ["clip1.mp4", "clip2.mov", "nested/clip3.mkv"] {
        assert!(!media.join(name).exists(), "{name} should be deleted");
    }
    assert!(media.join("readme.txt").exists());

    let mut uploaded: Vec<String> = snap
        .jobs
        .iter()
        .filter_map(|j| j.video_id.clone())
        .collect();
    uploaded.sort();
    assert_eq!(uploaded.len(), 3);

    assert_eq!(block(svc.refresh_videos()).unwrap(), 4);
    assert_eq!(in_folder(&svc, trips), uploaded);
    let mut mirrored = driver.playlist_videos(&pl).unwrap();
    mirrored.sort();
    assert_eq!(mirrored, uploaded);

    let (a, b, c) = (
        uploaded[0].clone(),
        uploaded[1].clone(),
        uploaded[2].clone(),
    );

    let r = block(svc.bulk_move_to_folder(&[a.clone(), b.clone()], Some(trips), archive)).unwrap();
    assert_eq!(r.succeeded(), 2);
    assert_eq!(in_folder(&svc, trips), vec![c.clone()]);
    assert_eq!(in_folder(&svc, archive), vec![a.clone(), b.clone()]);
    assert_eq!(driver.playlist_videos(&pl).unwrap(), vec![c.clone()]);

    let r = block(svc.bulk_set_visibility(&[a.clone(), c.clone()], Visibility::Private)).unwrap();
    assert_eq!(r.succeeded(), 2);
    assert_eq!(svc.video(&a).unwrap().visibility, Visibility::Private);
    assert_eq!(svc.video(&c).unwrap().visibility, Visibility::Private);

    block(svc.edit_metadata(
        &c,
        VideoMetadata {
            title: "Renamed".into(),
            description: "New description".into(),
            visibility: Visibility::Public,
            made_for_kids: None,
            tags: None,
        },
    ))
    .unwrap();
    assert_eq!(driver.metadata_of(&c).unwrap().title, "Renamed");
    assert_eq!(svc.video(&c).unwrap().title, "Renamed");

    let thumb = tmp.0.join("thumb.png");
    std::fs::write(&thumb, PNG).unwrap();
    block(svc.set_thumbnail(&c, &thumb)).unwrap();
    assert_eq!(driver.thumbnail_of(&c).unwrap().bytes, PNG);

    assert!(block(svc.bulk_delete(std::slice::from_ref(&b), false)).is_err());
    let r = block(svc.bulk_delete(std::slice::from_ref(&b), true)).unwrap();
    assert_eq!(r.succeeded(), 1);
    assert_eq!(driver.deleted_videos(), vec![b.clone()]);
    assert_eq!(in_folder(&svc, archive), vec![a.clone()]);

    let selection = vec![a.clone(), b.clone(), "ghost".to_string(), c.clone()];
    assert_eq!(block(svc.refresh_videos()).unwrap(), 3);
    assert_eq!(
        svc.retain_cached_ids(selection).unwrap(),
        vec![a.clone(), c.clone()]
    );
    assert_eq!(svc.video(&c).unwrap().title, "Renamed");

    let used = svc
        .queue()
        .limiter()
        .daily_status(clock.0.load(Ordering::SeqCst))
        .used;
    assert!(used >= 3);
    svc.pause_queue().unwrap();
    drop(svc);

    let svc = service(&db, driver.clone(), clock.clone());
    let snap = svc.queue_snapshot().unwrap();
    assert!(snap.paused);
    assert_eq!(snap.finished, 3);
    assert!(snap.jobs.iter().all(|j| j.local_deleted));
    assert_eq!(
        svc.queue()
            .limiter()
            .daily_status(clock.0.load(Ordering::SeqCst))
            .used,
        used
    );
    let tree = svc.folder_tree().unwrap();
    assert_eq!(tree.len(), 3);
    assert_eq!(
        tree.iter()
            .find(|n| n.id == trips)
            .unwrap()
            .playlist_id
            .as_deref(),
        Some(pl.as_str())
    );
    assert_eq!(in_folder(&svc, trips), vec![c.clone()]);
    assert_eq!(in_folder(&svc, archive), vec![a.clone()]);
    let v = svc.video(&c).unwrap();
    assert_eq!(
        (v.title.as_str(), v.visibility),
        ("Renamed", Visibility::Public)
    );
    assert!(svc.video(&b).is_err());

    svc.resume_queue().unwrap();
    assert!(!svc.queue_snapshot().unwrap().paused);
}
