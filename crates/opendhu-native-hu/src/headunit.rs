//! The head unit proper: answers the phone, tracks what the phone says about video, and serves
//! the daemon's requests.

use std::collections::HashSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use android_auto::{
    AndroidAutoAudioInputTrait, AndroidAutoAudioOutputTrait, AndroidAutoConfiguration,
    AndroidAutoInputChannelTrait, AndroidAutoMainTrait, AndroidAutoMessage, AndroidAutoSensorTrait,
    AndroidAutoSetup, AndroidAutoVideoChannelTrait, AndroidAutoWiredTrait, AudioChannelType,
    HeadUnitInfo, InputConfiguration, SendableAndroidAutoMessage, SensorInformation,
    VideoConfiguration, Wifi,
};
use opendhu_core::{
    AudioChannel, FocusState, InputResult, Key, OpStatus, OperationResult, VideoFocusStatus,
};
use opendhu_native::protocol::{
    AudioBytes, Command, ErrorInfo, ErrorKind, Event, Line, Outcome, Reply, SCREEN_HEIGHT,
    SCREEN_WIDTH, SWIPE_MAX_MS, SWIPE_MIN_MS, SWIPE_STEP_MS, StatusReport,
};
use std::sync::Arc;

use crate::screenshot;
use opendhu_native::crop::{self, Crop};

/// How long to wait for the phone to confirm a focus change. Measured on a Pixel 6: about 0.5 s
/// for a release and a few ms for a take-back.
const CONFIRM_WAIT: Duration = Duration::from_secs(4);
/// Frames since the last keyframe are kept for screenshots. A phone that sends this much without a
/// keyframe is not behaving, so the buffer is dropped and a new keyframe awaited.
const GOP_CAP: usize = 32 * 1024 * 1024;
/// Past this many bytes since the last keyframe, the phone is asked for a new one by turning video
/// focus off and on. A USB phone can go minutes without a keyframe on a moving map. The toggle
/// resets the host's on-screen state (an open header closes) and can drop a tap in flight, so it
/// is kept for runs that would otherwise reach `GOP_CAP` and lose every screenshot; most get a
/// keyframe from the phone well before this.
const GOP_REFRESH: usize = 16 * 1024 * 1024;
/// A refresh the phone did not answer with a keyframe may be tried again after this long.
const REFRESH_RETRY: Duration = Duration::from_secs(10);

/// How long a tap holds the finger down.
const TAP_HOLD: Duration = Duration::from_millis(60);
/// How long a long press holds the button down.
const LONG_PRESS_HOLD: Duration = Duration::from_millis(1000);
/// How long to watch the video after a touch.
const WATCH_AFTER: Duration = Duration::from_millis(150);

const BACKEND_VERSION: &str = "android-auto 0.3.8";
const BACKEND_BUILD: &str = "vendored 06c68d5 + openDHU patches";

struct Inner {
    certificate_source: Option<String>,
    requested: FocusState,
    reported: FocusState,
    /// What the phone itself last said: its start and stop indications.
    observed: FocusState,
    /// Counts the phone's start and stop indications, so a wait can tell a new one from an old one.
    phone_events: u64,
    frames: u64,
    /// SPS and PPS, needed to decode.
    sps: Vec<u8>,
    pps: Vec<u8>,
    /// Every frame since the last keyframe, including it.
    gop: Vec<u8>,
    have_keyframe: bool,
    /// Video focus is being turned off and on to get a keyframe. The phone's brief stop is not a
    /// real one: screenshots keep using the current picture and no stop event is emitted.
    refreshing: bool,
    /// A viewer is watching: every frame is also sent to the daemon.
    streaming: bool,
    /// Bytes of audio received, and whether a listener wants each channel, in `AudioChannel::ALL` order.
    audio_bytes: [u64; 3],
    audio_streaming: [bool; 3],
    /// The viewer asked before a keyframe had arrived: send the burst as soon as one does.
    burst_pending: bool,
}

struct Pointer {
    at: (u32, u32),
    updated: Instant,
}

pub struct Shared {
    pointer: tokio::sync::Mutex<Option<Pointer>>,
    inner: Mutex<Inner>,
    ready: AtomicBool,
    tx: tokio::sync::mpsc::Sender<SendableAndroidAutoMessage>,
    rx: tokio::sync::Mutex<Option<tokio::sync::mpsc::Receiver<SendableAndroidAutoMessage>>>,
    video: VideoConfiguration,
    sensors: SensorInformation,
    input: InputConfiguration,
    /// The screen this session declared: `SCREEN_WIDTH`/`SCREEN_HEIGHT` unless
    /// `OPENDHU_NATIVE_RESOLUTION` picked a different one, less any margins.
    screen: (u16, u16),
    /// What is cut from the phone's video so the picture is `screen`: its margins.
    crop: Crop,
}

