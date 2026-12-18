//! Download-origin markers (FILE-7): macOS quarantine, Windows Mark of the Web,
//! so Gatekeeper and SmartScreen check downloaded programs as they would after
//! a browser download.

use std::path::Path;

#[allow(unused_variables)]
pub fn mark_origin(path: &Path, url: &str) {
    #[cfg(target_os = "macos")]
    {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let value = format!("0081;{ts:08x};Downloader;");
        if let Err(e) = xattr::set(path, "com.apple.quarantine", value.as_bytes()) {
            tracing::debug!("could not set quarantine attribute: {e}");
        }
    }
    #[cfg(windows)]
    {
        let mut ads = path.as_os_str().to_owned();
        ads.push(":Zone.Identifier");
        // Only http(s) URLs end up here; strip credentials if any.
        let host_url = url::Url::parse(url)
            .map(|mut u| {
                let _ = u.set_username("");
                let _ = u.set_password(None);
                u.to_string()
            })
            .unwrap_or_default();
        let body = format!("[ZoneTransfer]\r\nZoneId=3\r\nHostUrl={host_url}\r\n");
        if let Err(e) = std::fs::write(std::path::PathBuf::from(ads), body) {
            tracing::debug!("could not write Zone.Identifier: {e}");
        }
    }
}
