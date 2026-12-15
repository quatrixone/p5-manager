//! Remote Play, as the core drives it. The protocol itself is libchiaki's and
//! lives in `p5rp` - a separate process, which is what keeps chiaki's AGPL
//! code out of this MIT crate. What is here is the conversation with that
//! process: how it is started, what it says on its two streams, and when a
//! refused session is worth asking again.
//!
//! The twin of `remoteplay/chiaki_engine.py`.

use serde_json::Value;

/// One record on `p5rp`'s own output: `kind(1) flags(1) length(4) time(8)`,
/// then that many bytes.
pub const RECORD_HEAD: usize = 14;
/// The flag a video record carries when it holds a key frame.
pub const FLAG_KEY: u8 = 1;

/// What a record holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Record {
    Video,
    Audio,
    /// The audio format, said once before the audio starts.
    AudioFormat,
    Other(u8),
}

impl Record {
    pub fn of(kind: u8) -> Self {
        match kind {
            b'V' => Self::Video,
            b'A' => Self::Audio,
            b'H' => Self::AudioFormat,
            other => Self::Other(other),
        }
    }
}

/// The head of a record: what it is, its flags, and how many bytes follow.
pub fn read_head(head: &[u8]) -> Option<(Record, u8, usize)> {
    if head.len() < RECORD_HEAD {
        return None;
    }
    let length = u32::from_be_bytes(head[2..6].try_into().ok()?) as usize;
    Some((Record::of(head[0]), head[1], length))
}

/// The resolutions the app offers, in the number `p5rp` wants.
pub fn resolution(name: &str) -> u32 {
    match name {
        "360p" => 360,
        "540p" => 540,
        "1080p" => 1080,
        _ => 720,
    }
}

/// The arguments one session is started with.
pub fn arguments(ip: &str, resolution_name: &str, fps: u32, ps4: bool, audio: bool) -> Vec<String> {
    let mut args = vec![
        "--host".to_string(),
        ip.to_string(),
        "--res".to_string(),
        resolution(resolution_name).to_string(),
        "--fps".to_string(),
        fps.to_string(),
    ];
    if ps4 {
        args.push("--ps4".into());
    }
    if audio {
        args.push("--audio".into());
    }
    args
}

/// What `p5rp` said on its event stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The session is up.
    Connected,
    /// It ended, with libchiaki's reason and whatever detail there was.
    Quit {
        reason: String,
        detail: String,
        error: bool,
    },
    /// One line of libchiaki's own log.
    Log { level: String, message: String },
    /// Numbers about the stream, as they stand.
    Stats(Value),
    /// A frame that could not be repaired.
    FecFailure,
    /// Something this app does not read.
    Other,
}

/// Reads one event line. A line that is not JSON is not an event.
pub fn read_event(line: &str) -> Option<Event> {
    let parsed: Value = serde_json::from_str(line).ok()?;
    let text = |key: &str| {
        parsed
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    Some(match parsed.get("event").and_then(Value::as_str)? {
        "connected" => Event::Connected,
        "quit" => Event::Quit {
            reason: text("reason"),
            detail: text("detail"),
            error: parsed.get("error").and_then(Value::as_bool).unwrap_or(false),
        },
        "log" => Event::Log {
            level: text("level"),
            message: text("msg"),
        },
        "stats" => Event::Stats(parsed),
        "fec_failure" => Event::FecFailure,
        _ => Event::Other,
    })
}

/// What one line of libchiaki's log says about the console's refusal.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// The application reason the console reported, as hex.
    pub app_reason: Option<String>,
    /// The console says Remote Play is not allowed at all.
    pub prohibited: bool,
}

/// Keeps the console's refusal code out of a log line.
pub fn read_log(message: &str) -> Refusal {
    let app_reason = message.find("Reported Application Reason:").and_then(|at| {
        let rest = message[at + "Reported Application Reason:".len()..].trim_start();
        let hex: String = rest
            .chars()
            .take_while(|c| c.is_ascii_hexdigit() || *c == 'x' || *c == 'X')
            .collect();
        if hex.len() > 2 && hex.to_lowercase().starts_with("0x") {
            Some(hex.to_lowercase())
        } else {
            None
        }
    });
    Refusal {
        app_reason,
        prohibited: message.contains("RP-Prohibit"),
    }
}

