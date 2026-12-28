//! Receiving a controller restore upload: count bytes as they stream in so the raw body cannot
//! exceed the cap (which `DefaultBodyLimit` does not enforce), check it against a declared
//! `Content-Length`, and clean up on error.

use std::{
    os::unix::fs::OpenOptionsExt as _,
    path::{Path, PathBuf},
};

use axum::body::Body;
use http_body_util::BodyExt as _;
use tokio::io::AsyncWriteExt as _;

#[derive(Debug)]
pub(super) enum UploadError {
    TooLarge,
    Mismatch { declared: u64, actual: u64 },
    Io(std::io::Error),
    Incomplete(String),
}

/// Removes the partial upload unless disarmed: on an error, or when the handler is cancelled
/// (the future dropped while the body is still streaming).
pub(super) struct PartGuard {
    path: PathBuf,
    armed: bool,
}

impl PartGuard {
    pub(super) fn new(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            armed: true,
        }
    }

    pub(super) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PartGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Streams `body` into `part`, counting bytes so the cap holds even though a raw body ignores
/// `DefaultBodyLimit`, and checking it against a declared `Content-Length`. The part is created
/// exclusively with mode 0600 (so a symlink or stale file is not followed or truncated), and is
/// removed on error or if the handler is cancelled.
pub(super) async fn receive_upload(
    mut body: Body,
    part: &Path,
    max: u64,
    declared: Option<u64>,
) -> Result<u64, UploadError> {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(part)
        .map_err(UploadError::Io)?;
    let mut guard = PartGuard::new(part);
    let mut file = tokio::fs::File::from_std(file);
    let mut written: u64 = 0;
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|err| UploadError::Incomplete(err.to_string()))?;
        if let Ok(data) = frame.into_data() {
            let len = u64::try_from(data.len()).map_err(|_| UploadError::TooLarge)?;
            written = written.checked_add(len).ok_or(UploadError::TooLarge)?;
            if written > max {
                return Err(UploadError::TooLarge);
            }
            file.write_all(&data).await.map_err(UploadError::Io)?;
        }
    }
    file.sync_all().await.map_err(UploadError::Io)?;
    if let Some(declared) = declared
        && declared != written
    {
        return Err(UploadError::Mismatch {
            declared,
            actual: written,
        });
    }
    guard.disarm();
    Ok(written)
}

#[cfg(test)]
mod tests {
    use axum::body::Body;

    use super::{UploadError, receive_upload};

    #[tokio::test]
    async fn the_streamed_upload_counts_bytes_and_cleans_up_past_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("upload.age.part");
        let err = receive_upload(Body::from(vec![0u8; 11]), &part, 10, None)
            .await
            .unwrap_err();
        assert!(matches!(err, UploadError::TooLarge), "{err:?}");
        assert!(!part.exists(), "the failed upload's part is removed");

        // At the cap exactly is accepted and kept for the caller to rename.
        let written = receive_upload(Body::from(vec![0u8; 10]), &part, 10, Some(10))
            .await
            .unwrap();
        assert_eq!(written, 10);
        assert_eq!(tokio::fs::metadata(&part).await.unwrap().len(), 10);
        let mode = std::os::unix::fs::PermissionsExt::mode(
            &tokio::fs::metadata(&part).await.unwrap().permissions(),
        );
        assert_eq!(mode & 0o777, 0o600);
    }

    #[tokio::test]
    async fn the_declared_length_must_match_what_arrived() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("upload.age.part");
        let err = receive_upload(Body::from(b"12345".to_vec()), &part, 100, Some(4))
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                UploadError::Mismatch {
                    declared: 4,
                    actual: 5
                }
            ),
            "{err:?}"
        );
        assert!(!part.exists(), "the mismatched upload's part is removed");
        let err = receive_upload(Body::from(b"123".to_vec()), &part, 100, Some(4))
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                UploadError::Mismatch {
                    declared: 4,
                    actual: 3
                }
            ),
            "{err:?}"
        );
        assert!(!part.exists());
    }

    #[tokio::test]
    async fn a_cancelled_upload_drops_its_part_file() {
        use std::{convert::Infallible, time::Duration};

        use axum::body::Bytes;
        use futures_util::StreamExt as _;

        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("upload.age.part");
        let stream = futures_util::stream::iter([Ok::<_, Infallible>(Bytes::from_static(b"abc"))])
            .chain(futures_util::stream::pending());
        let body = Body::from_stream(stream);
        let upload = receive_upload(body, &part, 100, None);
        let result = tokio::time::timeout(Duration::from_millis(50), upload).await;
        assert!(result.is_err(), "the upload future was still pending");
        assert!(!part.exists(), "cancellation removed the part");
    }

    #[tokio::test]
    async fn an_existing_symlink_at_the_part_path_is_not_followed() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("upload.age.part");
        let victim = dir.path().join("victim");
        std::fs::write(&victim, b"keep").unwrap();
        symlink(&victim, &part).unwrap();
        let err = receive_upload(Body::from(b"data".to_vec()), &part, 100, Some(4))
            .await
            .unwrap_err();
        assert!(matches!(err, UploadError::Io(_)), "{err:?}");
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
        assert!(std::fs::symlink_metadata(&part).unwrap().is_symlink());
    }
}
