//! Length-prefixed framing: `[length: u32 LE][payload: postcard]`.
//!
//! Both directions use the same framing; oversized frames are rejected before any allocation
//! proportional to the declared length happens.

use std::io::{self, Read, Write};

use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::types::MAX_FRAME_SIZE;

/// Errors produced while framing or (de)serialising a message.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("io error: {0}")]
    Io(#[from] io::Error),
    #[error("failed to encode frame payload: {0}")]
    Encode(#[source] postcard::Error),
    #[error("failed to decode frame payload: {0}")]
    Decode(#[source] postcard::Error),
    #[error("frame of {len} bytes exceeds the {max} byte limit")]
    FrameTooLarge { len: usize, max: usize },
}

/// Result alias for framing operations.
pub type Result<T> = std::result::Result<T, FrameError>;

/// Writes `value` as one frame.
pub fn write_frame<W: Write, T: Serialize + ?Sized>(writer: &mut W, value: &T) -> Result<()> {
    let payload = postcard::to_allocvec(value).map_err(FrameError::Encode)?;
    if payload.len() > MAX_FRAME_SIZE {
        return Err(FrameError::FrameTooLarge {
            len: payload.len(),
            max: MAX_FRAME_SIZE,
        });
    }
    let len = u32::try_from(payload.len()).map_err(|_| FrameError::FrameTooLarge {
        len: payload.len(),
        max: MAX_FRAME_SIZE,
    })?;
    writer.write_all(&len.to_le_bytes())?;
    writer.write_all(&payload)?;
    writer.flush()?;
    Ok(())
}

/// Reads one frame.
///
/// Returns `Ok(None)` when the peer closed the connection cleanly between frames, and
/// [`FrameError::FrameTooLarge`] when the announced length exceeds [`MAX_FRAME_SIZE`].
pub fn read_frame<R: Read, T: DeserializeOwned>(reader: &mut R) -> Result<Option<T>> {
    let mut length = [0u8; 4];
    if !read_exact_or_eof(reader, &mut length)? {
        return Ok(None);
    }
    let len = u32::from_le_bytes(length) as usize;
    if len > MAX_FRAME_SIZE {
        return Err(FrameError::FrameTooLarge {
            len,
            max: MAX_FRAME_SIZE,
        });
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload)?;
    let value = postcard::from_bytes(&payload).map_err(FrameError::Decode)?;
    Ok(Some(value))
}

/// Reads exactly `buf.len()` bytes, reporting a clean EOF when nothing at all was read.
fn read_exact_or_eof<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<bool> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => {
                if filled == 0 {
                    return Ok(false);
                }
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated frame header",
                ));
            }
            Ok(read) => filled += read,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{KeyCode, KeyEvent, Modifiers, Request, Response, UiUpdate};

    #[test]
    fn request_round_trips_through_a_frame() {
        let request = Request::ProcessKey {
            session_id: 7,
            key: KeyEvent {
                code: KeyCode::Char('あ'),
                modifiers: Modifiers {
                    shift: true,
                    ..Modifiers::none()
                },
            },
            surrounding_context: Some("こんにちは".to_string()),
            surrounding_context_after: Some("です".to_string()),
        };
        let mut buffer = Vec::new();
        write_frame(&mut buffer, &request).unwrap();
        // u32 LE length prefix + payload.
        let declared = u32::from_le_bytes(buffer[..4].try_into().unwrap()) as usize;
        assert_eq!(declared + 4, buffer.len());

        let decoded: Request = read_frame(&mut buffer.as_slice()).unwrap().unwrap();
        match decoded {
            Request::ProcessKey {
                session_id, key, ..
            } => {
                assert_eq!(session_id, 7);
                assert_eq!(key.code, KeyCode::Char('あ'));
                assert!(key.modifiers.shift);
            }
            other => panic!("unexpected request {other:?}"),
        }
    }

    #[test]
    fn response_round_trips_through_a_frame() {
        let response = Response::Ui(
            UiUpdate::passthrough()
                .handled(true)
                .commit("確定")
                .live_after(Some(500)),
        );
        let mut buffer = Vec::new();
        write_frame(&mut buffer, &response).unwrap();
        let decoded: Response = read_frame(&mut buffer.as_slice()).unwrap().unwrap();
        assert!(matches!(decoded, Response::Ui(update) if update.handled));
    }

    #[test]
    fn clean_eof_between_frames_is_not_an_error() {
        let mut empty: &[u8] = &[];
        let decoded: Option<Request> = read_frame(&mut empty).unwrap();
        assert!(decoded.is_none());
    }

    #[test]
    fn truncated_header_is_an_error() {
        let mut truncated: &[u8] = &[1, 0];
        let error = read_frame::<_, Request>(&mut truncated).unwrap_err();
        assert!(matches!(error, FrameError::Io(_)));
    }

    #[test]
    fn oversized_declared_length_is_rejected_without_reading_the_payload() {
        let mut buffer = Vec::new();
        buffer.extend_from_slice(&((MAX_FRAME_SIZE as u32) + 1).to_le_bytes());
        buffer.extend_from_slice(b"payload that must never be read");
        let error = read_frame::<_, Request>(&mut buffer.as_slice()).unwrap_err();
        match error {
            FrameError::FrameTooLarge { len, max } => {
                assert_eq!(len, MAX_FRAME_SIZE + 1);
                assert_eq!(max, MAX_FRAME_SIZE);
            }
            other => panic!("expected FrameTooLarge, got {other:?}"),
        }
    }

    #[test]
    fn oversized_payload_is_refused_on_write() {
        let huge = Response::UserDictEntries(
        (0..3)
            .map(|i| (format!("{i}"), "あ".repeat(2 * 1024 * 1024)))
            .collect(),
    );
        let mut buffer = Vec::new();
        let error = write_frame(&mut buffer, &huge).unwrap_err();
        assert!(matches!(error, FrameError::FrameTooLarge { .. }));
    }

    #[test]
    fn garbage_payload_is_a_decode_error() {
        let mut buffer = Vec::new();
        buffer.extend_from_slice(&2u32.to_le_bytes());
        buffer.extend_from_slice(&[0xff, 0xff]);
        let error = read_frame::<_, Request>(&mut buffer.as_slice()).unwrap_err();
        assert!(matches!(error, FrameError::Decode(_)));
    }
}