/// Reasons libchiaki does not name. `0x80108b26` is what a PS5 answers while
/// a system message is waiting on its screen - the dialog a crash leaves
/// behind is the one that gets people stuck, because nothing in the app can
/// dismiss it.
pub fn app_reason_text(reason: &str) -> Option<&'static str> {
    match reason {
        "0x80108b26" => Some(
            "The console is not accepting Remote Play: a system message is waiting on its screen \
             (the one a crash leaves behind). Confirm it on the console, then try again.",
        ),
        _ => None,
    }
}

/// Why a session ended, in the words the screen shows.
pub fn describe_quit(prohibited: bool, reason: &str, detail: &str, app_reason: Option<&str>) -> String {
    if prohibited {
        return "The console refuses Remote Play (RP-Prohibit). Sign in to PlayStation Network on \
                the console and check Settings - Remote Play Connection Settings - Enable Remote Play."
            .to_string();
    }
    if let Some(known) = app_reason.and_then(app_reason_text) {
        return known.to_string();
    }
    let reason = if reason.is_empty() {
        "the session ended"
    } else {
        reason
    };
    if reason.to_lowercase().contains("in use") {
        return "Another Remote Play session is connected to the console".to_string();
    }
    if detail.is_empty() {
        reason.to_string()
    } else {
        format!("{reason}: {detail}")
    }
}

/// How long one attempt may stay silent. A console whose Remote Play service
/// is still coming up can leave the helper waiting with nothing to say, and
/// one such attempt must not eat the whole budget.
pub const ATTEMPT_WAIT_MS: u64 = 8_000;
/// The pause before asking a console that refused us again.
pub const RETRY_PAUSE_MS: u64 = 1_000;
/// The pause before asking again when the console says Remote Play is in
/// use. An attempt of ours that failed after the session request leaves the
/// console holding that session, and it needs some seconds to let go - one
/// second is not enough, and asking too early only gets the same answer.
pub const IN_USE_PAUSE_MS: u64 = 5_000;

/// Whether the console said Remote Play is already in use.
pub fn in_use(reason: &str) -> bool {
    reason.to_lowercase().contains("in use")
}

/// Whether a session that ended is worth asking for again.
///
/// Remote Play on the console can crash, and the session it left behind is
/// reported as crashed or still in use until the console has cleared it.
/// chiaki keeps asking for about twenty seconds, which is why reconnecting
/// after a crash works there. "In use" before we have asked at all is
/// somebody else's session: the caller says so. After an attempt of our own
/// it is the console still holding what we just asked for, so it is worth
/// waiting out. A console waiting on a system message answers the same way
/// however often it is asked, so that one is reported at once.
pub fn worth_retrying(
    prohibited: bool,
    reason: &str,
    error: bool,
    app_reason: Option<&str>,
    budget_left_ms: u64,
    we_already_tried: bool,
) -> bool {
    if prohibited || !error {
        return false;
    }
    if in_use(reason) {
        return we_already_tried && budget_left_ms > IN_USE_PAUSE_MS;
    }
    if app_reason.is_some_and(|reason| app_reason_text(reason).is_some()) {
        return false;
    }
    budget_left_ms > RETRY_PAUSE_MS
}

/// The names the app uses for buttons, in the helper's own.
pub fn button(name: &str) -> Option<&'static str> {
    Some(match name.to_lowercase().as_str() {
        "cross" => "cross",
        "circle" | "moon" => "moon",
        "square" | "box" => "box",
        "triangle" | "pyramid" => "pyramid",
        "up" => "up",
        "down" => "down",
        "left" => "left",
        "right" => "right",
        "l1" => "l1",
        "r1" => "r1",
        "l2" => "l2",
        "r2" => "r2",
        "l3" => "l3",
        "r3" => "r3",
        "options" => "options",
        "share" | "create" => "share",
        "touchpad" => "touchpad",
        "ps" => "ps",
        _ => return None,
    })
}

// ── What a player needs out of the stream ─────────────────────────────────

/// Frames the records out of a byte stream. `p5rp` writes one record after
/// another, and a reader gets them in whatever pieces the pipe hands over.
#[derive(Default)]
pub struct Reader {
    buffer: Vec<u8>,
}

/// One whole record.
#[derive(Debug, PartialEq, Eq)]
pub struct Framed {
    pub kind: Record,
    pub flags: u8,
    /// The helper's own timestamp, in microseconds.
    pub time: u64,
    pub data: Vec<u8>,
}

impl Reader {
    /// Takes a piece of the stream and answers every record it completed.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<Framed> {
        self.buffer.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some((kind, flags, length)) = read_head(&self.buffer) {
            if self.buffer.len() < RECORD_HEAD + length {
                break;
            }
            let time = u64::from_be_bytes(self.buffer[6..14].try_into().unwrap_or([0; 8]));
            let data = self.buffer[RECORD_HEAD..RECORD_HEAD + length].to_vec();
            self.buffer.drain(..RECORD_HEAD + length);
            out.push(Framed {
                kind,
                flags,
                time,
                data,
            });
        }
        out
    }
}

