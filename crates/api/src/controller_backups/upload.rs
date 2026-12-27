//! Receiving a controller restore upload: count bytes as they stream in so the raw body cannot
//! exceed the cap (which `DefaultBodyLimit` does not enforce), check it against a declared
//! `Content-Length`, and clean up on error.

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

/// Streams `body` into `part`, counting bytes so the cap holds even though a raw body ignores
/// `DefaultBodyLimit`, and checking it against a declared `Content-Length`. The caller removes
/// `part` on error.
pub(super) async fn receive_upload(
    mut body: Body,
    part: &std::path::Path,
    max: u64,
    declared: Option<u64>,
) -> Result<u64, UploadError> {
    let mut file = tokio::fs::File::create(part)
        .await
        .map_err(UploadError::Io)?;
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
        // The caller removes the part; here the helper leaves it for the caller as documented.
        tokio::fs::remove_file(&part).await.unwrap();

        // At the cap exactly is accepted.
        let written = receive_upload(Body::from(vec![0u8; 10]), &part, 10, Some(10))
            .await
            .unwrap();
        assert_eq!(written, 10);
        assert_eq!(tokio::fs::metadata(&part).await.unwrap().len(), 10);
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
    }
}