impl Shared {
    pub fn new() -> Self {
        let (tx, rx) = tokio::sync::mpsc::channel(32);
        let display = display_from_env();
        let crop = Crop::centred(display.margins.0.into(), display.margins.1.into());
        // Touches and pictures share the screen's coordinates: the margins are not part of it.
        let screen = crop.apply(display.video);
        Self {
            pointer: tokio::sync::Mutex::new(None),
            inner: Mutex::new(Inner {
                certificate_source: None,
                requested: FocusState::Unknown,
                reported: FocusState::Unknown,
                observed: FocusState::Unknown,
                phone_events: 0,
                frames: 0,
                sps: Vec::new(),
                pps: Vec::new(),
                gop: Vec::new(),
                have_keyframe: false,
                refreshing: false,
                streaming: false,
                burst_pending: false,
                audio_bytes: [0; 3],
                audio_streaming: [false; 3],
            }),
            ready: AtomicBool::new(false),
            tx,
            rx: tokio::sync::Mutex::new(Some(rx)),
            video: VideoConfiguration {
                resolution: display.resolution,
                fps: Wifi::video_fps::Enum::_30,
                dpi: display.dpi,
                margin_width: display.margins.0,
                margin_height: display.margins.1,
            },
            sensors: SensorInformation {
                sensors: HashSet::from([
                    Wifi::sensor_type::Enum::DRIVING_STATUS,
                    Wifi::sensor_type::Enum::NIGHT_DATA,
                ]),
            },
            input: InputConfiguration {
                // The buttons we can press. The phone asks to bind the ones it wants and is refused any
                // that are not listed here.
                // Both turns of the dial share one code, so it is declared once.
                keycodes: Key::ALL.map(Key::android_code).into_iter().fold(
                    Vec::new(),
                    |mut codes, c| {
                        if !codes.contains(&c) {
                            codes.push(c);
                        }
                        codes
                    },
                ),
                touchscreen: Some(screen),
            },
            screen,
            crop,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub async fn handle(&self, command: Command) -> Outcome {
        match command {
            Command::Status => {
                let i = self.lock();
                Outcome::Ok(Reply::Status(StatusReport {
                    certificate_source: i.certificate_source.clone(),
                    video_focus: VideoFocusStatus {
                        requested: i.requested,
                        backend_reported: i.reported,
                        observed: i.observed,
                    },
                    frames: i.frames,
                    audio_bytes: AudioBytes {
                        media: i.audio_bytes[0],
                        system: i.audio_bytes[1],
                        speech: i.audio_bytes[2],
                    },
                    screen_width: self.screen.0,
                    screen_height: self.screen.1,
                }))
            }
            Command::Focus { enabled } => self.focus(enabled).await,
            Command::Screenshot { path } => self.screenshot(&path).await,
            Command::Touch(sample) => self.live_touch(sample).await,
            Command::Tap { x, y } => self.touch((x, y), (x, y), 0).await,
            Command::Swipe {
                x1,
                y1,
                x2,
                y2,
                duration_ms,
            } => {
                if !(SWIPE_MIN_MS..=SWIPE_MAX_MS).contains(&duration_ms) {
                    return fail(
                        ErrorKind::InvalidArgs,
                        format!("swipe duration must be {SWIPE_MIN_MS}-{SWIPE_MAX_MS} ms"),
                    );
                }
                self.touch((x1, y1), (x2, y2), duration_ms).await
            }
            Command::AudioStream { channel, enabled } => {
                self.lock().audio_streaming[audio_slot(channel)] = enabled;
                Outcome::Ok(Reply::Done)
            }
            Command::Key { key, long_press } => self.press(key, long_press).await,
            Command::VideoStream { enabled } => {
                let mut i = self.lock();
                i.streaming = enabled;
                i.burst_pending = enabled;
                if enabled {
                    Self::send_burst(&mut i);
                }
                Outcome::Ok(Reply::Done)
            }
            Command::Quit => Outcome::Ok(Reply::Done),
        }
    }

    /// One send of a touch event. The unit and the action names follow the protocol crate's own
    /// example app: microseconds since the epoch, `POINTER_DOWN`, `DRAG`, `POINTER_UP`.
    async fn send_touch(
        &self,
        action: Wifi::touch_action::Enum,
        at: (u32, u32),
    ) -> Result<(), ErrorInfo> {
        let mut location = Wifi::TouchLocation::new();
        location.set_x(at.0);
        location.set_y(at.1);
        location.set_pointer_id(0);
        let mut event = Wifi::TouchEvent::new();
        event.touch_location = vec![location];
        event.set_touch_action(action);
        let mut m = Wifi::InputEventIndication::new();
        m.set_timestamp(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_micros() as u64),
        );
        m.touch_event = android_auto::protobuf::MessageField::some(event);
        self.tx
            .send(AndroidAutoMessage::Input(m).sendable())
            .await
            .map_err(|_| ErrorInfo {
                kind: ErrorKind::Unavailable,
                message: "the Android Auto session is not running".into(),
            })
    }

    /// One button press: down, hold, up. Android Auto reads a long press from how long it is held.
    async fn press(&self, key: Key, long_press: bool) -> Outcome {
        if self.lock().observed != FocusState::On {
            return fail(
                ErrorKind::Other,
                "The phone is not projecting - nothing to press.".to_string(),
            );
        }
        if let Some(steps) = key.rotation() {
            return self.turn(key, steps, long_press).await;
        }
        let send = |pressed: bool| async move {
            let mut events = Wifi::ButtonEvents::new();
            events
                .button_events
                .push(button_event(key, pressed, long_press));
            let mut m = Wifi::InputEventIndication::new();
            m.set_timestamp(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_micros() as u64),
            );
            m.button_event = android_auto::protobuf::MessageField::some(events);
            self.tx
                .send(AndroidAutoMessage::Input(m).sendable())
                .await
                .map_err(|_| ErrorInfo {
                    kind: ErrorKind::Unavailable,
                    message: "the Android Auto session is not running".into(),
                })
        };
        if let Err(e) = send(true).await {
            return Outcome::Err(e);
        }
        tokio::time::sleep(if long_press {
            LONG_PRESS_HOLD
        } else {
            TAP_HOLD
        })
        .await;
        if let Err(e) = send(false).await {
            return Outcome::Err(e);
        }
        Outcome::Ok(Reply::Input(InputResult {
            status: OpStatus::Accepted,
            evidence: vec![format!(
                "sent {}{} (Android key code {}); the phone does not acknowledge buttons",
                if long_press { "a long press of " } else { "" },
                key.name(),
                key.android_code()
            )],
        }))
    }

