//! Queue scheduler (Q-1..Q-4): starts queued items when their queue runs and
//! has free slots, follows schedules, and reports when a queue finishes.

use crate::{
    engine::{Inner, StopReason},
    store::DownloadRow,
};
use chrono::{Datelike, Local, NaiveTime, Timelike};
use shared::{DownloadState, EngineEvent, QueueId, Schedule};
use std::{collections::HashMap, sync::Arc, sync::atomic::Ordering, time::Duration};

pub(crate) fn parse_hhmm(s: &str) -> Option<NaiveTime> {
    let (h, m) = s.trim().split_once(':')?;
    NaiveTime::from_hms_opt(h.trim().parse().ok()?, m.trim().parse().ok()?, 0)
}

/// Is `now` inside the schedule's window? Without a stop time the window
/// runs from the start time to midnight. Windows may cross midnight.
pub(crate) fn in_window(s: &Schedule, weekday: u8, time: NaiveTime) -> bool {
    let Some(start) = parse_hhmm(&s.start) else {
        return false;
    };
    let day_ok = |d: u8| s.days.is_empty() || s.days.contains(&d);
    match s.stop.as_deref().and_then(parse_hhmm) {
        None => day_ok(weekday) && time >= start,
        Some(stop) if start <= stop => day_ok(weekday) && time >= start && time < stop,
        Some(stop) => {
            let yesterday = (weekday + 6) % 7;
            (day_ok(weekday) && time >= start) || (day_ok(yesterday) && time < stop)
        }
    }
}

/// Put a queue's running downloads back to `Queued` (stop time, Stop queue).
pub(crate) async fn requeue_running(inner: &Arc<Inner>, queue_id: QueueId) {
    let Ok(rows) = inner.store.list_downloads() else {
        return;
    };
    let ids: Vec<_> = rows
        .into_iter()
        .filter(|r| r.queue_id == Some(queue_id) && inner.is_active(r.id))
        .map(|r| r.id)
        .collect();
    inner.stop_tasks(&ids, StopReason::Requeue).await;
}

pub(crate) async fn queue_loop(inner: Arc<Inner>) {
    let mut windows: HashMap<QueueId, bool> = HashMap::new();
    loop {
        if inner.shutting_down.load(Ordering::SeqCst) {
            return;
        }
        tick(&inner, &mut windows).await;
        let kicked = inner.queue_kick.notified();
        tokio::select! {
            _ = kicked => {}
            _ = tokio::time::sleep(Duration::from_secs(1)) => {}
        }
    }
}

