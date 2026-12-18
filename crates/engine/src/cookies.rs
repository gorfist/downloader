//! Site cookie jars (NET-5, NET-6), encrypted at rest with XChaCha20-Poly1305.
//! The key lives in the secret store (OS keychain in the app); jars can be
//! larger than a keychain item allows, so the ciphertext goes in SQLite.

use crate::{
    engine::Inner,
    error::{EngineError, Result},
    secrets::VAULT_KEY_KEY,
};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, AeadCore, KeyInit, OsRng},
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cookie {
    pub domain: String,
    pub path: String,
    pub secure: bool,
    pub expires: i64,
    pub name: String,
    pub value: String,
}

fn vault_key(pattern: &str) -> String {
    format!("cookies:{}", pattern.trim().to_ascii_lowercase())
}

fn cipher(inner: &Inner) -> Result<XChaCha20Poly1305> {
    let key_hex = match inner.secrets.get(VAULT_KEY_KEY) {
        Some(k) => k,
        None => {
            let key = XChaCha20Poly1305::generate_key(&mut OsRng);
            let k = hex::encode(key);
            inner
                .secrets
                .set(VAULT_KEY_KEY, &k)
                .map_err(EngineError::Invalid)?;
            k
        }
    };
    let bytes = hex::decode(key_hex.trim())
        .map_err(|_| EngineError::Invalid("stored vault key is damaged".into()))?;
    XChaCha20Poly1305::new_from_slice(&bytes)
        .map_err(|_| EngineError::Invalid("stored vault key is damaged".into()))
}

/// Parse a Netscape cookies.txt, or a `Cookie:` header value (`a=b; c=d`).
pub fn parse(text: &str, default_domain: &str) -> Vec<Cookie> {
    let looks_netscape = text.lines().any(|l| {
        let l = l.strip_prefix("#HttpOnly_").unwrap_or(l);
        !l.starts_with('#') && l.split('\t').count() >= 7
    });
    if looks_netscape {
        text.lines()
            .filter_map(|line| {
                let line = line.trim_end_matches(['\r', '\n']);
                let line = line.strip_prefix("#HttpOnly_").unwrap_or(line);
                if line.starts_with('#') || line.trim().is_empty() {
                    return None;
                }
                let f: Vec<&str> = line.split('\t').collect();
                if f.len() < 7 {
                    return None;
                }
                Some(Cookie {
                    domain: f[0].trim().to_string(),
                    path: f[2].trim().to_string(),
                    secure: f[3].eq_ignore_ascii_case("TRUE"),
                    expires: f[4].trim().parse().unwrap_or(0),
                    name: f[5].to_string(),
                    value: f[6].to_string(),
                })
            })
            .collect()
    } else {
        let header = text.trim();
        let header = header
            .strip_prefix("Cookie:")
            .or_else(|| header.strip_prefix("cookie:"))
            .unwrap_or(header);
        header
            .split(';')
            .filter_map(|pair| {
                let (n, v) = pair.split_once('=')?;
                let n = n.trim();
                (!n.is_empty()).then(|| Cookie {
                    domain: default_domain.to_string(),
                    path: "/".into(),
                    secure: false,
                    expires: 0,
                    name: n.to_string(),
                    value: v.trim().to_string(),
                })
            })
            .collect()
    }
}

/// Does a cookie domain belong to the site pattern?
fn domain_matches(cookie_domain: &str, pattern: &str) -> bool {
    let d = cookie_domain.trim_start_matches('.').to_ascii_lowercase();
    let base = pattern
        .trim()
        .trim_start_matches("*.")
        .to_ascii_lowercase();
    d == base || d.ends_with(&format!(".{base}")) || base.ends_with(&format!(".{d}"))
}