    /// A turn of the rotary dial: one relative input event, with nothing to hold or release.
    async fn turn(&self, key: Key, steps: i32, long_press: bool) -> Outcome {
        if long_press {
            return fail(
                ErrorKind::InvalidArgs,
                format!("{key} is a turn of the dial and cannot be long-pressed"),
            );
        }
        let mut events = Wifi::RelativeInputEvents::new();
        events.relative_input_events.push(dial_turn(steps));
        let mut m = Wifi::InputEventIndication::new();
        m.set_timestamp(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_micros() as u64),
        );
        m.relative_input_event = android_auto::protobuf::MessageField::some(events);
        if self
            .tx
            .send(AndroidAutoMessage::Input(m).sendable())
            .await
            .is_err()
        {
            return fail(
                ErrorKind::Unavailable,
                "the Android Auto session is not running".to_string(),
            );
        }
        Outcome::Ok(Reply::Input(InputResult {
            status: OpStatus::Accepted,
            evidence: vec![format!(
                "sent {key} (a dial turn of {steps:+} on Android key code {}); the phone does not acknowledge buttons",
                key.android_code()
            )],
        }))
    }

    // The same lock serializes the watchdog, live samples and scripted gestures on pointer 0.
    pub async fn release_idle_touch(&self) {
        let mut pointer = self.pointer.lock().await;
        if let Some(p) = pointer
            .as_ref()
            .filter(|p| p.updated.elapsed() >= Duration::from_secs(5))
        {
            let _ = self
                .send_touch(Wifi::touch_action::Enum::POINTER_UP, p.at)
                .await;
            *pointer = None;
        }
    }

    async fn live_touch(&self, sample: opendhu_core::Touch) -> Outcome {
        use Wifi::touch_action::Enum::{DRAG, POINTER_DOWN, POINTER_UP};
        use opendhu_core::TouchPhase::{Down, Move, Up};
        let mut pointer = self.pointer.lock().await;
        let at = (sample.x, sample.y);
        if sample.x >= self.screen.0.into() || sample.y >= self.screen.1.into() {
            return fail(ErrorKind::InvalidArgs, "touch outside the screen");
        }
        let action = match (sample.phase, pointer.is_some()) {
            (Down, false) => POINTER_DOWN,
            (Move, true) => DRAG,
            (Up, true) => POINTER_UP,
            _ => return fail(ErrorKind::InvalidArgs, "expected down, moves, then up"),
        };
        if sample.phase != Up && self.lock().observed != FocusState::On {
            return fail(
                ErrorKind::Other,
                "The phone is not projecting - nothing to touch.",
            );
        }
        if let Err(e) = self.send_touch(action, at).await {
            return Outcome::Err(e);
        }
        *pointer = (sample.phase != Up).then(|| Pointer {
            at,
            updated: Instant::now(),
        });
        Outcome::Ok(Reply::Input(InputResult {
            status: OpStatus::Accepted,
            evidence: vec![format!("sent touch {:?} at {at:?}", sample.phase)],
        }))
    }

    /// A tap is a swipe of zero length and duration. Touch gets no acknowledgement from the phone,
    /// so the best status is `Accepted`: it was sent. The frames that follow are context, not proof.
    async fn touch(&self, from: (u32, u32), to: (u32, u32), duration_ms: u64) -> Outcome {
        let (width, height) = self.screen;
        let pointer = self.pointer.lock().await;
        if pointer.is_some() {
            return fail(ErrorKind::Other, "a live touch is in progress");
        }
        for (x, y) in [from, to] {
            if x >= u32::from(width) || y >= u32::from(height) {
                return fail(
                    ErrorKind::InvalidArgs,
                    format!(
                        "({x}, {y}) is outside the {width}x{height} screen (x 0-{}, y 0-{})",
                        width - 1,
                        height - 1
                    ),
                );
            }
        }
        let frames_before = {
            let i = self.lock();
            if i.observed != FocusState::On {
                return fail(
                    ErrorKind::Other,
                    "The phone is not projecting - nothing to touch.".to_string(),
                );
            }
            i.frames
        };
        use Wifi::touch_action::Enum::{DRAG, POINTER_DOWN, POINTER_UP};
        let sent = async {
            self.send_touch(POINTER_DOWN, from).await?;
            if duration_ms == 0 {
                tokio::time::sleep(TAP_HOLD).await;
            } else {
                let steps = (duration_ms / SWIPE_STEP_MS).max(1);
                for n in 1..=steps {
                    tokio::time::sleep(Duration::from_millis(duration_ms / steps)).await;
                    let at = (lerp(from.0, to.0, n, steps), lerp(from.1, to.1, n, steps));
                    if n < steps {
                        self.send_touch(DRAG, at).await?;
                    }
                }
            }
            self.send_touch(POINTER_UP, to).await
        }
        .await;
        if let Err(e) = sent {
            return Outcome::Err(e);
        }
        tokio::time::sleep(WATCH_AFTER).await;
        let frames = self.lock().frames - frames_before;
        let what = if from == to && duration_ms == 0 {
            format!("tap at ({}, {})", from.0, from.1)
        } else {
            format!(
                "swipe ({}, {}) to ({}, {}) over {duration_ms} ms",
                from.0, from.1, to.0, to.1
            )
        };
        Outcome::Ok(Reply::Input(InputResult {
            status: OpStatus::Accepted,
            evidence: vec![
                format!("sent {what}"),
                format!(
                    "{frames} video frames arrived during and after it (context only: the phone does not acknowledge touch)"
                ),
            ],
        }))
    }

    async fn focus(&self, enabled: bool) -> Outcome {
        let want = FocusState::from_enabled(enabled);
        let (before, already) = {
            let i = self.lock();
            (i.phone_events, i.observed == want)
        };
        let mode = if enabled {
            Wifi::video_focus_mode::Enum::FOCUSED
        } else {
            Wifi::video_focus_mode::Enum::UNFOCUSED
        };
        let mut m = Wifi::VideoFocusIndication::new();
        m.set_focus_mode(mode);
        m.set_unrequested(true);
        if self
            .tx
            .send(AndroidAutoMessage::VideoFocus(m).sendable())
            .await
            .is_err()
        {
            return Outcome::Err(ErrorInfo {
                kind: ErrorKind::Unavailable,
                message: "the Android Auto session is not running".into(),
            });
        }
        {
            let mut i = self.lock();
            i.requested = want;
            i.reported = want;
        }
        let mut evidence = vec![format!("sent VideoFocusIndication {mode:?} (unrequested)")];

        // A phone that already reports the requested state sends nothing new, so waiting out the
        // confirmation window would only delay the answer. Take one look and move on.
        let deadline = Instant::now()
            + if already {
                Duration::ZERO
            } else {
                CONFIRM_WAIT
            };
        let confirmed = loop {
            {
                let i = self.lock();
                if i.phone_events != before && i.observed == want {
                    break true;
                }
            }
            if Instant::now() >= deadline {
                break false;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        let observed = self.lock().observed;
        let status = if confirmed {
            evidence.push(format!("the phone then reported video {}", word(observed)));
            OpStatus::Observed
        } else if already {
            // Nothing changes when the phone is already in the requested state, so no message is
            // expected. Its last report still matches.
            evidence.push(format!(
                "the phone had already reported video {}, so no new message was expected",
                word(observed)
            ));
            OpStatus::Observed
        } else {
            evidence.push(format!(
                "the phone did not confirm within {}s; it still reports video {}",
                CONFIRM_WAIT.as_secs(),
                word(observed)
            ));
            OpStatus::TimedOut
        };
        Outcome::Ok(Reply::Focus(OperationResult {
            status,
            requested: want,
            backend_reported: want,
            observed,
            evidence,
        }))
    }

    async fn screenshot(&self, path: &std::path::Path) -> Outcome {
        let err = fail;
        if !path.is_absolute() {
            return err(ErrorKind::InvalidArgs, "screenshot path must be absolute");
        }
        let stream = {
            let i = self.lock();
            if i.requested == FocusState::Off || (i.observed == FocusState::Off && !i.refreshing) {
                return err(
                    ErrorKind::Other,
                    "Don't have video focus - nothing to screenshot.",
                );
            }
            if !i.have_keyframe || i.sps.is_empty() || i.pps.is_empty() {
                return err(
                    ErrorKind::Unavailable,
                    "no complete picture has arrived from the phone yet",
                );
            }
            let mut s = i.sps.clone();
            s.extend_from_slice(&i.pps);
            s.extend_from_slice(&i.gop);
            s
        };
        match screenshot::decode_to_png(stream, path).await {
            Ok(r) => Outcome::Ok(Reply::Screenshot(r)),
            Err(e) => Outcome::Err(e),
        }
    }

    /// Store a frame. Returns whether the caller should start `refresh_keyframe`.
    fn on_frame(&self, data: &[u8]) -> bool {
        let cropped;
        let data = if self.crop.is_empty() {
            data
        } else {
            cropped = crop::crop_stream(data, self.crop);
            &cropped
        };
        let (picture_ready, refresh) = {
            let mut i = self.lock();
            Self::take_frame(&mut i, data);
            let refresh = !i.refreshing
                && i.have_keyframe
                && i.gop.len() >= GOP_REFRESH
                && i.requested != FocusState::Off
                && i.observed == FocusState::On;
            if refresh {
                i.refreshing = true;
            }
            // Sent under the same lock that updated the buffers, so a viewer that joins gets every
            // frame exactly once: either in its first burst or live.
            if i.streaming {
                if i.burst_pending {
                    // A viewer is waiting for its start: this frame is in the burst, not sent twice.
                    Self::send_burst(&mut i);
                } else {
                    crate::emit_video(data, false);
                }
            }
            (
                i.have_keyframe && !i.sps.is_empty() && !i.pps.is_empty(),
                refresh,
            )
        };
        // "Ready" means a screenshot is possible: the phone said it is projecting AND a decodable
        // picture has arrived. The picture comes about 3 s after the phone's start message, and a
        // screenshot taken in between would fail.
        if picture_ready && !self.ready.swap(true, Ordering::SeqCst) {
            crate::emit(&Line::Event(Event::Ready {
                backend_version: BACKEND_VERSION.into(),
                backend_build: BACKEND_BUILD.into(),
            }));
        }
        refresh
    }

    /// Turn video focus off and on so the phone restarts its encoder, which begins with a keyframe.
    /// The requested focus is unchanged, and a request to turn video off meanwhile is respected.
    async fn refresh_keyframe(&self) {
        for enabled in [false, true] {
            let before = {
                let i = self.lock();
                if enabled && i.requested == FocusState::Off {
                    break;
                }
                i.phone_events
            };
            let mut m = Wifi::VideoFocusIndication::new();
            m.set_focus_mode(if enabled {
                Wifi::video_focus_mode::Enum::FOCUSED
            } else {
                Wifi::video_focus_mode::Enum::UNFOCUSED
            });
            m.set_unrequested(true);
            if self
                .tx
                .send(AndroidAutoMessage::VideoFocus(m).sendable())
                .await
                .is_err()
            {
                break;
            }
            let deadline = Instant::now() + CONFIRM_WAIT;
            while self.lock().phone_events == before && Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
        // The keyframe normally ends the refresh first; this only allows another try.
        tokio::time::sleep(REFRESH_RETRY).await;
        self.lock().refreshing = false;
    }

    /// Start a viewer: parameter sets first, then the last keyframe and what followed. Without a
    /// keyframe yet it does nothing and tries again at the next frame.
    fn send_burst(i: &mut Inner) {
        if !i.have_keyframe || i.sps.is_empty() || i.pps.is_empty() {
            return;
        }
        let mut burst = i.sps.clone();
        burst.extend_from_slice(&i.pps);
        burst.extend_from_slice(&i.gop);
        crate::emit_video(&burst, true);
        i.burst_pending = false;
    }

    fn take_frame(i: &mut Inner, data: &[u8]) {
        i.frames += 1;
        // A buffer may hold one NAL unit or several (the phone can send SPS, PPS and the keyframe
        // together), so each is handled on its own. Judging by the first byte alone missed keyframes
        // that arrived behind a parameter set.
        for nal in nal_units(data) {
            match nal.kind {
                7 => i.sps = nal.bytes.to_vec(),
                8 => i.pps = nal.bytes.to_vec(),
                5 => {
                    i.gop.clear();
                    i.gop.extend_from_slice(nal.bytes);
                    i.have_keyframe = true;
                    i.refreshing = false;
                }
                _ if i.have_keyframe => {
                    if i.gop.len() + nal.bytes.len() > GOP_CAP {
                        i.gop.clear();
                        i.have_keyframe = false;
                    } else {
                        i.gop.extend_from_slice(nal.bytes);
                    }
                }
                _ => {}
            }
        }
    }
}

fn audio_slot(c: AudioChannel) -> usize {
    AudioChannel::ALL.iter().position(|a| *a == c).unwrap_or(0)
}

/// One NAL unit of an Annex-B stream, with its start code.
struct Nal<'a> {
    kind: u8,
    bytes: &'a [u8],
}

/// Split an Annex-B buffer at its start codes (`00 00 01` or `00 00 00 01`).
fn nal_units(data: &[u8]) -> Vec<Nal<'_>> {
    let mut starts = Vec::new();
    let mut n = 0;
    while n + 3 <= data.len() {
        if data[n..n + 3] == [0, 0, 1] {
            // A four-byte start code begins one byte earlier.
            starts.push(if n > 0 && data[n - 1] == 0 { n - 1 } else { n });
            n += 3;
        } else {
            n += 1;
        }
    }
    let mut out = Vec::new();
    for (idx, &start) in starts.iter().enumerate() {
        let end = starts.get(idx + 1).copied().unwrap_or(data.len());
        // The NAL header is the byte after the `01` that ends the start code.
        let header = data[start..end]
            .iter()
            .position(|&b| b == 1)
            .map(|p| start + p + 1);
        if let Some(h) = header.filter(|&h| h < end) {
            out.push(Nal {
                kind: data[h] & 0x1f,
                bytes: &data[start..end],
            });
        }
    }
    out
}

