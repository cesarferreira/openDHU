//! Optional host channel: a duplex socket on fd 3, separate from the terminal.
use crate::{Msg, term::Size};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::os::fd::FromRawFd;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

#[derive(Default, PartialEq, Debug)]
pub enum Pane {
    #[default]
    Normal,
    Expanded,
    Hidden,
}

impl Pane {
    pub fn rows(&self, size: Size) -> u32 {
        let available = size.rows.saturating_sub(5);
        match self {
            Self::Normal => (size.rows / 3).saturating_sub(3).max(5).min(available),
            Self::Expanded => (size.rows * 2 / 3).min(available),
            Self::Hidden => 0,
        }
    }

    pub fn toggle(&mut self, mode: Self) {
        *self = if *self == mode { Self::Normal } else { mode };
    }
}

struct FrameRate {
    since: Instant,
    frames: u32,
}

impl FrameRate {
    fn sample(&mut self, now: Instant) -> Option<u32> {
        let elapsed = now.duration_since(self.since);
        if elapsed < Duration::from_secs(1) {
            return None;
        }
        self.since = now;
        let frames = std::mem::take(&mut self.frames);
        Some((f64::from(frames) / elapsed.as_secs_f64()).round() as u32)
    }
}

pub struct Dashboard {
    host: File,
    pub pane: Pane,
    pub title: String,
    pub status: String,
    pub panel: Vec<String>,
    pub hints: String,
    pub keys: String,
    viewport: Option<String>,
    rate: Option<FrameRate>,
    pub surface: Option<(u32, std::sync::Arc<crate::Chrome>)>,
}

