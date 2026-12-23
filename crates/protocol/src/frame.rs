//! A frame is a 4 byte big-endian length, then JSON: `{"version":1,"body":…}`.
//!
//! The version sits outside the body. Peers with different versions can always
//! read it, and tell their users what is wrong.

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::value::RawValue;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::VERSION;

/// Enough for any request. Unpaired clients can send these, so it is small.
pub const MAX_REQUEST: usize = 16 * 1024;
/// Enough for a list of thousands of apps.
pub const MAX_REPLY: usize = 4 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error(
        "incompatible versions: this side speaks protocol version {VERSION}, the other side \
         speaks version {theirs}. Install the same release on both"
    )]
    IncompatibleVersion { theirs: u16 },
    #[error("the message is not valid: {0}")]
    Invalid(#[from] serde_json::Error),
    #[error("the message has {size} bytes, more than the limit of {limit}")]
    TooLarge { size: usize, limit: usize },
    #[error("the connection was lost: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Serialize)]
struct Outgoing<'a, T> {
    version: u16,
    body: &'a T,
}

// Unknown fields are allowed here, so that a newer envelope still shows its version.
#[derive(Deserialize)]
struct Incoming<'a> {
    version: u16,
    #[serde(borrow)]
    body: Option<&'a RawValue>,
}

pub async fn write<T: Serialize>(
    stream: &mut (impl AsyncWrite + Unpin),
    body: &T,
) -> Result<(), FrameError> {
    let version = VERSION;
    let json = serde_json::to_vec(&Outgoing { version, body })?;
    let too_large = |_| FrameError::TooLarge {
        size: json.len(),
        limit: u32::MAX as usize,
    };
    let length = u32::try_from(json.len()).map_err(too_large)?;
    stream.write_all(&length.to_be_bytes()).await?;
    stream.write_all(&json).await?;
    stream.flush().await?;
    Ok(())
}

pub async fn read<T: DeserializeOwned>(
    stream: &mut (impl AsyncRead + Unpin),
    limit: usize,
) -> Result<T, FrameError> {
    let size = stream.read_u32().await? as usize;
    if size > limit {
        return Err(FrameError::TooLarge { size, limit });
    }
    let mut json = vec![0; size];
    stream.read_exact(&mut json).await?;
    let envelope: Incoming = serde_json::from_slice(&json)?;
    if envelope.version != VERSION {
        return Err(FrameError::IncompatibleVersion {
            theirs: envelope.version,
        });
    }
    let body = envelope.body.map_or("null", RawValue::get);
    Ok(serde_json::from_str(body)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::{Open, Request};

    fn raw(json: &str) -> Vec<u8> {
        let mut frame = (json.len() as u32).to_be_bytes().to_vec();
        frame.extend_from_slice(json.as_bytes());
        frame
    }

    #[tokio::test]
    async fn round_trip() {
        let sent = Open::Request(Request::ListApps);
        let mut wire = Vec::new();
        write(&mut wire, &sent).await.unwrap();
        let got: Open = read(&mut wire.as_slice(), MAX_REQUEST).await.unwrap();
        assert_eq!(got, sent);
    }

    #[tokio::test]
    async fn another_version_is_named_even_if_nothing_else_is_understood() {
        let wire = raw(r#"{"version":7,"flags":[1],"body":{"teleport":{}}}"#);
        let error = read::<Open>(&mut wire.as_slice(), MAX_REQUEST)
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            FrameError::IncompatibleVersion { theirs: 7 }
        ));
        assert!(error.to_string().contains("version 1"));
        assert!(error.to_string().contains("version 7"));
    }

    #[tokio::test]
    async fn a_huge_length_is_refused_before_memory_is_used() {
        let wire = u32::MAX.to_be_bytes();
        let error = read::<Open>(&mut wire.as_slice(), MAX_REQUEST).await;
        assert!(matches!(error, Err(FrameError::TooLarge { .. })));
    }

    #[tokio::test]
    async fn a_cut_off_frame_is_an_error() {
        let mut wire = raw(r#"{"version":1,"body":"list_apps"}"#);
        wire.truncate(10);
        let error = read::<Open>(&mut wire.as_slice(), MAX_REQUEST).await;
        assert!(matches!(error, Err(FrameError::Io(_))));
    }
}