/// One edge of a button press. `meta` and `long_press` are optional in our protocol file, but the
/// head units known to work with Android Auto (OpenAuto, headunit-reloaded) always send all four
/// fields. Without them a phone that had bound the key (Home, Back) did nothing on a press.
fn button_event(key: Key, pressed: bool, long_press: bool) -> Wifi::ButtonEvent {
    let mut event = Wifi::ButtonEvent::new();
    event.set_scan_code(key.android_code());
    event.set_is_pressed(pressed);
    event.set_meta(0);
    event.set_long_press(long_press);
    event
}

/// A turn of the dial by `steps` (negative is anticlockwise), as OpenAuto sends its scroll wheel.
fn dial_turn(steps: i32) -> Wifi::RelativeInputEvent {
    let mut event = Wifi::RelativeInputEvent::new();
    event.set_scan_code(Key::RotateRight.android_code());
    event.set_delta(steps);
    event
}

/// The point `n` of `steps` of the way from `a` to `b`.
fn lerp(a: u32, b: u32, n: u64, steps: u64) -> u32 {
    let (a, b) = (i64::from(a), i64::from(b));
    (a + (b - a) * n as i64 / steps as i64) as u32
}

fn fail(kind: ErrorKind, message: impl Into<String>) -> Outcome {
    Outcome::Err(ErrorInfo {
        kind,
        message: message.into(),
    })
}

fn word(f: FocusState) -> &'static str {
    match f {
        FocusState::On => "on",
        FocusState::Off => "off",
        FocusState::Unknown => "unknown",
    }
}

#[derive(Clone)]
pub struct Hu(pub Arc<Shared>);

impl std::ops::Deref for Hu {
    type Target = Shared;
    fn deref(&self) -> &Shared {
        &self.0
    }
}

const CERT_ENV: &str = "OPENDHU_NATIVE_CERT";
const KEY_ENV: &str = "OPENDHU_NATIVE_KEY";
const RESOLUTION_ENV: &str = "OPENDHU_NATIVE_RESOLUTION";
const MARGINS_ENV: &str = "OPENDHU_NATIVE_MARGINS";
const DPI_ENV: &str = "OPENDHU_NATIVE_DPI";
/// What the head unit declared before a car's dpi could be given.
const DEFAULT_DPI: u16 = 111;

/// The car screen this session projects to.
struct Display {
    resolution: Wifi::video_resolution::Enum,
    /// The video size, in pixels.
    video: (u16, u16),
    /// Width and height of the video the phone leaves blank around the screen.
    margins: (u16, u16),
    dpi: u16,
}

/// The display from `OPENDHU_NATIVE_RESOLUTION`, `OPENDHU_NATIVE_MARGINS` (`WIDTHxHEIGHT`, as a DHU
/// `.ini`'s `marginwidth` and `marginheight`) and `OPENDHU_NATIVE_DPI`. The daemon checks them
/// before it starts the head unit; a bad value here is warned about and ignored.
fn display_from_env() -> Display {
    let (resolution, video) = resolution_from_env();
    let margins = env_value(MARGINS_ENV)
        .and_then(|value| {
            let parsed = parse_margins(&value, video);
            if parsed.is_none() {
                log::warn!(
                    "{MARGINS_ENV}={value:?} is not WIDTHxHEIGHT smaller than the {}x{} video; using no margins",
                    video.0,
                    video.1
                );
            }
            parsed
        })
        .unwrap_or((0, 0));
    let dpi = env_value(DPI_ENV)
        .and_then(|value| {
            let parsed = value.parse().ok().filter(|dpi| (1..=1000).contains(dpi));
            if parsed.is_none() {
                log::warn!("{DPI_ENV}={value:?} is not a dpi; using {DEFAULT_DPI}");
            }
            parsed
        })
        .unwrap_or(DEFAULT_DPI);
    Display {
        resolution,
        video,
        margins,
        dpi,
    }
}

fn parse_margins(value: &str, video: (u16, u16)) -> Option<(u16, u16)> {
    let (w, h) = value.split_once('x')?;
    let (w, h): (u16, u16) = (w.trim().parse().ok()?, h.trim().parse().ok()?);
    (w < video.0 && h < video.1).then_some((w, h))
}

/// The video resolution class and the screen size (pixels) that goes with it, matching the sizes
/// Google's own DHU offers at each class.
fn resolution_for_name(name: &str) -> Option<(Wifi::video_resolution::Enum, u16, u16)> {
    match name {
        "480p" => Some((Wifi::video_resolution::Enum::_480p, 800, 480)),
        "720p" => Some((Wifi::video_resolution::Enum::_720p, 1280, 720)),
        "1080p" => Some((Wifi::video_resolution::Enum::_1080p, 1920, 1080)),
        _ => None,
    }
}

/// `OPENDHU_NATIVE_RESOLUTION` (`480p`, `720p` or `1080p`); unset or unrecognised falls back to the
/// default 480p screen (`SCREEN_WIDTH` x `SCREEN_HEIGHT`) with a warning for the latter.
fn resolution_from_env() -> (Wifi::video_resolution::Enum, (u16, u16)) {
    let default = (
        Wifi::video_resolution::Enum::_480p,
        (SCREEN_WIDTH, SCREEN_HEIGHT),
    );
    match env_value(RESOLUTION_ENV) {
        None => default,
        Some(name) => match resolution_for_name(&name) {
            Some((resolution, width, height)) => (resolution, (width, height)),
            None => {
                log::warn!(
                    "{RESOLUTION_ENV}={name:?} is not one of 480p, 720p, 1080p; using the default 480p screen"
                );
                default
            }
        },
    }
}

