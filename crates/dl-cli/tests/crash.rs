//! US-3: kill -9 at random points; every relaunch resumes from its
//! checkpoint, the checkpointed bytes are always correct on disk, and the
//! final file is intact.

use rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Seek, SeekFrom},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use test_server::{TestServer, content};

const MIB: u64 = 1024 * 1024;

fn segments(db: &Path) -> Vec<(u64, u64, u64)> {
    let Ok(c) = Connection::open(db) else {
        return Vec::new();
    };
    let Ok(mut st) = c.prepare("SELECT start, end_, written FROM segments ORDER BY start") else {
        return Vec::new();
    };
    st.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)? as u64,
            r.get::<_, i64>(1)? as u64,
            r.get::<_, i64>(2)? as u64,
        ))
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

/// Every byte the database says is written must be correct in the .part file.
fn verify_checkpoint(part: &Path, segs: &[(u64, u64, u64)], seed: u64) -> u64 {
    let mut f = std::fs::File::open(part).expect("part file exists when segments do");
    let mut done = 0;
    for &(start, _end, written) in segs {
        let len = (written - start) as usize;
        if len == 0 {
            continue;
        }
        let mut buf = vec![0u8; len];
        f.seek(SeekFrom::Start(start)).unwrap();
        f.read_exact(&mut buf).unwrap();
        assert!(
            buf == content(seed, start, len),
            "corrupt bytes in checkpointed range {start}..{written}"
        );
        done += len as u64;
    }
    done
}

#[test]
fn us3_survives_repeated_kill_9() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = rt.block_on(TestServer::start());
    let size = 48 * MIB;
    let url = server.url(&format!("/f/crash.bin?size={size}&rate={}", 512 * 1024));
    let seed = server.state.seed("crash.bin");

    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    let dl = tmp.path().join("dl");
    let db = data.join("downloader.db");
    let part = dl.join("crash.bin.part");
    let bin = env!("CARGO_BIN_EXE_dl-cli");
    let run = |args: &[&str]| {
        let mut cmd = Command::new(bin);
        cmd.arg("--data")
            .arg(&data)
            .arg("--dir")
            .arg(&dl)
            .arg("--checkpoint-ms")
            .arg("300")
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd.spawn().expect("spawn dl-cli")
    };

    let mut last_done = 0u64;
    let mut kills = 0;
    let mut first = true;
    while kills < 20 {
        let mut child = if first {
            run(&["get", &url, "-c", "4"])
        } else {
            run(&["resume", "all"])
        };
        first = false;
        std::thread::sleep(Duration::from_millis(600 + fastrand::u64(..1000)));
        if child.try_wait().unwrap().is_some() {
            break; // finished before we could kill it
        }
        child.kill().unwrap(); // SIGKILL
        child.wait().unwrap();
        kills += 1;

        let segs = segments(&db);
        if segs.is_empty() {
            assert_eq!(last_done, 0, "progress vanished after a checkpoint existed");
            continue;
        }
        let done = verify_checkpoint(&part, &segs, seed);
        assert!(
            done >= last_done,
            "progress went backwards: {done} < {last_done}"
        );
        last_done = done;
    }
    assert!(kills >= 10, "only {kills} kills happened");
    assert!(last_done > 0, "no checkpoint was ever written");

    // Let it finish.
    let start = Instant::now();
    let mut child = run(&["resume", "all"]);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success(), "final run failed: {status}");
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(120), "final run timed out");
        std::thread::sleep(Duration::from_millis(100));
    }
    let bytes = std::fs::read(dl.join("crash.bin")).unwrap();
    assert_eq!(bytes.len() as u64, size);
    assert_eq!(
        hex::encode(Sha256::digest(&bytes)),
        server.state.sha256("crash.bin", size)
    );
    println!("survived {kills} kills; last checkpoint before finish: {last_done} bytes");
}