async fn tick(inner: &Arc<Inner>, windows: &mut HashMap<QueueId, bool>) {
    let (Ok(queues), Ok(rows)) = (inner.store.list_queues(), inner.store.list_downloads()) else {
        return;
    };
    let now = Local::now();
    let weekday = now.weekday().num_days_from_monday() as u8;
    let time = NaiveTime::from_hms_opt(now.hour(), now.minute(), now.second()).unwrap_or_default();

    for mut q in queues {
        // Schedule transitions.
        if let Some(s) = q.schedule.clone() {
            let inside = in_window(&s, weekday, time);
            let was = windows.insert(q.id, inside);
            let opened = match was {
                Some(false) => inside,
                // App launched inside a start/stop window: join it.
                None => inside && s.stop.is_some(),
                Some(true) => false,
            };
            let closed = was == Some(true) && !inside && s.stop.is_some();
            if opened && !q.running {
                q.running = true;
                let _ = inner.store.set_queue_running(q.id, true);
                inner.queue_runs.lock().unwrap().insert(q.id, 0);
                inner.emit(EngineEvent::QueuesChanged);
                tracing::info!(queue = q.id, "schedule started queue");
            }
            if closed && q.running {
                q.running = false;
                let _ = inner.store.set_queue_running(q.id, false);
                requeue_running(inner, q.id).await;
                inner.emit(EngineEvent::QueuesChanged);
                tracing::info!(queue = q.id, "schedule stopped queue");
                continue;
            }
        }
        if !q.running {
            continue;
        }

        let in_queue: Vec<_> = rows.iter().filter(|r| r.queue_id == Some(q.id)).collect();
        let active = in_queue.iter().filter(|r| inner.is_active(r.id)).count();
        let mut waiting: Vec<_> = in_queue
            .iter()
            .filter(|r| r.state == DownloadState::Queued && !inner.is_active(r.id))
            .collect();
        waiting.sort_by_key(|r| (r.queue_pos, r.id));

        let slots = (q.max_concurrent.max(1) as usize).saturating_sub(active);
        let mut starting = 0;
        for r in &waiting {
            if starting == slots {
                break;
            }
            if inner.try_start(r.id, false) {
                starting += 1;
            }
        }
        if starting > 0 {
            *inner.queue_runs.lock().unwrap().entry(q.id).or_insert(0) += starting;
        }

        if active == 0 && waiting.is_empty() {
            let _ = inner.store.set_queue_running(q.id, false);
            let ran = inner.queue_runs.lock().unwrap().remove(&q.id).unwrap_or(0);
            inner.emit(EngineEvent::QueuesChanged);
            // Items the user paused mean the queue didn't really finish: stop
            // quietly instead of running its action (which may shut down).
            let paused = in_queue.iter().any(|r| r.state == DownloadState::Paused);
            if ran > 0 && !paused {
                inner.emit(EngineEvent::QueueFinished {
                    queue_id: q.id,
                    name: q.name.clone(),
                    action: q.on_complete,
                });
            }
        }
    }

    start_pooled(inner, &rows);
}

/// Start "start now" downloads (Queued, outside a queue, or queue members the
/// user started by hand) while fewer than `max_concurrent_downloads` run.
fn start_pooled(inner: &Arc<Inner>, rows: &[DownloadRow]) {
    let limit = inner.settings().max_concurrent_downloads.max(1) as usize;
    let mut slots = limit.saturating_sub(inner.pooled_count());
    if slots == 0 {
        return;
    }
    let start_now = inner.start_now.lock().unwrap().clone();
    let mut waiting: Vec<&DownloadRow> = rows
        .iter()
        .filter(|r| {
            r.state == DownloadState::Queued
                && (r.queue_id.is_none() || start_now.contains(&r.id))
                && !inner.is_active(r.id)
        })
        .collect();
    waiting.sort_by_key(|r| r.id);
    for r in waiting {
        if slots == 0 {
            break;
        }
        if inner.try_start(r.id, true) {
            inner.start_now.lock().unwrap().remove(&r.id);
            slots -= 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> NaiveTime {
        parse_hhmm(s).unwrap()
    }

    #[test]
    fn windows() {
        let s = Schedule {
            start: "01:00".into(),
            stop: Some("07:00".into()),
            days: vec![],
        };
        assert!(in_window(&s, 0, t("01:00")));
        assert!(in_window(&s, 0, t("06:59")));
        assert!(!in_window(&s, 0, t("07:00")));
        assert!(!in_window(&s, 0, t("00:59")));

        let overnight = Schedule {
            start: "22:00".into(),
            stop: Some("06:00".into()),
            days: vec![4], // Friday night
        };
        assert!(in_window(&overnight, 4, t("23:00")));
        assert!(in_window(&overnight, 5, t("05:00"))); // Saturday morning
        assert!(!in_window(&overnight, 5, t("23:00")));
        assert!(!in_window(&overnight, 4, t("05:00")));

        let start_only = Schedule {
            start: "09:30".into(),
            stop: None,
            days: vec![0, 1, 2, 3, 4],
        };
        assert!(in_window(&start_only, 2, t("10:00")));
        assert!(!in_window(&start_only, 6, t("10:00")));
        assert!(!in_window(&start_only, 2, t("09:00")));
    }
}