fn env_value(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// The head unit's own TLS credential, when both paths are set. Neither path means the vendored
/// certificate. One path without the other is a configuration error.
fn present(path: Option<&str>) -> Option<&str> {
    path.map(str::trim).filter(|path| !path.is_empty())
}

type CertificateAndKey = (Vec<u8>, Vec<u8>);

fn load_home_certificate(
    cert_path: Option<&str>,
    key_path: Option<&str>,
    home: Option<&std::path::Path>,
) -> Result<Option<CertificateAndKey>, String> {
    let current = home.map(|home| home.join(".config/opendhu/credentials"));
    load_certificate(cert_path, key_path, current.as_deref())
}

/// Explicit paths override the standard credential pair. An incomplete or unreadable pair is
/// an error; only an absent pair permits the bundled certificate.
fn load_certificate(
    cert_path: Option<&str>,
    key_path: Option<&str>,
    credentials_dir: Option<&std::path::Path>,
) -> Result<Option<CertificateAndKey>, String> {
    if present(cert_path).is_some() || present(key_path).is_some() {
        return load_custom_certificate(cert_path, key_path);
    }
    let Some(dir) = credentials_dir else {
        return Ok(None);
    };
    let cert = dir.join("head-unit-cert.pem");
    let key = dir.join("head-unit-key.pem");
    let exists = |path: &std::path::Path| {
        path.try_exists()
            .map_err(|e| format!("cannot inspect {}: {e}", path.display()))
    };
    if !exists(&cert)? && !exists(&key)? {
        return Ok(None);
    }
    load_custom_certificate(Some(&cert.to_string_lossy()), Some(&key.to_string_lossy()))
}

fn load_custom_certificate(
    cert_path: Option<&str>,
    key_path: Option<&str>,
) -> Result<Option<CertificateAndKey>, String> {
    match (present(cert_path), present(key_path)) {
        (None, None) => Ok(None),
        (Some(cert), Some(key)) => Ok(Some((read_pem(CERT_ENV, cert)?, read_pem(KEY_ENV, key)?))),
        (Some(_), None) => Err(format!(
            "{CERT_ENV} is set but {KEY_ENV} is not; set both paths, or neither"
        )),
        (None, Some(_)) => Err(format!(
            "{KEY_ENV} is set but {CERT_ENV} is not; set both paths, or neither"
        )),
    }
}

fn read_pem(name: &str, path: &str) -> Result<Vec<u8>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read {name} ({path}): {e}"))?;
    if !String::from_utf8_lossy(&bytes).contains("-----BEGIN ") {
        return Err(format!(
            "{name} ({path}) is not a PEM file; expected a -----BEGIN line"
        ));
    }
    Ok(bytes)
}

/// Custom development credentials need the DHU make/model identity for debug-app eligibility.
/// Keep the explicit identity override for comparisons with an ordinary head unit.
fn head_unit_info(identity: Option<&str>, custom_certificate: bool) -> HeadUnitInfo {
    let as_dhu = identity
        .map(|value| value == "dhu")
        .unwrap_or(custom_certificate);
    if as_dhu {
        // The upstream `name` field is wire field 2: the vehicle make, not a display name.
        HeadUnitInfo {
            name: "Google".into(),
            car_model: "Desktop Head Unit".into(),
            car_year: "2015".into(),
            car_serial: "0".into(),
            left_hand: true,
            head_manufacturer: "Google".into(),
            head_model: "Desktop Head Unit".into(),
            sw_build: "2022-03-30-438482292".into(),
            sw_version: "2.0-mac-arm64".into(),
            native_media: true,
            hide_clock: Some(true),
        }
    } else {
        HeadUnitInfo {
            name: "openDHU".into(),
            car_model: "opendhu-native-hu".into(),
            car_year: "2026".into(),
            car_serial: "1".into(),
            left_hand: false,
            head_manufacturer: "openDHU".into(),
            head_model: "opendhu-native-hu".into(),
            sw_build: "1".into(),
            sw_version: env!("CARGO_PKG_VERSION").into(),
            native_media: true,
            hide_clock: Some(true),
        }
    }
}

pub async fn run(hu: Arc<Shared>, setup: &AndroidAutoSetup) -> Result<(), String> {
    let home = std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(std::path::PathBuf::from);
    let custom_certificate = load_home_certificate(
        env_value(CERT_ENV).as_deref(),
        env_value(KEY_ENV).as_deref(),
        home.as_deref(),
    )?;
    let config = AndroidAutoConfiguration {
        unit: head_unit_info(
            env_value("OPENDHU_NATIVE_IDENTITY").as_deref(),
            custom_certificate.is_some(),
        ),
        custom_certificate,
    };
    hu.lock().certificate_source = Some(
        if config.custom_certificate.is_some() {
            "custom"
        } else {
            "built-in"
        }
        .into(),
    );
    if let Some(endpoint) = env_value("OPENDHU_NATIVE_TCP") {
        let endpoint =
            opendhu_native::validate_tcp_endpoint(&endpoint).map_err(|e| e.to_string())?;
        Box::new(Hu(hu)).run_tcp(config, endpoint).await
    } else {
        let mut tasks = tokio::task::JoinSet::new();
        Box::new(Hu(hu)).run(config, &mut tasks, setup).await
    }
}

#[async_trait::async_trait]
impl AndroidAutoVideoChannelTrait for Hu {
    async fn receive_video(&self, data: Vec<u8>, _timestamp: Option<u64>) {
        if self.on_frame(&data) {
            let hu = Arc::clone(&self.0);
            tokio::spawn(async move { hu.refresh_keyframe().await });
        }
    }
    async fn setup_video(&self) -> Result<(), ()> {
        Ok(())
    }
    async fn teardown_video(&self) {}
    async fn wait_for_focus(&self) {
        // The library answers the setup request by granting focus right after this returns.
        self.lock().reported = FocusState::On;
    }
    async fn set_focus(&self, _focus: bool) {}
    fn retrieve_video_configuration(&self) -> &VideoConfiguration {
        &self.video
    }
    async fn phone_video_started(&self, _session: i32) {
        let refreshing = {
            let mut i = self.lock();
            i.observed = FocusState::On;
            i.phone_events += 1;
            i.refreshing
        };
        if refreshing {
            return;
        }
        crate::emit(&Line::Event(Event::Video {
            state: FocusState::On,
        }));
    }
    async fn phone_video_stopped(&self) {
        let refreshing = {
            let mut i = self.lock();
            i.observed = FocusState::Off;
            i.phone_events += 1;
            i.refreshing
        };
        if refreshing {
            return;
        }
        crate::emit(&Line::Event(Event::Video {
            state: FocusState::Off,
        }));
    }
}

#[async_trait::async_trait]
impl AndroidAutoSensorTrait for Hu {
    fn get_supported_sensors(&self) -> &SensorInformation {
        &self.sensors
    }
    async fn start_sensor(&self, stype: Wifi::sensor_type::Enum) -> Result<(), ()> {
        let mut m = Wifi::SensorEventIndication::new();
        match stype {
            Wifi::sensor_type::Enum::DRIVING_STATUS => {
                let mut d = Wifi::DrivingStatus::new();
                d.set_status(Wifi::DrivingStatusEnum::UNRESTRICTED as i32);
                m.driving_status.push(d);
            }
            Wifi::sensor_type::Enum::NIGHT_DATA => {
                let mut d = Wifi::NightMode::new();
                d.set_is_night(false);
                m.night_mode.push(d);
            }
            _ => return Err(()),
        }
        self.tx
            .send(AndroidAutoMessage::Sensor(m).sendable())
            .await
            .map_err(|_| ())
    }
}

#[async_trait::async_trait]
impl AndroidAutoAudioOutputTrait for Hu {
    async fn open_output_channel(&self, _t: AudioChannelType) -> Result<(), ()> {
        Ok(())
    }
    async fn close_output_channel(&self, _t: AudioChannelType) -> Result<(), ()> {
        Ok(())
    }
    async fn receive_output_audio(&self, t: AudioChannelType, data: Vec<u8>) {
        let channel = match t {
            AudioChannelType::Media => AudioChannel::Media,
            AudioChannelType::System => AudioChannel::System,
            AudioChannelType::Speech => AudioChannel::Speech,
        };
        let slot = audio_slot(channel);
        let mut i = self.lock();
        i.audio_bytes[slot] += data.len() as u64;
        if i.audio_streaming[slot] {
            crate::emit_audio(channel, &data);
        }
    }
    async fn start_output_audio(&self, _t: AudioChannelType) {}
    async fn stop_output_audio(&self, _t: AudioChannelType) {}
}

