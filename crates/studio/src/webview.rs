//! Driver side of the embedded-webview backend. The webview itself lives on the UI thread
//! (crates/app); this side only sends scripts through a [`WebviewPort`] and awaits the
//! replies the page posts back with `window.ipc.postMessage`.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use driveyt_core::{CoreError, CoreResult};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::oneshot;

use crate::bridge_driver::{BridgeDriver, CALL_TIMEOUT, PageEval, chunk_timeout, inline_upload};
use crate::session::SessionInfo;

pub const STUDIO_URL: &str = "https://studio.youtube.com/";
pub const SIGN_IN_URL: &str = "https://accounts.google.com/ServiceLogin?service=youtube&continue=https%3A%2F%2Fstudio.youtube.com%2F";
pub const FILE_SCHEME: &str = "driveyt";
const SOURCE_FAILED: &str = "DRIVEYT_SOURCE_FAILED";

/// Dispatches scripts to the hidden Studio webview on the UI thread.
pub trait WebviewPort: Send + Sync + 'static {
    /// Runs `js` in the Studio page. When the page cannot take it (not built, loading),
    /// the port must call `link.pending.fail(id, ..)` so the caller does not wait for the timeout.
    fn eval(&self, id: u64, js: String, link: Arc<PageLink>);
}

type Reply = Result<Value, String>;

/// Requests waiting for the page to answer, keyed by request id.
#[derive(Default)]
pub struct Pending {
    waiting: Mutex<HashMap<u64, oneshot::Sender<Reply>>>,
    next: AtomicU64,
}

#[derive(Deserialize)]
struct IpcReply {
    id: u64,
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    value: Value,
    #[serde(default)]
    error: String,
}