/// The `profile-level-id` (six hex digits) out of the first SPS of an Annex B
/// frame. That is what an offer has to name for a browser to take the video.
pub fn h264_profile_level_id(frame: &[u8]) -> Option<String> {
    let mut at = 0;
    while at + 6 < frame.len() {
        if frame[at] != 0 || frame[at + 1] != 0 {
            at += 1;
            continue;
        }
        // A start code is three bytes or four.
        let start = if frame[at + 2] == 1 {
            at + 3
        } else if frame[at + 2] == 0 && frame.get(at + 3) == Some(&1) {
            at + 4
        } else {
            at += 1;
            continue;
        };
        if start + 3 >= frame.len() {
            at += 1;
            continue;
        }
        // NAL type 7 is the sequence parameter set.
        if frame[start] & 0x1f == 7 {
            return Some(hex::encode([
                frame[start + 1],
                frame[start + 2],
                frame[start + 3],
            ]));
        }
        at = start;
    }
    None
}

/// The payload types an offer names for H.264. The first is what the browser
/// is asked for; the second is plain baseline, for one that will take only
/// that.
pub const VIDEO_PT: u8 = 102;
pub const VIDEO_PT_BASELINE: u8 = 96;

/// The H.264 payload type a browser took in its answer - the first it lists
/// on the video line - or nothing when it turned the video down.
pub fn accepted_video_payload_type(sdp: &str) -> Option<u8> {
    let line = sdp
        .lines()
        .find_map(|line| line.trim_end().strip_prefix("m=video "))?;
    let mut parts = line.split(' ');
    // "m=video <port> <protocol> <payload types…>"
    if parts.next()? == "0" {
        return None;
    }
    parts.next()?;
    parts
        .filter_map(|part| part.parse::<u8>().ok())
        .find(|pt| *pt == VIDEO_PT || *pt == VIDEO_PT_BASELINE)
}

/// What the audio is, as the `H` record says it: channels, rate, frame size.
#[derive(Debug, PartialEq, Eq)]
pub struct AudioFormat {
    pub channels: u32,
    pub rate: u32,
    pub frame_size: u32,
}

