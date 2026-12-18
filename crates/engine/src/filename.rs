//! File names: detection from headers and URLs, and making them safe on every OS.

use percent_encoding::percent_decode_str;
use std::path::{Path, PathBuf};

pub const PART_SUFFIX: &str = ".part";

/// Windows `MAX_PATH`. We keep full paths (including `.part`) below it.
const MAX_PATH: usize = 259;
const MAX_NAME_BYTES: usize = 200;

const RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Make a name that is valid on Windows, macOS and Linux.
pub fn sanitize(name: &str) -> String {
    let mut out: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    out = out.trim().trim_end_matches(['.', ' ']).to_string();
    out = out.trim_start_matches('.').to_string(); // no hidden / dot-only names
    if out.is_empty() {
        out = "download".into();
    }
    let stem = out.split('.').next().unwrap_or("").trim_end();
    if RESERVED.iter().any(|r| r.eq_ignore_ascii_case(stem)) {
        out = format!("_{out}");
    }
    truncate_name(&out, MAX_NAME_BYTES)
}

/// Shorten the stem (keeping the extension) so the name fits in `max_bytes`.
pub fn truncate_name(name: &str, max_bytes: usize) -> String {
    if name.len() <= max_bytes {
        return name.to_string();
    }
    let (stem, ext) = split_ext(name);
    let ext_part = if ext.is_empty() {
        String::new()
    } else {
        format!(".{ext}")
    };
    let budget = max_bytes.saturating_sub(ext_part.len()).max(1);
    let mut cut = budget.min(stem.len());
    while cut > 0 && !stem.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}{}", &stem[..cut], ext_part)
}

/// Split `a.tar.gz` into (`a.tar`, `gz`). Names without a dot have no extension.
pub fn split_ext(name: &str) -> (&str, &str) {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() && ext.len() <= 10 => {
            (stem, ext)
        }
        _ => (name, ""),
    }
}

/// Shorten `name` so `dir/name.part` stays under Windows `MAX_PATH`.
pub fn fit_path(dir: &Path, name: &str) -> String {
    let dir_len = dir.as_os_str().len() + 1;
    let budget = MAX_PATH.saturating_sub(dir_len + PART_SUFFIX.len());
    if budget < 8 {
        return truncate_name(name, 8);
    }
    truncate_name(name, budget)
}

/// `name`, or `name (1).ext`, `name (2).ext`, ... — the first that `taken` says is free.
pub fn unique_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(name) {
        return name.to_string();
    }
    let (stem, ext) = split_ext(name);
    for n in 1..10_000 {
        let candidate = if ext.is_empty() {
            format!("{stem} ({n})")
        } else {
            format!("{stem} ({n}).{ext}")
        };
        if !taken(&candidate) {
            return candidate;
        }
    }
    format!("{stem}-{}", fastrand::u64(..))
}

/// The `.part` file for a final path.
pub fn part_path(final_path: &Path) -> PathBuf {
    let mut s = final_path.as_os_str().to_owned();
    s.push(PART_SUFFIX);
    PathBuf::from(s)
}

/// File name from a `Content-Disposition` header (RFC 6266, incl. `filename*`).
pub fn from_content_disposition(value: &str) -> Option<String> {
    let mut plain: Option<String> = None;
    let mut extended: Option<String> = None;
    for part in split_params(value) {
        let Some((key, val)) = part.split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let val = val.trim();
        if key == "filename*" {
            // charset'lang'percent-encoded
            let mut it = val.splitn(3, '\'');
            let charset = it.next().unwrap_or("").to_ascii_lowercase();
            let _lang = it.next();
            if let Some(enc) = it.next() {
                let bytes: Vec<u8> = percent_decode_str(enc.trim_matches('"')).collect();
                let s = if charset == "utf-8" || charset.is_empty() {
                    String::from_utf8_lossy(&bytes).into_owned()
                } else {
                    // ISO-8859-1: bytes map directly to code points
                    bytes.iter().map(|&b| b as char).collect()
                };
                if !s.trim().is_empty() {
                    extended = Some(s);
                }
            }
        } else if key == "filename" {
            let v = unquote(val);
            if !v.trim().is_empty() {
                plain = Some(v);
            }
        }
    }
    let name = extended.or(plain)?;
    // Never trust a path from the server: keep the last component only.
    let last = name.rsplit(['/', '\\']).next().unwrap_or(&name).to_string();
    (!last.trim().is_empty()).then_some(last)
}

fn split_params(value: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut escaped = false;
    for c in value.chars() {
        if escaped {
            cur.push(c);
            escaped = false;
            continue;
        }
        match c {
            '\\' if in_quotes => {
                cur.push(c);
                escaped = true;
            }
            '"' => {
                in_quotes = !in_quotes;
                cur.push(c);
            }
            ';' if !in_quotes => {
                out.push(std::mem::take(&mut cur));
            }
            c => cur.push(c),
        }
    }
    out.push(cur);
    out
}

fn unquote(v: &str) -> String {
    let v = v.trim();
    if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
        let inner = &v[1..v.len() - 1];
        let mut out = String::new();
        let mut esc = false;
        for c in inner.chars() {
            if esc {
                out.push(c);
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else {
                out.push(c);
            }
        }
        out
    } else {
        v.to_string()
    }
}

