use std::path::{Path, PathBuf};
use std::process::Command;

pub const STUDIO_START_URL: &str = "https://studio.youtube.com/";
pub const DEFAULT_PORT: u16 = 9222;

/// Command line for a separate Chrome instance with remote debugging on a dedicated
/// DriveYT profile dir, so the user's everyday Chrome profile is never touched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChromeLaunch {
    pub chrome_path: PathBuf,
    pub port: u16,
    pub profile_dir: PathBuf,
    pub start_url: String,
}

impl ChromeLaunch {
    pub fn new(
        chrome_path: impl Into<PathBuf>,
        debug_url: &str,
        profile_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            chrome_path: chrome_path.into(),
            port: port_from_debug_url(debug_url).unwrap_or(DEFAULT_PORT),
            profile_dir: profile_dir.into(),
            start_url: STUDIO_START_URL.into(),
        }
    }

    pub fn args(&self) -> Vec<String> {
        vec![
            format!("--remote-debugging-port={}", self.port),
            "--remote-debugging-address=127.0.0.1".into(),
            format!("--user-data-dir={}", self.profile_dir.display()),
            "--no-first-run".into(),
            "--no-default-browser-check".into(),
            self.start_url.clone(),
        ]
    }

    pub fn command(&self) -> Command {
        let mut c = Command::new(&self.chrome_path);
        c.args(self.args());
        c
    }

    pub fn display(&self) -> String {
        let mut parts = vec![quote(&self.chrome_path.display().to_string())];
        parts.extend(self.args().iter().map(|a| quote(a)));
        parts.join(" ")
    }
}

fn quote(s: &str) -> String {
    if s.contains(' ') {
        format!("\"{s}\"")
    } else {
        s.to_string()
    }
}

/// Only loopback debug URLs are accepted; a launched Chrome always listens on 127.0.0.1.
pub fn port_from_debug_url(url: &str) -> Option<u16> {
    let rest = url
        .trim()
        .strip_prefix("http://")
        .or_else(|| url.trim().strip_prefix("ws://"))?;
    let authority = rest.split('/').next()?;
    let (host, port) = authority.rsplit_once(':')?;
    if !matches!(host, "127.0.0.1" | "localhost" | "[::1]") {
        return None;
    }
    port.parse().ok().filter(|p| *p != 0)
}

pub fn chrome_candidates(env: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if cfg!(windows) {
        for var in ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"] {
            if let Some(base) = env(var) {
                out.push(Path::new(&base).join("Google/Chrome/Application/chrome.exe"));
            }
        }
    } else if cfg!(target_os = "macos") {
        out.push("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".into());
    } else {
        for p in [
            "/usr/bin/google-chrome",
            "/usr/bin/google-chrome-stable",
            "/usr/bin/chromium",
            "/usr/bin/chromium-browser",
        ] {
            out.push(p.into());
        }
    }
    out
}

/// Explicit path wins; otherwise the first existing well-known install location.
pub fn find_chrome(explicit: &str) -> Option<PathBuf> {
    if !explicit.trim().is_empty() {
        return Some(PathBuf::from(explicit.trim()));
    }
    chrome_candidates(&|k| std::env::var(k).ok())
        .into_iter()
        .find(|p| p.exists())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_args_with_dedicated_profile() {
        let l = ChromeLaunch::new(
            "C:/chrome.exe",
            "http://127.0.0.1:9333",
            "D:/DriveYT/chrome-profile",
        );
        assert_eq!(
            l.args(),
            vec![
                "--remote-debugging-port=9333",
                "--remote-debugging-address=127.0.0.1",
                "--user-data-dir=D:/DriveYT/chrome-profile",
                "--no-first-run",
                "--no-default-browser-check",
                "https://studio.youtube.com/",
            ]
        );
        assert_eq!(l.command().get_args().count(), 6);
    }

    #[test]
    fn display_quotes_spaces() {
        let l = ChromeLaunch::new(
            "C:/Program Files/chrome.exe",
            "http://localhost:9222",
            "C:/a b",
        );
        let d = l.display();
        assert!(d.starts_with("\"C:/Program Files/chrome.exe\" --remote-debugging-port=9222"));
        assert!(d.contains("\"--user-data-dir=C:/a b\""));
    }

    #[test]
    fn parses_port() {
        assert_eq!(port_from_debug_url("http://127.0.0.1:9222"), Some(9222));
        assert_eq!(
            port_from_debug_url("ws://localhost:9400/devtools/browser/x"),
            Some(9400)
        );
        assert_eq!(port_from_debug_url("http://10.0.0.2:9222"), None);
        assert_eq!(port_from_debug_url("http://127.0.0.1"), None);
        assert_eq!(port_from_debug_url("127.0.0.1:9222"), None);
        let l = ChromeLaunch::new("c", "garbage", "p");
        assert_eq!(l.port, DEFAULT_PORT);
    }

    #[test]
    fn candidates_and_explicit() {
        let env = |k: &str| (k == "LOCALAPPDATA").then(|| "L".to_string());
        let c = chrome_candidates(&env);
        assert!(!c.is_empty());
        assert_eq!(find_chrome(" X:/c.exe "), Some(PathBuf::from("X:/c.exe")));
    }
}
