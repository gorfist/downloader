//! Optional checksum verification after download (ENG-34).

use crate::error::user_err;
use md5::Md5;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use shared::{ErrorCode, UserError};
use std::{io::Read, path::Path};

/// Parse `sha256:<hex>`, `sha1:<hex>`, `md5:<hex>` or a bare hex digest
/// (algorithm guessed from its length).
pub fn parse(spec: &str) -> Result<(&'static str, String), UserError> {
    let spec = spec.trim();
    let (algo, hex) = match spec.split_once(':') {
        Some((a, h)) => (a.trim().to_ascii_lowercase(), h.trim().to_ascii_lowercase()),
        None => {
            let h = spec.to_ascii_lowercase();
            let a = match h.len() {
                64 => "sha256",
                40 => "sha1",
                32 => "md5",
                _ => "",
            };
            (a.to_string(), h)
        }
    };
    if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(user_err(ErrorCode::Other, "The checksum must be hexadecimal."));
    }
    let algo = match (algo.as_str(), hex.len()) {
        ("sha256" | "sha-256", 64) => "sha256",
        ("sha1" | "sha-1", 40) => "sha1",
        ("md5", 32) => "md5",
        _ => {
            return Err(user_err(
                ErrorCode::Other,
                "Use an MD5, SHA-1 or SHA-256 checksum, like sha256:abc123…",
            ));
        }
    };
    Ok((algo, hex))
}

fn hash_file<D: Digest>(path: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut h = D::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

pub fn verify(path: &Path, spec: &str) -> Result<bool, UserError> {
    let (algo, expected) = parse(spec)?;
    let actual = match algo {
        "sha256" => hash_file::<Sha256>(path),
        "sha1" => hash_file::<Sha1>(path),
        _ => hash_file::<Md5>(path),
    }
    .map_err(|e| crate::error::io_user_error(&e))?;
    Ok(actual == expected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_specs() {
        assert_eq!(parse("MD5:ABCDEF0123456789abcdef0123456789").unwrap().0, "md5");
        assert_eq!(parse(&"a".repeat(64)).unwrap().0, "sha256");
        assert!(parse("sha256:xyz").is_err());
        assert!(parse("sha256:abcd").is_err());
    }

    #[test]
    fn verifies_files() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("f");
        std::fs::write(&p, b"hello").unwrap();
        assert!(verify(&p, "md5:5d41402abc4b2a76b9719d911017c592").unwrap());
        assert!(
            verify(
                &p,
                "sha256:2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
            )
            .unwrap()
        );
        assert!(!verify(&p, "sha1:0000000000000000000000000000000000000000").unwrap());
    }
}