impl Dashboard {
    pub fn open(tx: Sender<Msg>) -> io::Result<Self> {
        // SAFETY: duplicate the inherited socket, taking ownership only of the new fd.
        let fd = unsafe { libc::fcntl(3, libc::F_DUPFD_CLOEXEC, 4) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fcntl just returned this unique, valid descriptor.
        let host = unsafe { File::from_raw_fd(fd) };
        let reader = BufReader::new(host.try_clone()?);
        std::thread::spawn(move || {
            for line in reader.lines().map_while(Result::ok) {
                let Some((kind, text)) = line.split_once('\t') else {
                    continue;
                };
                let text: String = text
                    .chars()
                    .filter(|c| !c.is_control() || *c == '\t' || (kind == "paint" && *c == '\x1b'))
                    .collect();
                let msg = if kind == "log" {
                    Msg::Log(text.replace('\t', "    "))
                } else {
                    Msg::Dashboard(kind.to_string(), text)
                };
                if tx.send(msg).is_err() {
                    return;
                }
            }
            let _ = tx.send(Msg::LogEnd);
        });
        Ok(Self {
            host,
            pane: Pane::Normal,
            title: String::new(),
            status: String::new(),
            panel: Vec::new(),
            hints: String::new(),
            keys: String::new(),
            viewport: None,
            rate: None,
            surface: None,
        })
    }

    pub fn update(&mut self, kind: &str, text: String) {
        match kind {
            "surface" => {
                self.viewport = Some(String::new());
                self.rate = (text == "2").then(|| FrameRate {
                    since: Instant::now(),
                    frames: 0,
                });
            }
            "paint" if self.viewport.is_some() => {
                self.surface =
                    parse_surface(&text).map(|(width, frame)| (width, std::sync::Arc::new(frame)))
            }
            "title" => self.title = text,
            "status" => self.status = text,
            "hints" => self.hints = text,
            "keys" => self.keys = text,
            "panel" => {
                self.panel = text.split_terminator('\t').map(String::from).collect();
                self.pane = Pane::Normal;
            }
            _ => {}
        }
    }

    pub fn painted_frame(&mut self) {
        if let Some(rate) = &mut self.rate {
            rate.frames += 1;
        }
    }

    // Version 2 lets the host use the spacer above the footer for instruments.
    pub fn surface_rows(&self, pane: usize) -> usize {
        pane + usize::from(self.rate.is_some() && pane > 0)
    }

    pub fn viewport(
        &mut self,
        cols: u32,
        rows: usize,
        scroll: usize,
        screen: (u32, u32),
        note: &str,
    ) -> io::Result<()> {
        if let Some(fps) = self.rate.as_mut().and_then(|r| r.sample(Instant::now())) {
            writeln!(self.host, "fps\t{fps}")?;
        }
        if let Some(last) = &mut self.viewport {
            let note = note.replace(['\n', '\r', '\t'], " ");
            let line = format!(
                "viewport\t{cols}\t{rows}\t{scroll}\t{}x{}\t{note}\t{}",
                screen.0,
                screen.1,
                if self.rate.is_some() { 2 } else { 1 }
            );
            if line != *last {
                writeln!(self.host, "{line}")?;
                *last = line;
            }
        }
        Ok(())
    }

    pub fn key(&mut self, key: char) -> io::Result<()> {
        writeln!(self.host, "{key}")
    }
}

// The host may supply colors, never cursor moves, OSC, images or other commands.
fn parse_surface(text: &str) -> Option<(u32, crate::Chrome)> {
    for escape in text.split('\x1b').skip(1) {
        let (params, _) = escape.strip_prefix('[')?.split_once('m')?;
        if params.len() > 64 || !params.bytes().all(|c| c.is_ascii_digit() || c == b';') {
            return None;
        }
    }
    let mut fields = text.split('\t');
    let cols = fields.next()?.parse().ok()?;
    let reset = |s: &str| format!("{s}\x1b[0m");
    Some((
        cols,
        crate::Chrome {
            header: reset(fields.next()?),
            rule: reset(fields.next()?),
            footer: reset(fields.next()?),
            log: fields.map(reset).collect(),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{LOG_CHROME_ROWS, Layout};

    #[test]
    fn rate_uses_the_actual_interval_and_resets_when_idle() {
        let now = Instant::now();
        let mut rate = FrameRate {
            since: now,
            frames: 45,
        };
        assert_eq!(rate.sample(now + Duration::from_millis(700)), None);
        assert_eq!(rate.sample(now + Duration::from_millis(1500)), Some(30));
        assert_eq!(rate.sample(now + Duration::from_millis(2500)), Some(0));
    }

    #[test]
    fn surface_allows_style_but_rejects_terminal_commands() {
        let (_, frame) = parse_surface("80\t\x1b[38;2;0;255;51mTitle\tTabs\tKeys\tRow").unwrap();
        assert_eq!(frame.log, ["Row\x1b[0m"]);
        for command in [
            "\x1b[2J",
            "\x1b]52;c;secret",
            "\x1b_Gm",
            "\x1b[1;2Hhello\x1b[0m",
        ] {
            assert!(parse_surface(&format!("80\theader\t{command}\tfooter")).is_none());
        }
    }

    #[test]
    fn log_modes_reserve_space_and_keep_mouse_hits_inside_the_video() {
        let size = Size {
            cols: 120,
            rows: 36,
            width_px: 1200,
            height_px: 720,
        };
        let mut pane = Pane::Normal;
        assert_eq!(pane.rows(size), 9);
        for mode in [Pane::Expanded, Pane::Hidden, Pane::Hidden] {
            pane.toggle(mode);
            let rows = pane.rows(size);
            let reserved = if rows == 0 { 0 } else { rows + LOG_CHROME_ROWS };
            let layout = Layout::new(size, (800, 480), reserved);
            assert_eq!(
                layout.screen_at((600, (size.rows - reserved) * 10), false),
                Some((400, 240))
            );
            assert_eq!(
                layout.screen_at((600, (size.rows - reserved - 1) * 20), false),
                None
            );
        }
        assert_eq!(pane, Pane::Normal);
        assert_eq!(pane.rows(Size { rows: 4, ..size }), 0);
    }
}
