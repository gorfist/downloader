//! `dl-cli`: drive the download engine from a terminal.
//!
//! ```text
//! dl-cli [--data DIR] [--dir DOWNLOAD_DIR] get URL [-c N] [--limit BYTES_PER_SEC] [--checksum ALGO:HEX]
//! dl-cli [--data DIR] resume [ID|all]
//! dl-cli [--data DIR] list [--json]
//! dl-cli [--data DIR] rm ID
//! ```
//!
//! Ctrl-C pauses cleanly; run `resume` to continue.

use engine::{
    Engine, EngineConfig, Tuning,
    shared::{
        AddRequest, DownloadId, DownloadState, format_bytes, format_duration, format_speed,
    },
};
use std::{path::PathBuf, process::ExitCode, time::Duration};

struct Args {
    data: PathBuf,
    dir: Option<PathBuf>,
    checkpoint_ms: Option<u64>,
    rest: Vec<String>,
}

fn usage() -> ExitCode {
    eprintln!(
        "usage:\n  dl-cli [--data DIR] [--dir DOWNLOAD_DIR] get URL [-c N] [--limit BPS] [--checksum ALGO:HEX]\n  dl-cli [--data DIR] resume [ID|all]\n  dl-cli [--data DIR] list [--json]\n  dl-cli [--data DIR] rm ID"
    );
    ExitCode::from(2)
}

fn parse_args() -> Option<Args> {
    let mut it = std::env::args().skip(1);
    let mut data = None;
    let mut dir = None;
    let mut checkpoint_ms = None;
    let mut rest = Vec::new();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--data" => data = Some(PathBuf::from(it.next()?)),
            "--dir" => dir = Some(PathBuf::from(it.next()?)),
            // For crash tests: checkpoint more often than the default 2 s.
            "--checkpoint-ms" => checkpoint_ms = it.next()?.parse().ok(),
            _ => rest.push(a),
        }
    }
    let data = data.unwrap_or_else(|| {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default()
            .join(".dl-cli")
    });
    Some(Args {
        data,
        dir,
        checkpoint_ms,
        rest,
    })
}

fn flag(rest: &[String], name: &str) -> Option<String> {
    rest.iter()
        .position(|a| a == name)
        .and_then(|i| rest.get(i + 1).cloned())
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "warn".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    let Some(args) = parse_args() else {
        return usage();
    };
    let Some(cmd) = args.rest.first().cloned() else {
        return usage();
    };
    let mut cfg = EngineConfig::new(&args.data);
    cfg.default_download_dir = args.dir.clone();
    if let Some(ms) = args.checkpoint_ms {
        cfg.tuning = Tuning {
            checkpoint_every: Duration::from_millis(ms),
            ..Tuning::default()
        };
    }
    let engine = match Engine::open(cfg).await {
        Ok(e) => e,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };
    let rest = &args.rest[1..];
    match cmd.as_str() {
        "get" => {
            let Some(url) = rest.first() else {
                return usage();
            };
            let mut req = AddRequest::now(url);
            req.max_connections = flag(rest, "-c").and_then(|v| v.parse().ok());
            req.speed_limit = flag(rest, "--limit").and_then(|v| v.parse().ok());
            req.checksum = flag(rest, "--checksum");
            let id = match engine.add(req) {
                Ok(id) => id,
                Err(e) => {
                    eprintln!("error: {e}");
                    return ExitCode::FAILURE;
                }
            };
            println!("id={id}");
            watch(&engine, vec![id]).await
        }
        "resume" => {
            let ids: Vec<DownloadId> = match rest.first().map(String::as_str) {
                None | Some("all") => engine
                    .list()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|d| d.state != DownloadState::Completed)
                    .map(|d| d.id)
                    .collect(),
                Some(id) => match id.parse() {
                    Ok(id) => vec![id],
                    Err(_) => return usage(),
                },
            };
            for &id in &ids {
                if let Err(e) = engine.start(id) {
                    eprintln!("download {id}: {e}");
                }
            }
            watch(&engine, ids).await
        }
        "list" => {
            let list = engine.list().unwrap_or_default();
            if rest.iter().any(|a| a == "--json") {
                println!("{}", serde_json::to_string_pretty(&list).unwrap());
            } else {
                for d in list {
                    let total = d.total.map(format_bytes).unwrap_or_else(|| "?".into());
                    println!(
                        "{:>4}  {:<11} {:>10} / {:<10} {}",
                        d.id,
                        d.state.label(),
                        format_bytes(d.downloaded),
                        total,
                        d.path()
                    );
                }
            }
            ExitCode::SUCCESS
        }
        "rm" => {
            let Some(id) = rest.first().and_then(|s| s.parse().ok()) else {
                return usage();
            };
            match engine.remove(id, false).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("error: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        _ => usage(),
    }
}

/// Print progress until every id is completed or failed. Ctrl-C pauses.
async fn watch(engine: &Engine, ids: Vec<DownloadId>) -> ExitCode {
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                eprintln!("\npausing…");
                engine.shutdown().await;
                for &id in &ids {
                    let _ = engine.pause(id).await;
                }
                return ExitCode::from(130);
            }
            _ = tick.tick() => {}
        }
        let progress = engine.progress();
        let mut done = 0;
        let mut failed = false;
        for &id in &ids {
            let Ok(d) = engine.get(id) else {
                done += 1;
                continue;
            };
            match d.state {
                DownloadState::Completed => done += 1,
                DownloadState::Failed => {
                    done += 1;
                    failed = true;
                }
                _ => {}
            }
            if let Some(p) = progress.iter().find(|p| p.id == id) {
                let pct = p
                    .total
                    .filter(|&t| t > 0)
                    .map(|t| format!("{:5.1}%", 100.0 * p.downloaded as f64 / t as f64))
                    .unwrap_or_else(|| "  ?  ".into());
                let eta = p.eta_secs.map(format_duration).unwrap_or_default();
                eprint!(
                    "\r[{id}] {pct} {} at {} with {} connections {eta}      ",
                    format_bytes(p.downloaded),
                    format_speed(p.speed),
                    p.connections
                );
            }
        }
        if done == ids.len() {
            eprintln!();
            for &id in &ids {
                if let Ok(d) = engine.get(id) {
                    match d.state {
                        DownloadState::Completed => println!("done: {}", d.path()),
                        _ => println!(
                            "failed: {} ({})",
                            d.url,
                            d.error.map(|e| e.message).unwrap_or_default()
                        ),
                    }
                }
            }
            engine.shutdown().await;
            return if failed {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            };
        }
    }
}
