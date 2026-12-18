//! Optional host channel: a duplex socket on fd 3, separate from the terminal.
use crate::{Msg, term::Size};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::os::fd::FromRawFd;
use std::sync::mpsc::Sender;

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

pub struct Dashboard {
    host: File,
    pub pane: Pane,
    pub title: String,
    pub status: String,
    pub panel: Vec<String>,
    pub hints: String,
    pub keys: String,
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
                    .filter(|c| !c.is_control() || *c == '\t')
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
        })
    }

    pub fn update(&mut self, kind: &str, text: String) {
        match kind {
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

    pub fn key(&mut self, key: char) -> io::Result<()> {
        writeln!(self.host, "{key}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{LOG_CHROME_ROWS, Layout};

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
