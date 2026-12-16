//! Single-flight encoding: while this worker is busy the UI keeps only the newest frame.
use std::sync::{Arc, mpsc};

use crate::{
    Msg,
    kitty::{Canvas, Placement},
    video::Frame,
};

pub struct Job {
    pub frame: Arc<Frame>,
    pub at: Placement,
    /// A resize or session change cleared the terminal, including any pending update.
    pub reset: bool,
}

pub fn run(mut canvas: Canvas, jobs: mpsc::Receiver<Job>, tx: mpsc::Sender<Msg>) {
    let mut previous: Option<Arc<Frame>> = None;
    for Job { frame, at, reset } in jobs {
        let mut bytes = Vec::new();
        let old = previous.as_ref().filter(|f| !reset && f.size == frame.size);
        let result = canvas.update(
            &mut bytes,
            &frame.rgb,
            old.map(|f| f.rgb.as_slice()),
            frame.size,
            at,
        );
        previous = Some(frame);
        if tx.send(Msg::Encoded(result.map(|()| bytes))).is_err() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_frames_are_skipped_until_the_terminal_is_cleared() {
        let (jobs, work) = mpsc::channel();
        let (tx, results) = mpsc::channel();
        let frame = Arc::new(Frame {
            size: (2, 18),
            rgb: vec![1; 108],
        });
        let at = Placement {
            col: 0,
            row: 1,
            cols: 2,
            rows: 9,
        };
        for reset in [true, false, true] {
            jobs.send(Job {
                frame: frame.clone(),
                at,
                reset,
            })
            .unwrap();
        }
        drop(jobs);
        run(Canvas::default(), work, tx);
        let updates: Vec<_> = results
            .into_iter()
            .map(|msg| {
                let Msg::Encoded(Ok(bytes)) = msg else {
                    panic!("expected an encoded update")
                };
                !bytes.is_empty()
            })
            .collect();
        assert_eq!(updates, [true, false, true]);
    }
}
