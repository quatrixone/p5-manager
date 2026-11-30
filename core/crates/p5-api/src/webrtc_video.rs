//! The picture, to a browser. A session's records are H.264 Annex B frames
//! and Opus packets; a browser wants them as WebRTC tracks, so this is a peer
//! connection per viewer with one track each.
//!
//! The Node backend does the same with node-datachannel; here it is
//! webrtc-rs, which is the same thing in Rust. The records themselves come
//! from `crate::remoteplay`, so nothing of libchiaki's is linked in.

use anyhow::Result;
use p5_domain::remoteplay as rules;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use webrtc::api::interceptor_registry::register_default_interceptors;
use webrtc::api::media_engine::MediaEngine;
use webrtc::api::setting_engine::SettingEngine;
use webrtc::api::APIBuilder;
use webrtc::ice_transport::ice_server::RTCIceServer;
use webrtc::interceptor::registry::Registry;
use webrtc::media::Sample;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;
use webrtc::peer_connection::RTCPeerConnection;
use webrtc::rtp_transceiver::rtp_codec::RTCRtpCodecCapability;
use webrtc::track::track_local::track_local_static_sample::TrackLocalStaticSample;
use webrtc::track::track_local::TrackLocal;

/// One browser watching one session.
pub struct Viewer {
    pub id: String,
    pub session: String,
    peer: Arc<RTCPeerConnection>,
    video: Arc<TrackLocalStaticSample>,
    audio: Arc<TrackLocalStaticSample>,
    /// Whether the browser has answered yet; nothing is sent before it has.
    answered: Arc<std::sync::atomic::AtomicBool>,
    last_video: Mutex<Option<u64>>,
    last_audio: Mutex<Option<u64>>,
}

/// Every viewer this core has, by its id.
#[derive(Default)]
pub struct Viewers {
    open: Mutex<HashMap<String, Arc<Viewer>>>,
    next_id: Mutex<u64>,
}

impl Viewers {
    fn id(&self) -> String {
        let mut next = self.next_id.lock().unwrap_or_else(|p| p.into_inner());
        *next += 1;
        format!("v{next}")
    }

    fn get(&self, id: &str) -> Option<Arc<Viewer>> {
        self.open.lock().ok()?.get(id).cloned()
    }