pub fn read_audio_format(data: &[u8]) -> Option<AudioFormat> {
    let text = String::from_utf8_lossy(data);
    let mut numbers = text.split_whitespace().map(str::parse::<u32>);
    let (Some(Ok(channels)), Some(Ok(rate)), Some(Ok(frame_size))) =
        (numbers.next(), numbers.next(), numbers.next())
    else {
        return None;
    };
    if channels == 0 || rate == 0 || frame_size == 0 {
        return None;
    }
    Some(AudioFormat {
        channels,
        rate,
        frame_size,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_records_head_says_what_follows_it() {
        let mut head = vec![b'V', FLAG_KEY];
        head.extend_from_slice(&1234_u32.to_be_bytes());
        head.extend_from_slice(&0_u64.to_be_bytes());
        assert_eq!(head.len(), RECORD_HEAD);
        assert_eq!(read_head(&head), Some((Record::Video, FLAG_KEY, 1234)));

        let mut audio = vec![b'A', 0];
        audio.extend_from_slice(&64_u32.to_be_bytes());
        audio.extend_from_slice(&0_u64.to_be_bytes());
        assert_eq!(read_head(&audio), Some((Record::Audio, 0, 64)));

        let mut format = vec![b'H', 0];
        format.extend_from_slice(&8_u32.to_be_bytes());
        format.extend_from_slice(&0_u64.to_be_bytes());
        assert_eq!(
            read_head(&format).map(|(kind, _, _)| kind),
            Some(Record::AudioFormat)
        );

        // Half a head is not one.
        assert_eq!(read_head(&head[..8]), None);
        assert_eq!(read_head(&[]), None);
    }

    #[test]
    fn a_session_is_started_with_what_the_screen_asked_for() {
        assert_eq!(
            arguments("10.0.0.5", "720p", 60, false, true),
            vec!["--host", "10.0.0.5", "--res", "720", "--fps", "60", "--audio"]
        );
        assert_eq!(
            arguments("10.0.0.4", "1080p", 30, true, false),
            vec!["--host", "10.0.0.4", "--res", "1080", "--fps", "30", "--ps4"]
        );
        // A resolution nobody offers falls back to the usual one.
        assert_eq!(resolution("4k"), 720);
        assert_eq!(resolution("360p"), 360);
    }

    #[test]
    fn the_helpers_own_events_are_read() {
        assert_eq!(read_event(r#"{"event":"connected"}"#), Some(Event::Connected));
        assert_eq!(
            read_event(r#"{"event":"quit","reason":"session in use","detail":"d","error":true}"#),
            Some(Event::Quit {
                reason: "session in use".into(),
                detail: "d".into(),
                error: true,
            })
        );
        assert_eq!(
            read_event(r#"{"event":"log","level":"error","msg":"something"}"#),
            Some(Event::Log {
                level: "error".into(),
                message: "something".into(),
            })
        );
        assert!(matches!(
            read_event(r#"{"event":"stats","fps":59}"#),
            Some(Event::Stats(_))
        ));
        assert_eq!(read_event(r#"{"event":"fec_failure"}"#), Some(Event::FecFailure));
        assert_eq!(read_event(r#"{"event":"whatever"}"#), Some(Event::Other));
        // Not an event at all.
        assert_eq!(read_event("not json"), None);
        assert_eq!(read_event("{}"), None);
    }

    #[test]
    fn the_consoles_refusal_is_kept_out_of_the_log_line() {
        let read = read_log("chiaki: Reported Application Reason: 0x80108B26");
        assert_eq!(read.app_reason.as_deref(), Some("0x80108b26"));
        assert!(!read.prohibited);

        let prohibited = read_log("ctrl: RP-Prohibit is set");
        assert!(prohibited.prohibited);
        assert_eq!(prohibited.app_reason, None);

        // An ordinary line says nothing about either.
        assert_eq!(read_log("Session Id: 00 11 22"), Refusal::default());
    }

    #[test]
    fn why_a_session_ended_is_said_in_words_the_user_can_act_on() {
        assert!(describe_quit(true, "", "", None).contains("RP-Prohibit"));
        assert!(describe_quit(false, "quit", "", Some("0x80108b26")).contains("a system message is waiting"));
        assert_eq!(
            describe_quit(false, "Session in use", "", None),
            "Another Remote Play session is connected to the console"
        );
        assert_eq!(
            describe_quit(false, "crashed", "stream died", None),
            "crashed: stream died"
        );
        assert_eq!(describe_quit(false, "", "", None), "the session ended");
        // An application reason nobody has words for falls through.
        assert_eq!(describe_quit(false, "refused", "", Some("0xdeadbeef")), "refused");
    }

    #[test]
    fn only_a_session_that_might_come_up_is_asked_for_again() {
        // A crash, with budget left: worth another go.
        assert!(worth_retrying(false, "crashed", true, None, 10_000, false));
        // Out of budget.
        assert!(!worth_retrying(false, "crashed", true, None, 500, false));
        // The console says Remote Play is not allowed at all.
        assert!(!worth_retrying(true, "crashed", true, None, 10_000, false));
        // "In use" before we asked for anything is somebody else's session.
        assert!(!worth_retrying(
            false,
            "Session in use",
            true,
            None,
            10_000,
            false
        ));
        // After an attempt of ours it is our own session the console has not
        // let go of yet, so it is waited out - unless the budget is gone.
        assert!(worth_retrying(false, "Session in use", true, None, 10_000, true));
        assert!(!worth_retrying(false, "Session in use", true, None, 3_000, true));
        // A system message on its screen answers the same however often it
        // is asked.
        assert!(!worth_retrying(
            false,
            "quit",
            true,
            Some("0x80108b26"),
            10_000,
            false
        ));
        // It ended without an error, so there is nothing to retry.
        assert!(!worth_retrying(false, "stopped", false, None, 10_000, false));
    }

    #[test]
    fn a_button_the_app_names_becomes_the_one_the_helper_knows() {
        assert_eq!(button("cross"), Some("cross"));
        assert_eq!(button("circle"), Some("moon"));
        assert_eq!(button("square"), Some("box"));
        assert_eq!(button("triangle"), Some("pyramid"));
        assert_eq!(button("create"), Some("share"));
        assert_eq!(button("PS"), Some("ps"));
        assert_eq!(button("l2"), Some("l2"));
        assert_eq!(button("nonsense"), None);
        assert_eq!(button(""), None);
    }

    fn record(kind: u8, flags: u8, time: u64, data: &[u8]) -> Vec<u8> {
        let mut out = vec![kind, flags];
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(&time.to_be_bytes());
        out.extend_from_slice(data);
        out
    }

    #[test]
    fn records_are_framed_out_of_whatever_pieces_the_pipe_hands_over() {
        let mut stream = Vec::new();
        stream.extend_from_slice(&record(b'H', 0, 1, b"2 48000 480"));
        stream.extend_from_slice(&record(b'V', FLAG_KEY, 2, &[1, 2, 3]));
        stream.extend_from_slice(&record(b'A', 0, 3, &[4, 5]));

        // All at once.
        let mut reader = Reader::default();
        let framed = reader.push(&stream);
        assert_eq!(framed.len(), 3);
        assert_eq!(framed[0].kind, Record::AudioFormat);
        assert_eq!(framed[0].data, b"2 48000 480");
        assert_eq!(framed[1].kind, Record::Video);
        assert_eq!(framed[1].flags, FLAG_KEY);
        assert_eq!(framed[1].time, 2);
        assert_eq!(framed[1].data, vec![1, 2, 3]);
        assert_eq!(framed[2].kind, Record::Audio);

        // And one byte at a time, which is the same records.
        let mut slowly = Reader::default();
        let mut seen = Vec::new();
        for byte in &stream {
            seen.extend(slowly.push(&[*byte]));
        }
        assert_eq!(seen.len(), 3);
        assert_eq!(seen[1].data, vec![1, 2, 3]);

        // Half a record is no record yet, and is not lost.
        let mut waiting = Reader::default();
        assert!(waiting.push(&stream[..5]).is_empty());
        assert_eq!(waiting.push(&stream[5..]).len(), 3);
    }

    #[test]
    fn the_offer_names_the_profile_the_console_is_sending() {
        // A four-byte start code, then an SPS (NAL type 7).
        let frame = [0, 0, 0, 1, 0x67, 0x64, 0x00, 0x28, 0xAC, 0xD9];
        assert_eq!(h264_profile_level_id(&frame).as_deref(), Some("640028"));
        // A three-byte start code is the same thing.
        let short = [0, 0, 1, 0x67, 0x42, 0xE0, 0x1F, 0x00];
        assert_eq!(h264_profile_level_id(&short).as_deref(), Some("42e01f"));
        // A frame that starts with something else, with the SPS behind it.
        let mut later = vec![0, 0, 0, 1, 0x09, 0x30];
        later.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x4D, 0x00, 0x2A, 0x00]);
        assert_eq!(h264_profile_level_id(&later).as_deref(), Some("4d002a"));
        // No SPS at all.
        assert_eq!(h264_profile_level_id(&[0, 0, 0, 1, 0x41, 0x9A, 0, 0]), None);
        assert_eq!(h264_profile_level_id(&[]), None);
    }

    #[test]
    fn the_answer_says_which_payload_type_the_browser_took() {
        let sdp = "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 102 96\r\na=rtpmap:102 H264/90000\r\n";
        assert_eq!(accepted_video_payload_type(sdp), Some(VIDEO_PT));
        let baseline = "m=video 9 UDP/TLS/RTP/SAVPF 96\r\n";
        assert_eq!(accepted_video_payload_type(baseline), Some(VIDEO_PT_BASELINE));
        // Port 0 is a browser turning the video down.
        assert_eq!(
            accepted_video_payload_type("m=video 0 UDP/TLS/RTP/SAVPF 102\r\n"),
            None
        );
        // Something else entirely.
        assert_eq!(
            accepted_video_payload_type("m=video 9 UDP/TLS/RTP/SAVPF 100 101\r\n"),
            None
        );
        assert_eq!(accepted_video_payload_type("v=0\r\n"), None);
    }

    #[test]
    fn the_audio_format_record_says_what_the_audio_is() {
        assert_eq!(
            read_audio_format(b"2 48000 480"),
            Some(AudioFormat {
                channels: 2,
                rate: 48000,
                frame_size: 480
            })
        );
        assert_eq!(
            read_audio_format(b"  2  48000  480  \n"),
            Some(AudioFormat {
                channels: 2,
                rate: 48000,
                frame_size: 480
            })
        );
        assert_eq!(read_audio_format(b"2 0 480"), None);
        assert_eq!(read_audio_format(b"2 48000"), None);
        assert_eq!(read_audio_format(b""), None);
    }

    #[test]
    fn stats_carry_whatever_the_helper_reported() {
        let Some(Event::Stats(stats)) = read_event(r#"{"event":"stats","fps":59,"kbps":12000}"#) else {
            panic!("stats");
        };
        assert_eq!(stats["fps"], json!(59));
        assert_eq!(stats["kbps"], json!(12000));
    }
}
