//! Kitty graphics: one full picture, with small updates layered over it in cell-aligned bands.

use std::io::{self, Write};

use flate2::Compression;
use flate2::write::ZlibEncoder;

/// The protocol caps each escape's payload at 4096 base64 bytes.
const CHUNK: usize = 4096;

fn base64(bytes: &[u8]) -> Vec<u8> {
    use base64::prelude::{BASE64_STANDARD, Engine as _};
    BASE64_STANDARD.encode(bytes).into_bytes()
}

/// Where a frame sits: its top-left cell and the box of cells the terminal scales it into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    pub col: u32,
    pub row: u32,
    pub cols: u32,
    pub rows: u32,
}

/// Reference encoding without reusing compression state.
#[cfg(test)]
fn deflate(rgb: &[u8]) -> io::Result<Vec<u8>> {
    let mut z = ZlibEncoder::new(Vec::with_capacity(rgb.len() / 8), Compression::fast());
    z.write_all(rgb)?;
    z.finish()
}

// One base image and at most one replacement per band, even after hours of updates.
const BANDS: usize = 9;

#[derive(Default)]
pub struct Canvas {
    compressor: Option<ZlibEncoder<Vec<u8>>>,
    last_id: u32,
    shown: Option<u32>,
    patches: [Option<u32>; BANDS],
    #[cfg(target_os = "linux")]
    pending: Option<tempfile::TempPath>,
}

impl Canvas {
    /// A local terminal that supports t=s unlinks the object after reading it. Probe
    /// with an undisplayed pixel, not a real frame. No reply bytes enter the key parser.
    pub fn probe(&mut self, out: &mut impl Write) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        if let Some(name) = self.share(&[0; 3]) {
            write!(
                out,
                "\x1b_Ga=t,t=s,f=24,s=1,v=1,i=4294967295,q=2;{name}\x1b\\\x1b_Ga=d,d=I,i=4294967295,q=2\x1b\\"
            )?;
            out.flush()?;
        }
        #[cfg(not(target_os = "linux"))]
        let _ = out;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn shared_ready(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|p| matches!(p.try_exists(), Ok(false)))
    }

    #[cfg(target_os = "linux")]
    fn share(&mut self, data: &[u8]) -> Option<String> {
        // Linux POSIX shm names map to /dev/shm. A private file avoids mmap/SIGBUS
        // when the filesystem fills. Keep one cleanup guard if the terminal goes away.
        let mut file = tempfile::Builder::new()
            .prefix("opendhu-")
            .tempfile_in("/dev/shm")
            .ok()?;
        file.write_all(data).ok()?;
        let path = file.into_temp_path();
        let name = format!("/{}", path.file_name()?.to_str()?);
        self.pending = Some(path);
        Some(String::from_utf8(base64(name.as_bytes())).expect("base64 is ASCII"))
    }

    /// Compare with the last picture sent, not intermediate frames skipped by the pacer.
    pub fn update(
        &mut self,
        out: &mut Vec<u8>,
        rgb: &[u8],
        previous: Option<&[u8]>,
        size: (u32, u32),
        at: Placement,
    ) -> io::Result<()> {
        let (width, height) = size;
        let Some(old) = previous else {
            return self.draw(out, rgb, size, at);
        };
        if height < at.rows {
            return if rgb == old {
                Ok(())
            } else {
                self.draw(out, rgb, size, at)
            };
        }
        let count = BANDS.min(at.rows as usize);
        // A band must cover whole terminal cells. Round each shared edge once
        // so even a scaled frame with an odd row count has no gaps or overlaps.
        let boundary = |i: usize| {
            let row = i as u32 * at.rows / count as u32;
            let y = (row * height + at.rows / 2) / at.rows;
            (row, y, y as usize * width as usize * 3)
        };
        let mut dirty = 0u16;
        for i in 0..count {
            let range = boundary(i).2..boundary(i + 1).2;
            if rgb[range.clone()] != old[range] {
                dirty |= 1 << i;
                // Large changes compress better as one image, with fewer placements.
                if dirty.count_ones() as usize * 2 >= count {
                    return self.draw(out, rgb, size, at);
                }
            }
        }
        if dirty == 0 {
            return Ok(());
        }
        // Only one shared object may be outstanding. Prefer one upload over
        // falling back to inline compression for every additional band.
        #[cfg(target_os = "linux")]
        if dirty.count_ones() > 1 && self.shared_ready() {
            return self.draw(out, rgb, size, at);
        }
        out.write_all(b"\x1b[?2026h")?;
        for i in 0..count {
            if dirty & (1 << i) == 0 {
                continue;
            }
            let (row, y, start) = boundary(i);
            let (next, bottom, end) = boundary(i + 1);
            let band = Placement {
                row: at.row + row,
                rows: next - row,
                ..at
            };
            let id = self.put(out, &rgb[start..end], (width, bottom - y), band, true)?;
            if let Some(old) = self.patches[i].replace(id) {
                delete(out, old)?;
            }
        }
        out.write_all(b"\x1b[?2026l")
    }

    fn draw(
        &mut self,
        out: &mut impl Write,
        rgb: &[u8],
        size: (u32, u32),
        at: Placement,
    ) -> io::Result<()> {
        out.write_all(b"\x1b[?2026h")?;
        let id = self.put(out, rgb, size, at, false)?;
        for patch in &mut self.patches {
            if let Some(old) = patch.take() {
                delete(out, old)?;
            }
        }
        if let Some(old) = self.shown.replace(id) {
            delete(out, old)?;
        }
        out.write_all(b"\x1b[?2026l")
    }

    fn put(
        &mut self,
        out: &mut impl Write,
        rgb: &[u8],
        (width, height): (u32, u32),
        at: Placement,
        patch: bool,
    ) -> io::Result<u32> {
        self.last_id = self.last_id % (u32::MAX - 1) + 1;
        let id = self.last_id;
        write!(out, "\x1b[{};{}H", at.row + 1, at.col + 1)?;
        let layer = if patch { "z=1," } else { "" };
        #[cfg(target_os = "linux")]
        if self.shared_ready()
            && let Some(name) = self.share(rgb)
        {
            write!(
                out,
                "\x1b_Ga=T,f=24,t=s,s={width},v={height},i={id},c={},r={},{layer}C=1,q=2;{name}\x1b\\",
                at.cols, at.rows
            )?;
            return Ok(id);
        }
        // Reset between images: reuse the deflater's tables, never its dictionary.
        let compressor = self
            .compressor
            .get_or_insert_with(|| ZlibEncoder::new(Vec::new(), Compression::fast()));
        compressor.write_all(rgb)?;
        let data = base64(&compressor.reset(Vec::new())?);
        let mut chunks = data.chunks(CHUNK).peekable();
        let mut first = true;
        while let Some(chunk) = chunks.next() {
            let more = u8::from(chunks.peek().is_some());
            if first {
                write!(
                    out,
                    "\x1b_Ga=T,f=24,o=z,s={width},v={height},i={id},c={},r={},{layer}C=1,q=2,m={more};",
                    at.cols, at.rows
                )?;
                first = false;
            } else {
                write!(out, "\x1b_Gm={more};")?;
            }
            out.write_all(chunk)?;
            out.write_all(b"\x1b\\")?;
        }
        Ok(id)
    }
}