pub(crate) fn save(inner: &Inner, pattern: &str, cookies: &[Cookie]) -> Result<()> {
    let cipher = cipher(inner)?;
    let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
    let plain = serde_json::to_vec(cookies).map_err(|e| EngineError::Invalid(e.to_string()))?;
    let data = cipher
        .encrypt(&nonce, plain.as_ref())
        .map_err(|_| EngineError::Invalid("encryption failed".into()))?;
    inner.store.vault_put(&vault_key(pattern), &nonce, &data)
}

pub(crate) fn load(inner: &Inner, pattern: &str) -> Result<Vec<Cookie>> {
    let Some((nonce, data)) = inner.store.vault_get(&vault_key(pattern))? else {
        return Ok(Vec::new());
    };
    if nonce.len() != 24 {
        return Ok(Vec::new());
    }
    let cipher = cipher(inner)?;
    let plain = cipher
        .decrypt(XNonce::from_slice(&nonce), data.as_ref())
        .map_err(|_| EngineError::Invalid("saved cookies can't be decrypted".into()))?;
    Ok(serde_json::from_slice(&plain).unwrap_or_default())
}

pub(crate) fn import(inner: &Inner, pattern: &str, text: &str) -> Result<usize> {
    let base = pattern.trim().trim_start_matches("*.");
    let all = parse(text, base);
    let now = crate::store::now_ts();
    let keep: Vec<Cookie> = all
        .into_iter()
        .filter(|c| domain_matches(&c.domain, pattern))
        .filter(|c| c.expires == 0 || c.expires > now)
        .collect();
    if keep.is_empty() {
        return Err(EngineError::Invalid(format!(
            "No cookies for {pattern} were found in what you pasted."
        )));
    }
    save(inner, pattern, &keep)?;
    Ok(keep.len())
}

pub(crate) fn forget(inner: &Inner, pattern: &str) -> Result<()> {
    inner.store.vault_delete(&vault_key(pattern))
}

pub(crate) fn cookie_header_for(inner: &Inner, pattern: &str) -> Option<String> {
    let cookies = load(inner, pattern).ok()?;
    let now = crate::store::now_ts();
    let parts: Vec<String> = cookies
        .iter()
        .filter(|c| c.expires == 0 || c.expires > now)
        .map(|c| format!("{}={}", c.name, c.value))
        .collect();
    (!parts.is_empty()).then(|| parts.join("; "))
}

/// Netscape cookies.txt text, for handing a jar to yt-dlp.
pub(crate) fn to_netscape(cookies: &[Cookie]) -> String {
    let mut out = String::from("# Netscape HTTP Cookie File\n");
    for c in cookies {
        let domain = if c.domain.starts_with('.') {
            c.domain.clone()
        } else {
            format!(".{}", c.domain)
        };
        out.push_str(&format!(
            "{domain}\tTRUE\t{}\t{}\t{}\t{}\t{}\n",
            if c.path.is_empty() { "/" } else { &c.path },
            if c.secure { "TRUE" } else { "FALSE" },
            c.expires,
            c.name,
            c.value
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_header() {
        let c = parse("Cookie: a=1; b = two ;c=", "example.com");
        assert_eq!(c.len(), 3);
        assert_eq!(c[1].name, "b");
        assert_eq!(c[1].value, "two");
        assert_eq!(c[0].domain, "example.com");
    }

    #[test]
    fn parses_netscape() {
        let txt = "# Netscape HTTP Cookie File\n.example.com\tTRUE\t/\tTRUE\t0\tsid\tabc\n#HttpOnly_.other.org\tTRUE\t/\tFALSE\t0\tx\ty\n";
        let c = parse(txt, "");
        assert_eq!(c.len(), 2);
        assert!(c[0].secure);
        assert_eq!(c[1].domain, ".other.org");
        assert!(domain_matches(".example.com", "*.example.com"));
        assert!(domain_matches("cdn.example.com", "example.com"));
        assert!(!domain_matches(".other.org", "example.com"));
        let back = parse(&to_netscape(&c), "");
        assert_eq!(back.len(), 2);
    }
}