/// Last path segment of a URL, percent-decoded.
pub fn from_url(url: &url::Url) -> Option<String> {
    let seg = url.path_segments()?.rev().find(|s| !s.is_empty())?;
    let decoded = percent_decode_str(seg).decode_utf8_lossy().into_owned();
    (!decoded.trim().is_empty()).then_some(decoded)
}

/// Extension for common MIME types, used when the name has none.
pub fn ext_for_mime(content_type: &str) -> Option<&'static str> {
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    Some(match mime.as_str() {
        "application/zip" => "zip",
        "application/pdf" => "pdf",
        "application/x-7z-compressed" => "7z",
        "application/x-rar-compressed" | "application/vnd.rar" => "rar",
        "application/gzip" | "application/x-gzip" => "gz",
        "application/x-tar" => "tar",
        "application/x-xz" => "xz",
        "application/x-msdownload" | "application/x-msdos-program" => "exe",
        "application/x-msi" => "msi",
        "application/x-apple-diskimage" => "dmg",
        "application/vnd.android.package-archive" => "apk",
        "application/json" => "json",
        "application/xml" | "text/xml" => "xml",
        "text/plain" => "txt",
        "text/csv" => "csv",
        "text/html" => "html",
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        "audio/mpeg" => "mp3",
        "audio/mp4" => "m4a",
        "audio/ogg" => "ogg",
        "audio/flac" => "flac",
        "audio/wav" | "audio/x-wav" => "wav",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "video/x-matroska" => "mkv",
        "video/quicktime" => "mov",
        _ => return None,
    })
}

/// Decide the file name from what the server told us.
pub fn detect(
    disposition: Option<&str>,
    final_url: &url::Url,
    content_type: Option<&str>,
) -> String {
    let mut name = disposition
        .and_then(from_content_disposition)
        .or_else(|| from_url(final_url))
        .unwrap_or_else(|| "download".into());
    if split_ext(&name).1.is_empty() {
        if let Some(ext) = content_type.and_then(ext_for_mime) {
            name = format!("{name}.{ext}");
        }
    }
    sanitize(&name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_windows_rules() {
        assert_eq!(sanitize("a<b>c:d\"e/f\\g|h?i*j.txt"), "a_b_c_d_e_f_g_h_i_j.txt");
        assert_eq!(sanitize("CON"), "_CON");
        assert_eq!(sanitize("con.txt"), "_con.txt");
        assert_eq!(sanitize("LPT9.tar.gz"), "_LPT9.tar.gz");
        assert_eq!(sanitize("CONSOLE.txt"), "CONSOLE.txt");
        assert_eq!(sanitize("trailing. . "), "trailing");
        assert_eq!(sanitize("..."), "download");
        assert_eq!(sanitize("tab\there"), "tab_here");
        assert_eq!(sanitize("  "), "download");
    }

    #[test]
    fn truncates_keeping_extension() {
        let long = format!("{}.zip", "a".repeat(400));
        let s = sanitize(&long);
        assert!(s.len() <= 200);
        assert!(s.ends_with(".zip"));
        let uni = format!("{}.mp4", "é".repeat(300));
        let s = sanitize(&uni);
        assert!(s.len() <= 200 && s.ends_with(".mp4"));
    }

    #[test]
    fn path_fits_max_path() {
        let dir = PathBuf::from(format!("C:/{}", "d".repeat(200)));
        let name = fit_path(&dir, &format!("{}.iso", "n".repeat(100)));
        assert!(dir.as_os_str().len() + 1 + name.len() + PART_SUFFIX.len() <= MAX_PATH);
        assert!(name.ends_with(".iso"));
    }

    #[test]
    fn content_disposition() {
        assert_eq!(
            from_content_disposition("attachment; filename=\"a b.zip\"").as_deref(),
            Some("a b.zip")
        );
        assert_eq!(
            from_content_disposition(
                "attachment; filename=\"fallback.bin\"; filename*=UTF-8''%E2%82%AC%20rates.pdf"
            )
            .as_deref(),
            Some("€ rates.pdf")
        );
        assert_eq!(
            from_content_disposition("attachment; filename=../../etc/passwd").as_deref(),
            Some("passwd")
        );
        assert_eq!(
            from_content_disposition("inline; filename=\"semi;colon.txt\"").as_deref(),
            Some("semi;colon.txt")
        );
        assert_eq!(from_content_disposition("attachment"), None);
    }

    #[test]
    fn names_from_urls() {
        let u = url::Url::parse("https://x.com/dir/My%20File.tar.gz?x=1").unwrap();
        assert_eq!(detect(None, &u, None), "My File.tar.gz");
        let u = url::Url::parse("https://x.com/").unwrap();
        assert_eq!(detect(None, &u, Some("application/pdf")), "download.pdf");
        let u = url::Url::parse("https://x.com/get").unwrap();
        assert_eq!(detect(None, &u, Some("application/zip")), "get.zip");
    }

    #[test]
    fn unique_names() {
        let taken = ["a.zip", "a (1).zip"];
        assert_eq!(unique_name("a.zip", |n| taken.contains(&n)), "a (2).zip");
        assert_eq!(unique_name("b.zip", |n| taken.contains(&n)), "b.zip");
        assert_eq!(unique_name("README", |n| n == "README"), "README (1)");
    }
}