fn delete(out: &mut impl Write, id: u32) -> io::Result<()> {
    write!(out, "\x1b_Ga=d,d=I,i={id},q=2\x1b\\")
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: Placement = Placement {
        col: 1,
        row: 2,
        cols: 4,
        rows: 9,
    };

    #[test]
    fn sparse_changes_replace_only_their_band_then_motion_retires_all_patches() {
        let mut canvas = Canvas::default();
        let mut out = Vec::new();
        let base = [0; 108];
        let mut next = base;
        let size = (2, 18);
        canvas.update(&mut out, &base, None, size, AT).unwrap();
        out.clear();
        canvas
            .update(&mut out, &base, Some(&base), size, AT)
            .unwrap();
        assert!(out.is_empty());
        next[12] = 1;
        next[107] = 2;
        canvas
            .update(&mut out, &next, Some(&base), size, AT)
            .unwrap();
        let text = std::str::from_utf8(&out).unwrap();
        assert_eq!(text.matches("a=T").count(), 2);
        assert!(text.contains("\x1b[4;2H") && text.contains("\x1b[11;2H"));
        assert!(text.contains("s=2,v=2,i=2,c=4,r=1,z=1"));
        assert!(!text.contains("a=d"));
        out.clear();
        let mut back = next;
        back[12] = 0;
        canvas
            .update(&mut out, &back, Some(&next), size, AT)
            .unwrap();
        let text = std::str::from_utf8(&out).unwrap();
        assert!(text.contains("a=d,d=I,i=2,"));
        assert!(!text.contains("a=d,d=I,i=3,"));
        out.clear();
        canvas
            .update(&mut out, &[7; 108], Some(&back), size, AT)
            .unwrap();
        let text = std::str::from_utf8(&out).unwrap();
        assert_eq!(text.matches("a=T").count(), 1);
        assert!(text.contains("s=2,v=18,i=5"));
        for id in [1, 3, 4] {
            assert!(text.contains(&format!("a=d,d=I,i={id},")));
        }
    }

    #[test]
    fn scaled_bands_transmit_the_complete_rounded_pixel_range() {
        let mut canvas = Canvas::default();
        let mut out = Vec::new();
        let base = [0; 60];
        let mut next = base;
        next[59] = 1;
        canvas.update(&mut out, &base, None, (1, 20), AT).unwrap();
        out.clear();
        canvas
            .update(&mut out, &next, Some(&base), (1, 20), AT)
            .unwrap();
        let text = std::str::from_utf8(&out).unwrap();
        let expected = base64(&deflate(&next[54..]).unwrap());
        assert!(text.contains(std::str::from_utf8(&expected).unwrap()));
        out.clear();
        // A reset must redraw even an identical picture.
        canvas.update(&mut out, &next, None, (1, 20), AT).unwrap();
        assert!(std::str::from_utf8(&out).unwrap().contains("s=1,v=20,"));
    }

    #[test]
    fn base64_matches_the_rfc_vectors() {
        for (plain, coded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(plain.as_bytes()), coded.as_bytes());
        }
    }

    #[test]
    fn a_large_frame_is_split_into_chunks_with_a_continuation_flag() {
        // Noise does not compress, so the payload stays several chunks long.
        let mut seed = 12345u32;
        let rgb: Vec<u8> = (0..10_000)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed >> 24) as u8
            })
            .collect();
        let mut out = Vec::new();
        let at = Placement {
            col: 2,
            row: 3,
            cols: 7,
            rows: 4,
        };
        Canvas::default()
            .draw(&mut out, &rgb, (40, 40), at)
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("\x1b[4;3H"));
        assert!(text.contains("a=T,f=24,o=z,s=40,v=40,i=1,c=7,r=4,C=1,q=2,m=1;"));
        assert!(text.contains("\x1b_Gm=1;"));
        assert_eq!(text.matches("\x1b_Gm=0;").count(), 1);
        assert!(text.ends_with("\x1b[?2026l"));
        let payload: usize = text
            .split("\x1b_G")
            .skip(1)
            .map(|c| {
                c.split_once(';')
                    .unwrap()
                    .1
                    .split_once("\x1b\\")
                    .unwrap()
                    .0
                    .len()
            })
            .sum();
        assert_eq!(payload, base64(&deflate(&rgb).unwrap()).len());
    }

    #[test]
    fn a_small_frame_is_one_final_chunk() {
        let mut out = Vec::new();
        Canvas::default()
            .draw(
                &mut out,
                &[1, 2, 3],
                (1, 1),
                Placement {
                    col: 0,
                    row: 0,
                    cols: 1,
                    rows: 1,
                },
            )
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        let payload = String::from_utf8(base64(&deflate(&[1, 2, 3]).unwrap())).unwrap();
        assert!(text.contains(&format!("m=0;{payload}\x1b\\")));
        assert!(!text.contains("m=1"));
    }

    #[test]
    fn each_frame_is_a_new_image_and_the_previous_one_is_deleted_after_it() {
        let at = Placement {
            col: 0,
            row: 0,
            cols: 1,
            rows: 1,
        };
        let (mut canvas, mut out) = (Canvas::default(), Vec::new());
        canvas.draw(&mut out, &[1, 2, 3], (1, 1), at).unwrap();
        assert!(!String::from_utf8_lossy(&out).contains("a=d"));
        out.clear();
        canvas.draw(&mut out, &[1, 2, 3], (1, 1), at).unwrap();
        let text = String::from_utf8(out).unwrap();
        let (put, delete) = (
            text.find("i=2,").unwrap(),
            text.find("a=d,d=I,i=1,").unwrap(),
        );
        assert!(put < delete);
    }

    #[test]
    fn a_flat_picture_shrinks_a_lot() {
        let flat = vec![30u8; 960 * 576 * 3];
        assert!(deflate(&flat).unwrap().len() < flat.len() / 50);
    }
}