    /// The viewers of one session.
    fn of(&self, session: &str) -> Vec<Arc<Viewer>> {
        self.open
            .lock()
            .map(|open| {
                open.values()
                    .filter(|viewer| viewer.session == session)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn count(&self) -> usize {
        self.open.lock().map(|open| open.len()).unwrap_or(0)
    }
}

/// The STUN and TURN servers to offer, from `P5M_WEBRTC_ICE`.
fn ice_servers() -> Vec<RTCIceServer> {
    std::env::var("P5M_WEBRTC_ICE")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(|url| RTCIceServer {
            urls: vec![url.to_string()],
            ..RTCIceServer::default()
        })
        .collect()
}

/// Opens a viewer and answers with the offer the browser replies to.
/// `profile` is the H.264 profile the console is sending, which the offer has
/// to name for a browser to take it.
pub async fn offer(
    state: &Arc<crate::state::State>,
    session: &str,
    profile: Option<String>,
    lan_only: bool,
) -> Result<Value> {
    let mut media = MediaEngine::default();
    media.register_default_codecs()?;
    let registry = register_default_interceptors(Registry::new(), &mut media)?;
    let mut settings = SettingEngine::default();
    if lan_only {
        settings.set_interface_filter(Box::new(|name| {
            name != "lo"
                && name != "docker0"
                && !name.starts_with("tailscale")
                && !name.starts_with("br-")
                && !name.starts_with("veth")
        }));
    }
    let api = APIBuilder::new()
        .with_media_engine(media)
        .with_interceptor_registry(registry)
        .with_setting_engine(settings)
        .build();
    let peer = Arc::new(
        api.new_peer_connection(RTCConfiguration {
            ice_servers: ice_servers(),
            ..RTCConfiguration::default()
        })
        .await?,
    );

    // What the console is sending, so the browser knows what to decode.
    let profile = profile.unwrap_or_else(|| "42e01f".to_string());
    let video = Arc::new(TrackLocalStaticSample::new(
        RTCRtpCodecCapability {
            mime_type: "video/H264".to_string(),
            sdp_fmtp_line: format!(
                "profile-level-id={profile};packetization-mode=1;level-asymmetry-allowed=1"
            ),
            ..RTCRtpCodecCapability::default()
        },
        "video".to_string(),
        format!("p5-{session}"),
    ));
    let audio = Arc::new(TrackLocalStaticSample::new(
        RTCRtpCodecCapability {
            mime_type: "audio/opus".to_string(),
            clock_rate: 48_000,
            channels: 2,
            ..RTCRtpCodecCapability::default()
        },
        "audio".to_string(),
        format!("p5-{session}"),
    ));
    peer.add_track(Arc::clone(&video) as Arc<dyn TrackLocal + Send + Sync>)
        .await?;
    peer.add_track(Arc::clone(&audio) as Arc<dyn TrackLocal + Send + Sync>)
        .await?;

    let local = peer.create_offer(None).await?;
    // Everything in one answer: a browser that reads the whole offer at once
    // needs no trickle, and the page has no second channel to send it on.
    let mut gathered = peer.gathering_complete_promise().await;
    peer.set_local_description(local).await?;
    let _ = tokio::time::timeout(Duration::from_secs(5), gathered.recv()).await;
    let offer = peer
        .local_description()
        .await
        .ok_or_else(|| anyhow::anyhow!("the offer was not made"))?;

    let viewer = Arc::new(Viewer {
        id: state.viewers.id(),
        session: session.to_string(),
        peer,
        video,
        audio,
        answered: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        last_video: Mutex::new(None),
        last_audio: Mutex::new(None),
    });
    let id = viewer.id.clone();
    if let Ok(mut open) = state.viewers.open.lock() {
        open.insert(id.clone(), viewer);
    }
    Ok(json!({
        "viewer_id": id,
        "type": "offer",
        "sdp": offer.sdp,
    }))
}

/// The browser's answer, which is when the picture starts.
pub async fn answer(state: &Arc<crate::state::State>, id: &str, sdp: &str) -> Result<()> {
    let viewer = state
        .viewers
        .get(id)
        .ok_or_else(|| anyhow::anyhow!("there is no such viewer"))?;
    if rules::accepted_video_payload_type(sdp).is_none() {
        // Said now rather than leaving a viewer that never shows anything.
        return Err(anyhow::anyhow!(
            "that browser would not take the console's H.264 video"
        ));
    }
    let answer = RTCSessionDescription::answer(sdp.to_string())?;
    viewer.peer.set_remote_description(answer).await?;
    viewer.answered.store(true, std::sync::atomic::Ordering::Relaxed);
    let state = Arc::clone(state);
    tokio::spawn(async move {
        for _ in 0..50 {
            match viewer.peer.connection_state() {
                RTCPeerConnectionState::Connected => {
                    if let Err(e) = crate::remoteplay::send(&state, &viewer.session, "idr").await {
                        state.log("warn", format!("Remote Play key frame request failed: {e}"));
                    }
                    break;
                }
                RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed => break,
                _ => tokio::time::sleep(Duration::from_millis(200)).await,
            }
        }
    });
    Ok(())
}

/// Closes one viewer.
pub async fn close(state: &Arc<crate::state::State>, id: &str) -> bool {
    let viewer = state
        .viewers
        .open
        .lock()
        .ok()
        .and_then(|mut open| open.remove(id));
    match viewer {
        Some(viewer) => {
            let _ = viewer.peer.close().await;
            true
        }
        None => false,
    }
}

/// Closes every viewer of one session, which is what ending it does.
pub async fn close_all_of(state: &Arc<crate::state::State>, session: &str) -> usize {
    let viewers = state.viewers.of(session);
    for viewer in &viewers {
        if let Ok(mut open) = state.viewers.open.lock() {
            open.remove(&viewer.id);
        }
        let _ = viewer.peer.close().await;
    }
    viewers.len()
}

/// Hands one record to every viewer of a session. A viewer that has not
/// answered yet is skipped, and one whose connection is gone is forgotten.
pub fn audio_packet_duration(data: &[u8]) -> Option<Duration> {
    let format = rules::read_audio_format(data)?;
    Some(Duration::from_micros(
        (u64::from(format.frame_size) * 1_000_000 / u64::from(format.rate)).clamp(2_500, 120_000),
    ))
}

pub async fn feed(
    state: &Arc<crate::state::State>,
    session: &str,
    framed: &rules::Framed,
    audio_duration: Duration,
) {
    let viewers = state.viewers.of(session);
    for viewer in viewers {
        if !viewer.answered.load(std::sync::atomic::Ordering::Relaxed) {
            continue;
        }
        let (track, last_time, first_duration) = match framed.kind {
            rules::Record::Video => (&viewer.video, &viewer.last_video, Duration::from_micros(16_667)),
            rules::Record::Audio => (&viewer.audio, &viewer.last_audio, audio_duration),
            _ => continue,
        };
        let duration = if framed.kind == rules::Record::Audio {
            audio_duration
        } else {
            last_time
                .lock()
                .map(|mut last| {
                    last.replace(framed.time)
                        .and_then(|previous| framed.time.checked_sub(previous))
                        .filter(|delta| *delta > 0)
                        .map(Duration::from_micros)
                        .unwrap_or(first_duration)
                })
                .unwrap_or(first_duration)
        };
        let sample = Sample {
            data: framed.data.clone().into(),
            duration,
            ..Sample::default()
        };
        if track.write_sample(&sample).await.is_err() {
            // That browser is gone.
            if let Ok(mut open) = state.viewers.open.lock() {
                open.remove(&viewer.id);
            }
            let _ = viewer.peer.close().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::audio_packet_duration;
    use std::time::Duration;

    #[test]
    fn ps5_audio_uses_samples_per_packet_instead_of_arrival_spacing() {
        assert_eq!(
            audio_packet_duration(b"2 48000 480"),
            Some(Duration::from_millis(10))
        );
        assert_eq!(
            audio_packet_duration(b"2 48000 960"),
            Some(Duration::from_millis(20))
        );
        assert_eq!(audio_packet_duration(b"2 0 480"), None);
    }
}
