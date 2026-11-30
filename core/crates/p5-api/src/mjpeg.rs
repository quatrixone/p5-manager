//! The picture as single images, for a browser that cannot do WebRTC.
//!
//! The console sends H.264; a browser reading `multipart/x-mixed-replace`
//! wants JPEGs. ffmpeg does that conversion, so the core drives it the same
//! way it drives 7-Zip for archives: the session's video records go in on
//! its standard input and the images come out of its standard output. No
//! decoder of its own, and nothing to carry on a platform where ffmpeg is
//! already there.

use anyhow::Result;
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

/// What separates one image from the next in the answer.
pub const BOUNDARY: &str = "p5frame";

/// How many frames a second the images are made at. More than this is more
/// work than a browser that fell back to images can use.
const FPS: u32 = 15;

/// Whether this installation can make them at all.
pub async fn available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .is_ok()
}

/// Starts the conversion for one session and answers a stream of the parts a
/// browser reads. It ends when the session does, or when the browser goes.
pub fn start(
    state: &Arc<crate::state::State>,
    session: &str,
) -> Result<impl futures_util::Stream<Item = Result<Vec<u8>, std::io::Error>>> {
    let mut child = Command::new("ffmpeg")
        // Quiet: its own log would end up in the picture's place.
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "h264",
            "-i",
            "pipe:0",
            "-r",
        ])
        .arg(FPS.to_string())
        .args(["-f", "mjpeg", "-q:v", "6", "pipe:1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let (mut stdin, mut stdout) = (
        child
            .stdin
            .take()
            .ok_or_else(|| anyhow::anyhow!("ffmpeg took no input"))?,
        child
            .stdout
            .take()
            .ok_or_else(|| anyhow::anyhow!("ffmpeg gave no output"))?,
    );

    // A late viewer needs a fresh key frame before ffmpeg can decode video.
    let (for_frames, session_id) = (state.clone(), session.to_string());
    tokio::spawn(async move {
        let _ = crate::remoteplay::send(&for_frames, &session_id, "idr").await;
        let mut last_sent = 0_u64;
        let mut started = false;
        // It ends when the session is gone, and so is the picture.
        while let Some(frames) = crate::remoteplay::video_frames(&for_frames, &session_id) {
            for (time, key, frame) in frames {
                if time <= last_sent || (!started && !key) {
                    continue;
                }
                if stdin.write_all(&frame).await.is_err() {
                    return;
                }
                last_sent = time;
                started = true;
            }
            if stdin.flush().await.is_err() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        }
        let _ = stdin.shutdown().await;
    });

    // And the images out of it, as the parts of one long answer.
    let (parts, receiver) = tokio::sync::mpsc::channel::<Result<Vec<u8>, std::io::Error>>(4);
    tokio::spawn(async move {
        let mut buffer = Vec::new();
        let mut chunk = vec![0_u8; 64 * 1024];
        loop {
            let read = match stdout.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(read) => read,
            };
            buffer.extend_from_slice(&chunk[..read]);
            // One JPEG at a time: they start with FFD8 and end with FFD9.
            while let Some(end) = find_end(&buffer) {
                let image: Vec<u8> = buffer.drain(..end).collect();
                let mut part = format!(
                    "--{BOUNDARY}\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n",
                    image.len()
                )
                .into_bytes();
                part.extend_from_slice(&image);
                part.extend_from_slice(b"\r\n");
                if parts.send(Ok(part)).await.is_err() {
                    // The browser went away.
                    return;
                }
            }
        }
        let _ = child.kill().await;
    });
    Ok(ReceiverStream { receiver })
}

/// Where one JPEG ends in the bytes read so far.
fn find_end(buffer: &[u8]) -> Option<usize> {
    if buffer.len() < 4 || buffer[0] != 0xFF || buffer[1] != 0xD8 {
        return None;
    }
    buffer
        .windows(2)
        .enumerate()
        .skip(2)
        .find(|(_, pair)| pair == b"\xff\xd9")
        .map(|(at, _)| at + 2)
}

/// The parts, as a stream the response body is made of.
struct ReceiverStream {
    receiver: tokio::sync::mpsc::Receiver<Result<Vec<u8>, std::io::Error>>,
}

impl futures_util::Stream for ReceiverStream {
    type Item = Result<Vec<u8>, std::io::Error>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        self.receiver.poll_recv(context)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_image_at_a_time_is_taken_out_of_what_was_read() {
        // A JPEG is FFD8 … FFD9.
        let mut buffer = vec![0xFF, 0xD8, 1, 2, 3, 0xFF, 0xD9];
        assert_eq!(find_end(&buffer), Some(7));
        // Nothing yet: no end marker.
        buffer.pop();
        assert_eq!(find_end(&buffer), None);
        // Not a JPEG at all.
        assert_eq!(find_end(&[1, 2, 3, 4]), None);
        assert_eq!(find_end(&[]), None);
        // The marker inside the data is not the end of the image.
        let two = vec![0xFF, 0xD8, 0xFF, 0xD9, 0xFF, 0xD8, 0xFF, 0xD9];
        assert_eq!(find_end(&two), Some(4));
    }
}
