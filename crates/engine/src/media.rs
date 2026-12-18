//! Media downloads through yt-dlp (§4.9). Filled in during M4.

use crate::{
    engine::{Inner, Live},
    error::{TransferError, user_err},
    store::DownloadRow,
};
use serde::{Deserialize, Serialize};
use shared::{ErrorCode, MediaSelection};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Persisted in `downloads.media_json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct MediaState {
    pub selection: MediaSelection,
}

impl MediaState {
    pub fn new(selection: MediaSelection) -> Self {
        Self { selection }
    }
}

pub(crate) async fn run_media(
    _inner: &Arc<Inner>,
    _row: DownloadRow,
    _cancel: &CancellationToken,
    _live: &Arc<Live>,
) -> Result<(), TransferError> {
    Err(TransferError::Fatal(user_err(
        ErrorCode::Media,
        "Media downloads are not available yet.",
    )))
}

pub(crate) fn remove_part_files(_row: &DownloadRow) {}

pub(crate) fn reset(_inner: &Inner, _row: &DownloadRow) {}