impl Pending {
    pub fn register(&self) -> (u64, oneshot::Receiver<Reply>) {
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = oneshot::channel();
        self.lock().insert(id, tx);
        (id, rx)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<u64, oneshot::Sender<Reply>>> {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn resolve(&self, id: u64, reply: Reply) -> bool {
        let tx = self.lock().remove(&id);
        tx.is_some_and(|tx| tx.send(reply).is_ok())
    }

    pub fn fail(&self, id: u64, msg: &str) {
        self.resolve(id, Err(msg.to_string()));
    }

    pub fn fail_all(&self, msg: &str) {
        let all: Vec<_> = self.lock().drain().collect();
        for (_, tx) in all {
            let _ = tx.send(Err(msg.to_string()));
        }
    }

    pub fn cancel(&self, id: u64) {
        self.lock().remove(&id);
    }

    pub fn len(&self) -> usize {
        self.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Handles one `window.ipc.postMessage` body. Returns false for unknown messages.
    pub fn handle_message(&self, body: &str) -> bool {
        match serde_json::from_str::<IpcReply>(body) {
            Ok(r) if r.ok => self.resolve(r.id, Ok(r.value)),
            Ok(r) => self.resolve(r.id, Err(r.error)),
            Err(_) => false,
        }
    }
}

struct Grant {
    path: PathBuf,
    offset: u64,
    len: u64,
}

/// Single-use grants that let the page read one chunk of one queued file through the
/// `driveyt://` protocol. Nothing outside a live grant can be read.
pub struct FileTokens {
    grants: Mutex<HashMap<String, Grant>>,
    seed: [u8; 32],
    counter: AtomicU64,
}

impl Default for FileTokens {
    fn default() -> Self {
        let mut h = blake3::Hasher::new();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        h.update(&now.as_nanos().to_le_bytes());
        h.update(&std::process::id().to_le_bytes());
        let local = 0u8;
        h.update(&(&local as *const u8 as usize).to_le_bytes());
        h.update(format!("{:?}", std::thread::current().id()).as_bytes());
        Self {
            grants: Mutex::default(),
            seed: *h.finalize().as_bytes(),
            counter: AtomicU64::new(0),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServeError {
    pub status: u16,
    pub reason: &'static str,
}

fn serve_err(status: u16, reason: &'static str) -> ServeError {
    ServeError { status, reason }
}

impl FileTokens {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Grant>> {
        self.grants.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn grant(&self, path: &Path, offset: u64, len: u64) -> String {
        let n = self.counter.fetch_add(1, Ordering::Relaxed);
        let mut h = blake3::Hasher::new_keyed(&self.seed);
        h.update(&n.to_le_bytes());
        h.update(path.as_os_str().as_encoded_bytes());
        let token = h.finalize().to_hex().to_string();
        self.lock().insert(
            token.clone(),
            Grant {
                path: path.to_path_buf(),
                offset,
                len,
            },
        );
        token
    }

    pub fn revoke(&self, token: &str) {
        self.lock().remove(token);
    }

    pub fn active(&self) -> usize {
        self.lock().len()
    }

    /// Serves a request path `/file/<token>`: the granted byte range, or an error status.
    pub fn serve(&self, request_path: &str) -> Result<Vec<u8>, ServeError> {
        let token = request_path
            .trim_start_matches('/')
            .strip_prefix("file/")
            .ok_or_else(|| serve_err(404, "not found"))?;
        let token = token.split(['?', '#']).next().unwrap_or_default();
        if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(serve_err(404, "not found"));
        }
        let (path, offset, len) = {
            let g = self.lock();
            let grant = g
                .get(token)
                .ok_or_else(|| serve_err(403, "unknown token"))?;
            (grant.path.clone(), grant.offset, grant.len)
        };
        if len > driveyt_core::settings::MAX_CHUNK_SIZE {
            return Err(serve_err(416, "range too large"));
        }
        let mut f = std::fs::File::open(&path).map_err(|_| serve_err(404, "file missing"))?;
        let size = f.metadata().map_err(|_| serve_err(500, "metadata"))?.len();
        if offset.checked_add(len).is_none_or(|end| end > size) {
            return Err(serve_err(416, "range outside file"));
        }
        f.seek(SeekFrom::Start(offset))
            .map_err(|_| serve_err(500, "seek"))?;
        let mut buf = vec![0u8; len as usize];
        f.read_exact(&mut buf).map_err(|_| serve_err(500, "read"))?;
        Ok(buf)
    }
}

/// State shared between the async driver and the UI-thread webview host.
#[derive(Default)]
pub struct PageLink {
    pub pending: Pending,
    pub tokens: FileTokens,
    channel: Mutex<Option<String>>,
}

impl PageLink {
    /// The Studio page started loading a new document: in-flight calls cannot answer.
    pub fn on_navigation(&self) {
        self.forget_session();
        self.pending.fail_all("Studio page reloaded");
    }

    pub fn forget_session(&self) {
        *self.channel.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn cached_channel(&self) -> Option<String> {
        self.channel
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn set_channel(&self, c: Option<String>) {
        *self.channel.lock().unwrap_or_else(|e| e.into_inner()) = c;
    }
}

/// Wraps a bridge expression so its result comes back through `window.ipc`.
pub fn wrap_script(id: u64, expr: &str) -> String {
    format!(
        "(async () => {{ const post = (m) => window.ipc.postMessage(JSON.stringify(m)); \
         try {{ {bridge} const value = await ({expr}); post({{ id: {id}, ok: true, value: value === undefined ? null : value }}); }} \
         catch (e) {{ post({{ id: {id}, ok: false, error: String((e && e.message) || e) }}); }} }})();",
        bridge = crate::BRIDGE_JS
    )
}

pub struct WebviewPage {
    port: Arc<dyn WebviewPort>,
    link: Arc<PageLink>,
    file_base: String,
    inline_only: AtomicBool,
}

/// StudioDriver over the embedded webview.
pub type WebviewStudioDriver = BridgeDriver<WebviewPage>;

impl BridgeDriver<WebviewPage> {
    /// `file_base` is the URL prefix the webview maps to the `driveyt` protocol,
    /// e.g. `https://driveyt.localhost/file/` on Windows.
    pub fn webview(port: Arc<dyn WebviewPort>, link: Arc<PageLink>, file_base: &str) -> Self {
        BridgeDriver::from_page(WebviewPage {
            port,
            link,
            file_base: file_base.to_string(),
            inline_only: AtomicBool::new(false),
        })
    }
}

/// URL prefix of the file protocol as the platform webview exposes it.
pub fn file_base_url() -> &'static str {
    if cfg!(windows) {
        "https://driveyt.localhost/file/"
    } else {
        "driveyt://localhost/file/"
    }
}

impl WebviewPage {
    pub fn link(&self) -> &Arc<PageLink> {
        &self.link
    }
}

#[async_trait]
impl PageEval for WebviewPage {
    async fn eval(&self, expr: String, timeout: Duration) -> CoreResult<Value> {
        let (id, rx) = self.link.pending.register();
        self.port
            .eval(id, wrap_script(id, &expr), self.link.clone());
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(Ok(v))) => Ok(v),
            Ok(Ok(Err(e))) => Err(CoreError::Transient(e)),
            Ok(Err(_)) => Err(CoreError::Transient("webview closed".into())),
            Err(_) => {
                self.link.pending.cancel(id);
                Err(CoreError::Transient(
                    "Studio page did not answer in time".into(),
                ))
            }
        }
    }

    async fn channel_id(&self, fresh: bool) -> CoreResult<String> {
        if !fresh && let Some(c) = self.link.cached_channel() {
            return Ok(c);
        }
        let v = self
            .eval("window.__driveyt.session()".into(), CALL_TIMEOUT)
            .await?;
        let info: SessionInfo =
            serde_json::from_value(v).map_err(crate::bridge_driver::driver_err)?;
        let r = info.channel();
        self.link.set_channel(r.as_ref().ok().cloned());
        r
    }

    async fn upload_bytes(
        &self,
        url: &str,
        path: &str,
        offset: u64,
        len: u64,
        finalize: bool,
    ) -> CoreResult<Value> {
        if !self.inline_only.load(Ordering::Relaxed) {
            let token = self.link.tokens.grant(Path::new(path), offset, len);
            let source = format!("{}{token}", self.file_base);
            let expr = format!(
                "window.__driveyt.uploadChunkFrom({}, {offset}, {}, {finalize})",
                json!(url),
                json!(source)
            );
            let r = self.eval(expr, chunk_timeout(len)).await;
            self.link.tokens.revoke(&token);
            match r {
                Err(CoreError::Transient(e)) if e.contains(SOURCE_FAILED) => {
                    driveyt_core::log::write(
                        "backend",
                        &format!("file protocol unavailable, using inline chunks: {e}"),
                    );
                    self.inline_only.store(true, Ordering::Relaxed);
                }
                r => return r,
            }
        }
        inline_upload(self, url, path, offset, len, finalize).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use driveyt_core::StudioDriver;
    use std::sync::mpsc;

    type Sent = (u64, String, Arc<PageLink>);

    struct ChannelPort(Mutex<mpsc::Sender<Sent>>);

    impl WebviewPort for ChannelPort {
        fn eval(&self, id: u64, js: String, link: Arc<PageLink>) {
            let _ = self.0.lock().unwrap().send((id, js, link));
        }
    }

    fn driver() -> (Arc<WebviewStudioDriver>, mpsc::Receiver<Sent>) {
        let (tx, rx) = mpsc::channel();
        let port = Arc::new(ChannelPort(Mutex::new(tx)));
        let d = BridgeDriver::webview(port, Arc::default(), "https://driveyt.localhost/file/");
        (Arc::new(d), rx)
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
    }

    const DEADLINE: Duration = Duration::from_secs(10);

    #[test]
    fn replies_are_matched_by_id() {
        let rt = rt();
        let (d, rx) = driver();
        let page = &d.page();
        let (a, b) = rt.block_on(async {
            let fa = page.eval("window.__driveyt.a()".into(), DEADLINE);
            let fb = page.eval("window.__driveyt.b()".into(), DEADLINE);
            let answer = async {
                let mut got = Vec::new();
                while got.len() < 2 {
                    if let Ok(s) = rx.try_recv() {
                        got.push(s);
                    } else {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                }
                for (id, js, link) in got.into_iter().rev() {
                    let tag = if js.contains(".a()") { "A" } else { "B" };
                    assert!(js.contains(&format!("id: {id}")));
                    let msg = json!({"id": id, "ok": true, "value": tag}).to_string();
                    assert!(link.pending.handle_message(&msg));
                }
            };
            let (ra, rb, ()) =
                tokio::time::timeout(DEADLINE, async { tokio::join!(fa, fb, answer) })
                    .await
                    .expect("deadline");
            (ra, rb)
        });
        assert_eq!(a.unwrap(), json!("A"));
        assert_eq!(b.unwrap(), json!("B"));
        assert!(d.page().link().pending.is_empty());
    }

    #[test]
    fn errors_timeouts_and_navigation() {
        let rt = rt();
        let (d, rx) = driver();
        let page = d.page();
        let r = rt.block_on(page.eval("x".into(), Duration::from_millis(50)));
        assert!(matches!(r, Err(CoreError::Transient(ref e)) if e.contains("in time")));
        assert!(page.link().pending.is_empty());
        let (id, _, link) = rx.recv_timeout(DEADLINE).unwrap();
        assert!(
            !link
                .pending
                .handle_message(&json!({"id": id, "ok": true}).to_string())
        );

        let r = rt.block_on(async {
            let f = page.eval("y".into(), DEADLINE);
            let fail = async {
                let (id, _, link) = loop {
                    if let Ok(s) = rx.try_recv() {
                        break s;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                };
                link.pending
                    .handle_message(&json!({"id": id, "ok": false, "error": "boom"}).to_string());
            };
            tokio::join!(f, fail).0
        });
        assert!(matches!(r, Err(CoreError::Transient(ref e)) if e == "boom"));

        let r = rt.block_on(async {
            let f = page.eval("z".into(), DEADLINE);
            let nav = async {
                let (_, _, link) = loop {
                    if let Ok(s) = rx.try_recv() {
                        break s;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                };
                link.on_navigation();
            };
            tokio::join!(f, nav).0
        });
        assert!(matches!(r, Err(CoreError::Transient(ref e)) if e.contains("reloaded")));
        assert!(!page.link().pending.handle_message("not json"));
    }

    #[test]
    fn session_is_cached_until_forced_or_navigation() {
        let rt = rt();
        let (d, rx) = driver();
        let responder = std::thread::spawn(move || {
            let mut n = 0;
            while let Ok((id, js, link)) = rx.recv_timeout(Duration::from_secs(2)) {
                assert!(js.contains("session()"));
                n += 1;
                let value = if n == 3 {
                    json!({"host": "accounts.google.com", "loggedIn": false})
                } else {
                    json!({"host": "studio.youtube.com", "loggedIn": true, "channelId": "UCx"})
                };
                link.pending
                    .handle_message(&json!({"id": id, "ok": true, "value": value}).to_string());
            }
            n
        });
        rt.block_on(async {
            tokio::time::timeout(DEADLINE, async {
                assert_eq!(d.check_session().await.unwrap(), "UCx");
                assert_eq!(d.page().channel_id(false).await.unwrap(), "UCx");
                d.page().link().on_navigation();
                assert_eq!(d.page().channel_id(false).await.unwrap(), "UCx");
                assert!(matches!(
                    d.check_session().await,
                    Err(CoreError::AuthRequired)
                ));
            })
            .await
            .expect("deadline");
        });
        drop(d);
        assert_eq!(responder.join().unwrap(), 3);
    }

    fn temp_file(tag: &str, bytes: &[u8]) -> PathBuf {
        let p = std::env::temp_dir().join(format!("driveyt-wv-{tag}-{}", std::process::id()));
        std::fs::write(&p, bytes).unwrap();
        p
    }

    #[test]
    fn file_tokens_serve_only_granted_ranges() {
        let data: Vec<u8> = (0..=255u8).cycle().take(1000).collect();
        let p = temp_file("tokens", &data);
        let t = FileTokens::default();
        let tok = t.grant(&p, 100, 50);
        assert_eq!(tok.len(), 64);
        assert_eq!(t.serve(&format!("/file/{tok}")).unwrap(), &data[100..150]);
        assert_eq!(
            t.serve(&format!("file/{tok}?x=1")).unwrap(),
            &data[100..150]
        );
        let other = t.grant(&p, 0, 10);
        assert_ne!(tok, other);
        t.revoke(&tok);
        assert_eq!(t.serve(&format!("/file/{tok}")).unwrap_err().status, 403);
        assert_eq!(t.serve(&format!("/file/{other}")).unwrap(), &data[..10]);
        assert_eq!(t.serve("/file/../../etc/passwd").unwrap_err().status, 404);
        assert_eq!(t.serve(&format!("/other/{other}")).unwrap_err().status, 404);
        assert_eq!(
            t.serve(&format!("/file/{}", "0".repeat(64)))
                .unwrap_err()
                .status,
            403
        );
        let past = t.grant(&p, 990, 20);
        assert_eq!(t.serve(&format!("/file/{past}")).unwrap_err().status, 416);
        let huge = t.grant(&p, u64::MAX - 1, 5);
        assert_eq!(t.serve(&format!("/file/{huge}")).unwrap_err().status, 416);
        let gone = t.grant(Path::new("Z:/definitely/missing.mp4"), 0, 1);
        assert_eq!(t.serve(&format!("/file/{gone}")).unwrap_err().status, 404);
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn chunk_upload_uses_token_and_falls_back_inline() {
        let data = vec![7u8; 300 * 1024];
        let p = temp_file("chunk", &data);
        let path = p.to_string_lossy().to_string();
        let rt = rt();
        let (d, rx) = driver();
        let responder = std::thread::spawn(move || {
            let mut seen = Vec::new();
            while let Ok((id, js, link)) = rx.recv_timeout(Duration::from_secs(2)) {
                if js.contains("uploadChunkFrom(") {
                    let tok = js
                        .split("https://driveyt.localhost/file/")
                        .nth(1)
                        .unwrap()
                        .chars()
                        .take(64)
                        .collect::<String>();
                    let served = link.tokens.serve(&format!("/file/{tok}")).unwrap();
                    seen.push(format!("token:{}", served.len()));
                    let reply = if seen.len() == 1 {
                        json!({"id": id, "ok": true, "value": {"status": 200, "uploadStatus": "active"}})
                    } else {
                        json!({"id": id, "ok": false, "error": "DRIVEYT_SOURCE_FAILED TypeError"})
                    };
                    link.pending.handle_message(&reply.to_string());
                } else if js.contains("uploadChunk(") {
                    seen.push("inline".into());
                    link.pending.handle_message(
                        &json!({"id": id, "ok": true, "value": {"status": 200}}).to_string(),
                    );
                }
                assert!(link.tokens.active() <= 1);
            }
            seen
        });
        let session = crate::bridge_driver::UploadSession {
            url: "https://upload.example/x".into(),
            frontend_upload_id: "f".into(),
            title: "t".into(),
            made_for_kids: false,
            content_id: None,
        }
        .encode();
        let total = 3 * 1024 * 1024;
        rt.block_on(async {
            tokio::time::timeout(DEADLINE, async {
                d.set_chunk_size(256 * 1024);
                let r = d.upload_chunk(&session, &path, 0, total).await.unwrap();
                assert_eq!(r.offset, 256 * 1024);
                let r = d.upload_chunk(&session, &path, 0, total).await.unwrap();
                assert_eq!(r.offset, 256 * 1024);
                let r = d.upload_chunk(&session, &path, 0, total).await.unwrap();
                assert_eq!(r.offset, 256 * 1024);
            })
            .await
            .expect("deadline");
        });
        assert_eq!(d.page().link().tokens.active(), 0);
        drop(d);
        assert_eq!(
            responder.join().unwrap(),
            vec!["token:262144", "token:262144", "inline", "inline"]
        );
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn wrapped_script_posts_result() {
        let js = wrap_script(42, "window.__driveyt.session()");
        assert!(js.contains("id: 42, ok: true"));
        assert!(js.contains("id: 42, ok: false"));
        assert!(js.contains("window.ipc.postMessage"));
        assert!(js.contains("__driveyt"));
        assert!(file_base_url().contains("/file/"));
    }
}