#[async_trait::async_trait]
impl AndroidAutoInputChannelTrait for Hu {
    async fn binding_request(&self, _code: u32) -> Result<(), ()> {
        Ok(())
    }
    fn retrieve_input_configuration(&self) -> &InputConfiguration {
        &self.input
    }
}

#[async_trait::async_trait]
impl AndroidAutoAudioInputTrait for Hu {
    async fn open_input_channel(&self) -> Result<(), ()> {
        Ok(())
    }
    async fn close_input_channel(&self) -> Result<(), ()> {
        Ok(())
    }
    async fn start_input_audio(&self) {}
    async fn stop_input_audio(&self) {}
    async fn audio_input_ack(&self, _chan: u8, _ack: Wifi::AVMediaAckIndication) {}
}

impl AndroidAutoWiredTrait for Hu {}

#[async_trait::async_trait]
impl AndroidAutoMainTrait for Hu {
    async fn connect(&self) {}
    async fn disconnect(&self) {}
    async fn get_receiver(
        &self,
    ) -> Option<tokio::sync::mpsc::Receiver<SendableAndroidAutoMessage>> {
        self.rx.lock().await.take()
    }
    fn supports_wired(&self) -> Option<Arc<dyn AndroidAutoWiredTrait>> {
        Some(Arc::new(self.clone()))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn margins_must_leave_part_of_the_video() {
        assert_eq!(super::parse_margins("878x0", (1920, 1080)), Some((878, 0)));
        assert_eq!(
            super::parse_margins(" 128 x 415 ", (1920, 1080)),
            Some((128, 415))
        );
        assert_eq!(super::parse_margins("1920x0", (1920, 1080)), None);
        assert_eq!(super::parse_margins("878", (1920, 1080)), None);
        assert_eq!(super::parse_margins("-1x0", (1920, 1080)), None);
    }

    use super::*;

    #[test]
    fn custom_credentials_use_the_developer_head_unit_identity() {
        let unit = head_unit_info(None, true);
        // These are the four make/model fields checked by Android Auto for DHU app eligibility.
        assert_eq!(unit.name, "Google");
        assert_eq!(unit.car_model, "Desktop Head Unit");
        assert_eq!(unit.head_manufacturer, "Google");
        assert_eq!(unit.head_model, "Desktop Head Unit");
        assert_eq!(head_unit_info(None, false).name, "openDHU");
        assert_eq!(head_unit_info(Some("opendhu"), true).name, "openDHU");
        assert_eq!(head_unit_info(Some("dhu"), false).name, "Google");
    }

    #[test]
    fn credentials_are_loaded_from_home() {
        let home = std::env::temp_dir().join(format!("opendhu-home-cert-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let current = home.join(".config/opendhu/credentials");
        let cert = b"-----BEGIN CERTIFICATE-----\nlegacy\n";
        assert_eq!(
            load_home_certificate(None, None, Some(&home)).unwrap(),
            None
        );
        std::fs::create_dir_all(&current).unwrap();
        std::fs::write(current.join("head-unit-cert.pem"), cert).unwrap();
        assert!(load_home_certificate(None, None, Some(&home)).is_err());
        let new_key = b"-----BEGIN PRIVATE KEY-----\ncurrent\n";
        std::fs::write(current.join("head-unit-key.pem"), new_key).unwrap();
        assert_eq!(
            load_home_certificate(None, None, Some(&home)).unwrap(),
            Some((cert.to_vec(), new_key.to_vec()))
        );
        assert!(load_home_certificate(Some("missing.pem"), None, Some(&home)).is_err());
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn standard_credentials_are_discovered_and_explicit_paths_take_priority() {
        let dir = std::env::temp_dir().join(format!("opendhu-default-cert-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(load_certificate(None, None, Some(&dir)).unwrap(), None);
        let cert = dir.join("head-unit-cert.pem");
        let key = dir.join("head-unit-key.pem");
        let cert_pem = b"-----BEGIN CERTIFICATE-----\ndefault-cert\n";
        let key_pem = b"-----BEGIN PRIVATE KEY-----\ndefault-key\n";
        std::fs::write(&cert, cert_pem).unwrap();
        assert!(
            load_certificate(None, None, Some(&dir))
                .unwrap_err()
                .contains("head-unit-key.pem")
        );
        std::fs::write(&key, key_pem).unwrap();
        assert_eq!(
            load_certificate(None, None, Some(&dir)).unwrap(),
            Some((cert_pem.to_vec(), key_pem.to_vec()))
        );
        let other_cert = dir.join("other-cert.pem");
        std::fs::write(&other_cert, b"-----BEGIN CERTIFICATE-----\noverride\n").unwrap();
        let loaded = load_certificate(other_cert.to_str(), key.to_str(), Some(&dir))
            .unwrap()
            .unwrap();
        assert!(loaded.0.ends_with(b"override\n"));
        assert!(load_certificate(other_cert.to_str(), None, Some(&dir)).is_err());
        std::fs::write(&cert, b"invalid").unwrap();
        assert!(
            load_certificate(None, None, Some(&dir))
                .unwrap_err()
                .contains("PEM")
        );
        std::fs::remove_file(&cert).unwrap();
        assert!(
            load_certificate(None, None, Some(&dir))
                .unwrap_err()
                .contains("head-unit-cert.pem")
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn neither_certificate_path_keeps_the_built_in_certificate() {
        assert_eq!(load_custom_certificate(None, None).unwrap(), None);
        assert_eq!(load_custom_certificate(Some(""), Some("  ")).unwrap(), None);
    }

    #[test]
    fn one_certificate_path_without_the_other_is_refused() {
        let missing_key = load_custom_certificate(Some("cert.pem"), None).unwrap_err();
        assert!(missing_key.contains(KEY_ENV), "{missing_key}");
        let missing_cert = load_custom_certificate(None, Some("key.pem")).unwrap_err();
        assert!(missing_cert.contains(CERT_ENV), "{missing_cert}");
    }

    #[test]
    fn both_pem_files_are_passed_through_and_a_bad_file_is_named() {
        let dir = std::env::temp_dir().join(format!(
            "opendhu-cert-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cert = dir.join("head-unit-cert.pem");
        let key = dir.join("head-unit-key.pem");
        std::fs::write(
            &cert,
            b"-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n",
        )
        .unwrap();
        std::fs::write(&key, b"not a pem file").unwrap();
        let bad = load_custom_certificate(cert.to_str(), key.to_str()).unwrap_err();
        assert!(bad.contains(KEY_ENV) && bad.contains("PEM"), "{bad}");

        std::fs::write(
            &key,
            b"-----BEGIN PRIVATE KEY-----\nabc\n-----END PRIVATE KEY-----\n",
        )
        .unwrap();
        let (loaded_cert, loaded_key) = load_custom_certificate(cert.to_str(), key.to_str())
            .unwrap()
            .expect("both files are present");
        assert!(loaded_cert.starts_with(b"-----BEGIN CERTIFICATE-----"));
        assert!(loaded_key.starts_with(b"-----BEGIN PRIVATE KEY-----"));

        let missing = load_custom_certificate(
            Some(dir.join("missing-cert.pem").to_str().unwrap()),
            key.to_str(),
        )
        .unwrap_err();
        assert!(missing.contains(CERT_ENV), "{missing}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn lerp_runs_from_start_to_end_in_either_direction() {
        assert_eq!(lerp(0, 100, 0, 4), 0);
        assert_eq!(lerp(0, 100, 2, 4), 50);
        assert_eq!(lerp(0, 100, 4, 4), 100);
        assert_eq!(lerp(100, 0, 1, 4), 75);
        assert_eq!(lerp(7, 7, 3, 5), 7);
    }

    #[tokio::test]
    async fn touches_outside_the_screen_or_without_video_or_with_a_bad_duration_are_refused() {
        let hu = Shared::new();
        let outside = hu
            .handle(Command::Tap {
                x: SCREEN_WIDTH.into(),
                y: 0,
            })
            .await;
        match outside {
            Outcome::Err(e) => {
                assert_eq!(e.kind, ErrorKind::InvalidArgs);
                assert!(e.message.contains("outside the 800x480 screen"), "{e:?}");
            }
            _ => panic!("must refuse"),
        }
        let none = hu.handle(Command::Tap { x: 1, y: 1 }).await;
        assert!(matches!(
            none,
            Outcome::Err(ErrorInfo {
                kind: ErrorKind::Other,
                ..
            })
        ));
        for ms in [0, SWIPE_MIN_MS - 1, SWIPE_MAX_MS + 1] {
            let r = hu
                .handle(Command::Swipe {
                    x1: 0,
                    y1: 0,
                    x2: 5,
                    y2: 5,
                    duration_ms: ms,
                })
                .await;
            assert!(
                matches!(
                    r,
                    Outcome::Err(ErrorInfo {
                        kind: ErrorKind::InvalidArgs,
                        ..
                    })
                ),
                "{ms} ms"
            );
        }
    }

    #[tokio::test]
    async fn a_button_press_sends_down_then_up_and_is_refused_without_video() {
        let hu = Shared::new();
        let refused = hu
            .handle(Command::Key {
                key: Key::Home,
                long_press: false,
            })
            .await;
        assert!(matches!(
            refused,
            Outcome::Err(ErrorInfo {
                kind: ErrorKind::Other,
                ..
            })
        ));
        hu.lock().observed = FocusState::On;
        let mut rx = hu.rx.lock().await.take().unwrap();
        let Outcome::Ok(Reply::Input(r)) = hu
            .handle(Command::Key {
                key: Key::Back,
                long_press: false,
            })
            .await
        else {
            panic!("a key press must be accepted");
        };
        assert_eq!(r.status, OpStatus::Accepted);
        assert!(
            r.evidence[0].contains("back") && r.evidence[0].contains("code 4"),
            "{:?}",
            r.evidence
        );
        let mut sent = 0;
        while rx.try_recv().is_ok() {
            sent += 1;
        }
        assert_eq!(sent, 2, "a press is a down and an up");
    }

    #[test]
    fn a_viewer_that_asks_before_a_keyframe_gets_its_burst_when_one_arrives() {
        let hu = Shared::new();
        {
            let mut i = hu.lock();
            i.streaming = true;
            i.burst_pending = true;
            Shared::send_burst(&mut i); // nothing to send yet
            assert!(i.burst_pending, "still waiting for a keyframe");
        }
        hu.on_frame(&SPS);
        hu.on_frame(&PPS);
        assert!(hu.lock().burst_pending);
        hu.on_frame(&IDR);
        assert!(!hu.lock().burst_pending, "the keyframe completed the burst");
    }

    #[tokio::test]
    async fn a_dial_turn_is_one_relative_event_and_cannot_be_held() {
        let hu = Shared::new();
        hu.lock().observed = FocusState::On;
        let mut rx = hu.rx.lock().await.take().unwrap();
        let Outcome::Ok(Reply::Input(r)) = hu
            .handle(Command::Key {
                key: Key::RotateLeft,
                long_press: false,
            })
            .await
        else {
            panic!("a turn must be accepted");
        };
        assert!(
            r.evidence[0].contains("a dial turn of -1"),
            "{:?}",
            r.evidence
        );
        let mut sent = 0;
        while rx.try_recv().is_ok() {
            sent += 1;
        }
        assert_eq!(sent, 1, "a turn has no press and release");
        let turn = dial_turn(-1);
        assert_eq!((turn.scan_code(), turn.delta()), (65536, -1));
        let Outcome::Err(e) = hu
            .handle(Command::Key {
                key: Key::RotateRight,
                long_press: true,
            })
            .await
        else {
            panic!("a turn cannot be long-pressed");
        };
        assert_eq!(e.kind, ErrorKind::InvalidArgs);
    }

    #[test]
    fn a_button_event_carries_every_field_a_phone_expects() {
        let down = button_event(Key::Home, true, false);
        assert_eq!(down.scan_code(), 3);
        assert!(down.is_pressed());
        assert!(down.has_meta() && down.meta() == 0);
        assert!(down.has_long_press() && !down.long_press());
        assert!(button_event(Key::Back, false, true).long_press());
    }

    #[test]
    fn every_button_is_declared_to_the_phone() {
        let hu = Shared::new();
        for k in Key::ALL {
            assert!(
                hu.input.keycodes.contains(&k.android_code()),
                "{k} is not declared"
            );
        }
        let dial = hu.input.keycodes.iter().filter(|c| **c == 65536).count();
        assert_eq!(dial, 1, "the dial's code is declared once");
    }

    #[tokio::test]
    async fn live_touch_sends_each_sample_immediately_and_releases_an_abandoned_drag() {
        use opendhu_core::TouchPhase::{Down, Move, Up};
        let hu = Shared::new();
        let mut rx = hu.rx.lock().await.take().unwrap();
        let sample = |phase, x| Command::Touch(opendhu_core::Touch { phase, x, y: 20 });
        assert!(matches!(hu.handle(sample(Down, 1)).await, Outcome::Err(_)));
        hu.lock().observed = FocusState::On;
        for cmd in [sample(Move, 1), sample(Up, 1), sample(Down, u32::MAX)] {
            assert!(matches!(hu.handle(cmd).await, Outcome::Err(_)));
        }
        assert!(rx.try_recv().is_err());
        for phase in [Down, Move, Up, Down, Move] {
            assert!(matches!(
                hu.handle(sample(phase, 10)).await,
                Outcome::Ok(Reply::Input(_))
            ));
            assert!(rx.try_recv().is_ok());
        }
        assert!(matches!(hu.handle(sample(Down, 1)).await, Outcome::Err(_)));
        assert!(matches!(
            hu.handle(Command::Tap { x: 1, y: 2 }).await,
            Outcome::Err(_)
        ));
        hu.release_idle_touch().await;
        assert!(rx.try_recv().is_err());
        hu.pointer.lock().await.as_mut().unwrap().updated -= Duration::from_secs(6);
        hu.release_idle_touch().await;
        assert!(rx.try_recv().is_ok());
        assert!(hu.pointer.lock().await.is_none());
        hu.release_idle_touch().await;
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_tap_sends_down_then_up_and_a_swipe_drags_in_between() {
        let hu = Shared::new();
        hu.lock().observed = FocusState::On;
        let mut rx = hu.rx.lock().await.take().unwrap();
        let Outcome::Ok(Reply::Input(r)) = hu.handle(Command::Tap { x: 10, y: 20 }).await else {
            panic!("tap must be accepted");
        };
        assert_eq!(r.status, OpStatus::Accepted);
        assert!(
            r.evidence[0].contains("tap at (10, 20)"),
            "{:?}",
            r.evidence
        );
        let mut sent = 0;
        while rx.try_recv().is_ok() {
            sent += 1;
        }
        assert_eq!(sent, 2, "a tap is a down and an up");
        let Outcome::Ok(Reply::Input(_)) = hu
            .handle(Command::Swipe {
                x1: 0,
                y1: 0,
                x2: 100,
                y2: 0,
                duration_ms: 100,
            })
            .await
        else {
            panic!("swipe must be accepted");
        };
        let mut sent = 0;
        while rx.try_recv().is_ok() {
            sent += 1;
        }
        assert!(sent >= 4, "down, several drags, up: {sent}");
    }

    const SPS: [u8; 8] = [0, 0, 0, 1, 0x67, 0x42, 0, 0x1f];
    const PPS: [u8; 7] = [0, 0, 0, 1, 0x68, 0xce, 0x3c];
    const IDR: [u8; 7] = [0, 0, 0, 1, 0x65, 0xb8, 0x4f];
    const P: [u8; 7] = [0, 0, 0, 1, 0x21, 0xe2, 0x05];

    #[test]
    fn the_buffer_for_a_screenshot_is_config_then_the_last_keyframe_and_what_followed() {
        let hu = Shared::new();
        hu.on_frame(&SPS);
        hu.on_frame(&PPS);
        hu.on_frame(&P); // before any keyframe: not decodable, so not kept
        hu.on_frame(&IDR);
        hu.on_frame(&P);
        hu.on_frame(&IDR); // a new keyframe starts over
        hu.on_frame(&P);
        let i = hu.lock();
        assert!(i.have_keyframe);
        assert_eq!(i.frames, 7);
        assert_eq!((i.sps.as_slice(), i.pps.as_slice()), (&SPS[..], &PPS[..]));
        let mut gop = IDR.to_vec();
        gop.extend_from_slice(&P);
        assert_eq!(i.gop, gop);
    }

    #[test]
    fn a_keyframe_that_arrives_behind_the_parameter_sets_in_one_buffer_is_found() {
        // Regression: judging a buffer by its first NAL unit missed this, and screenshots failed with
        // "no complete picture has arrived" right after a focus change.
        let hu = Shared::new();
        let mut all = SPS.to_vec();
        all.extend_from_slice(&PPS);
        all.extend_from_slice(&IDR);
        hu.on_frame(&all);
        let i = hu.lock();
        assert!(i.have_keyframe);
        assert_eq!((i.sps.as_slice(), i.pps.as_slice()), (&SPS[..], &PPS[..]));
        assert_eq!(i.gop, IDR);
    }

    #[test]
    fn the_head_unit_is_ready_only_when_a_decodable_picture_has_arrived() {
        // Regression: ready used to fire on the phone's start message, about 3 s before the first
        // picture, so a screenshot right after `aa session start` failed.
        let hu = Shared::new();
        hu.on_frame(&SPS);
        hu.on_frame(&PPS);
        assert!(
            !hu.ready.load(Ordering::SeqCst),
            "parameter sets alone are not a picture"
        );
        hu.on_frame(&P);
        assert!(!hu.ready.load(Ordering::SeqCst));
        hu.on_frame(&IDR);
        assert!(hu.ready.load(Ordering::SeqCst));
    }

    #[test]
    fn nal_units_are_split_at_three_and_four_byte_start_codes() {
        let mut buf = vec![0, 0, 1, 0x67, 9];
        buf.extend_from_slice(&[0, 0, 0, 1, 0x68, 8]);
        buf.extend_from_slice(&[0, 0, 1, 0x65, 7, 7]);
        let kinds: Vec<(u8, usize)> = nal_units(&buf)
            .iter()
            .map(|n| (n.kind, n.bytes.len()))
            .collect();
        assert_eq!(kinds, [(7, 5), (8, 6), (5, 6)]);
        assert!(nal_units(&[1, 2, 3]).is_empty());
        assert!(
            nal_units(&[0, 0, 1]).is_empty(),
            "a start code with no header byte"
        );
    }

    /// One P-frame NAL unit of `len` bytes (zeros never form a start code).
    fn p_frame(len: usize) -> Vec<u8> {
        let mut nal = vec![0, 0, 0, 1, 0x21];
        nal.resize(len, 0);
        nal
    }

    #[test]
    fn a_long_run_without_a_keyframe_asks_for_one_once_until_it_arrives() {
        let hu = Shared::new();
        hu.lock().observed = FocusState::On;
        for frame in [&SPS[..], &PPS, &IDR, &P] {
            assert!(!hu.on_frame(frame));
        }
        assert!(
            hu.on_frame(&p_frame(GOP_REFRESH)),
            "the run reached the refresh size"
        );
        assert!(!hu.on_frame(&P), "one refresh at a time");
        hu.on_frame(&IDR);
        assert!(!hu.lock().refreshing, "the keyframe ends the refresh");

        // Video that was turned off on request is left off.
        hu.lock().requested = FocusState::Off;
        assert!(!hu.on_frame(&p_frame(GOP_REFRESH)));
    }

    #[tokio::test]
    async fn the_phone_stopping_video_for_a_refresh_does_not_refuse_screenshots() {
        let hu = Shared::new();
        hu.on_frame(&SPS);
        hu.on_frame(&PPS);
        hu.on_frame(&IDR);
        {
            let mut i = hu.lock();
            i.observed = FocusState::Off;
            i.refreshing = true;
        }
        if let Outcome::Err(e) = hu.screenshot(std::path::Path::new("/tmp/x.png")).await {
            assert!(!e.message.contains("nothing to screenshot"), "{e:?}");
        }
    }

    #[tokio::test]
    async fn a_refresh_turns_video_off_and_on_without_changing_the_request() {
        let hu = Arc::new(Shared::new());
        {
            let mut i = hu.lock();
            i.requested = FocusState::On;
            i.observed = FocusState::On;
            i.refreshing = true;
        }
        let mut rx = hu.rx.lock().await.take().unwrap();
        let refresh = tokio::spawn({
            let hu = Arc::clone(&hu);
            async move { hu.refresh_keyframe().await }
        });
        for observed in [FocusState::Off, FocusState::On] {
            tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .expect("a focus indication is sent")
                .unwrap();
            let mut i = hu.lock();
            i.observed = observed;
            i.phone_events += 1;
        }
        assert_eq!(hu.lock().requested, FocusState::On);
        refresh.abort();
    }

    #[tokio::test]
    async fn screenshots_are_refused_without_video_or_a_keyframe() {
        let hu = Shared::new();
        let path = std::path::Path::new("/tmp/x.png");
        let none = hu.screenshot(path).await;
        assert!(matches!(
            none,
            Outcome::Err(ErrorInfo {
                kind: ErrorKind::Unavailable,
                ..
            })
        ));
        hu.on_frame(&SPS);
        hu.on_frame(&IDR);
        hu.lock().observed = FocusState::Off;
        let off = hu.screenshot(path).await;
        match off {
            Outcome::Err(e) => assert!(e.message.contains("nothing to screenshot"), "{e:?}"),
            _ => panic!("must refuse while video is off"),
        }
        let rel = hu.screenshot(std::path::Path::new("x.png")).await;
        assert!(matches!(
            rel,
            Outcome::Err(ErrorInfo {
                kind: ErrorKind::InvalidArgs,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn focus_that_the_phone_never_confirms_is_a_timeout_not_a_success() {
        let hu = Shared::new();
        hu.lock().observed = FocusState::On;
        // The channel has a receiver, so the send works, but no phone answers.
        let Outcome::Ok(Reply::Focus(r)) = hu.focus(false).await else {
            panic!("expected a focus reply");
        };
        assert_eq!(r.status, OpStatus::TimedOut);
        assert_eq!(r.requested, FocusState::Off);
        assert_eq!(
            r.observed,
            FocusState::On,
            "observed is the phone's word, not ours"
        );
    }

    #[tokio::test]
    async fn focus_the_phone_confirms_is_observed() {
        let hu = Arc::new(Shared::new());
        hu.lock().observed = FocusState::On;
        let h2 = Arc::clone(&hu);
        let phone = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            let mut i = h2.lock();
            i.observed = FocusState::Off;
            i.phone_events += 1;
        });
        let Outcome::Ok(Reply::Focus(r)) = hu.focus(false).await else {
            panic!("expected a focus reply");
        };
        phone.await.unwrap();
        assert_eq!(r.status, OpStatus::Observed);
        assert_eq!(r.observed, FocusState::Off);
    }

    #[tokio::test]
    async fn asking_for_the_state_the_phone_already_reported_is_observed_with_a_note() {
        let hu = Shared::new();
        hu.lock().observed = FocusState::Off;
        let Outcome::Ok(Reply::Focus(r)) = hu.focus(false).await else {
            panic!("expected a focus reply");
        };
        // No message is expected here, but we still wait out the confirmation window only if needed.
        assert_eq!(r.status, OpStatus::Observed);
        assert!(
            r.evidence.iter().any(|e| e.contains("already reported")),
            "{:?}",
            r.evidence
        );
    }
}
