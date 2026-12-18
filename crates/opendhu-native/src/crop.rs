//! Cropping the phone's margins out of its H.264 stream.
//!
//! A car screen that is not one of Android Auto's video sizes is projected the way Google's DHU does
//! it: the head unit asks for the next video size up and declares margins, the phone draws its UI in
//! the middle and leaves the margins black. Rather than teach every decoder (screenshots, the TUI,
//! the desktop window, the browser) to cut the margins away, the head unit rewrites the
//! frame-cropping fields of each sequence parameter set (SPS). Every H.264 decoder honours them, so
//! the decoded picture is the car's screen and nothing else.

/// Pixels cut from each edge of the video: left, right, top, bottom.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Crop {
    pub left: u32,
    pub right: u32,
    pub top: u32,
    pub bottom: u32,
}

impl Crop {
    /// The phone centres its UI, so each margin is split between the two opposite edges. H.264 crops
    /// in steps of two pixels (4:2:0 video), so each total is rounded up to even and the extra pixel,
    /// if any, comes off the right or bottom edge.
    pub fn centred(margin_width: u32, margin_height: u32) -> Self {
        let split = |m: u32| {
            let total = m.next_multiple_of(2);
            let first = (m / 2) & !1;
            (first, total - first)
        };
        let (left, right) = split(margin_width);
        let (top, bottom) = split(margin_height);
        Self {
            left,
            right,
            top,
            bottom,
        }
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The size left of a `width` x `height` picture once cropped.
    pub fn apply(&self, (width, height): (u16, u16)) -> (u16, u16) {
        let cut = |size: u16, a: u32, b: u32| {
            u16::try_from(u32::from(size).saturating_sub(a + b)).unwrap_or(0)
        };
        (
            cut(width, self.left, self.right),
            cut(height, self.top, self.bottom),
        )
    }
}

/// Rewrite every SPS in an Annex-B buffer so its picture is cropped by `crop` more than the phone
/// already crops it. Other NAL units are copied unchanged. An SPS that cannot be parsed is passed
/// on unchanged, with a warning: an uncropped picture is better than none.
pub fn crop_stream(data: &[u8], crop: Crop) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 8);
    let mut rest = data;
    while let Some((start, header)) = next_nal(rest) {
        // Bytes before the first start code (none, in practice) are kept as they are.
        let end = next_nal(&rest[header..]).map_or(rest.len(), |(s, _)| header + s);
        let nal = &rest[start..end];
        let body = &rest[header..end];
        if body.first().is_some_and(|b| b & 0x1f == 7) {
            out.extend_from_slice(&rest[..header]);
            match crop_sps(body, crop) {
                Some(sps) => out.extend_from_slice(&sps),
                None => {
                    log::warn!("cannot parse the phone's SPS; its margins are left in the picture");
                    out.extend_from_slice(body);
                }
            }
        } else {
            out.extend_from_slice(&rest[..start]);
            out.extend_from_slice(nal);
        }
        rest = &rest[end..];
    }
    out.extend_from_slice(rest);
    out
}

/// The start of the next start code in `data` and the index just after it, where the NAL header is.
fn next_nal(data: &[u8]) -> Option<(usize, usize)> {
    let at = data.windows(3).position(|w| w == [0, 0, 1])?;
    let start = if at > 0 && data[at - 1] == 0 {
        at - 1
    } else {
        at
    };
    Some((start, at + 3))
}

/// One SPS NAL unit (header byte first, no start code) with `crop` added to its frame cropping.
fn crop_sps(nal: &[u8], crop: Crop) -> Option<Vec<u8>> {
    rewrite_cropping(nal, |old, (unit_x, unit_y)| {
        [
            old[0] + crop.left / unit_x,
            old[1] + crop.right.div_ceil(unit_x),
            old[2] + crop.top / unit_y,
            old[3] + crop.bottom.div_ceil(unit_y),
        ]
    })
    .map(|(sps, _)| sps)
}

/// Rewrite the SPS so a decoder that ignores the left and top crop offsets (Chrome's WebCodecs on
/// macOS) still gets the whole picture: those offsets become zero and the picture grows by them.
/// Returns the SPS and the (left, top) pixels the viewer must skip when drawing.
pub fn keep_origin_sps(nal: &[u8]) -> Option<(Vec<u8>, (u32, u32))> {
    rewrite_cropping(nal, |old, _| [0, old[1], 0, old[3]])
}

pub fn keep_origin_stream(data: &[u8]) -> (Vec<u8>, Option<(u32, u32)>) {
    let mut out = Vec::with_capacity(data.len() + 8);
    let mut origin = None;
    let mut rest = data;
    while let Some((start, header)) = next_nal(rest) {
        let end = next_nal(&rest[header..]).map_or(rest.len(), |(s, _)| header + s);
        let body = &rest[header..end];
        if body.first().is_some_and(|b| b & 0x1f == 7) {
            out.extend_from_slice(&rest[..header]);
            match keep_origin_sps(body) {
                Some((sps, o)) => {
                    origin = Some(o);
                    out.extend_from_slice(&sps);
                }
                None => out.extend_from_slice(body),
            }
        } else {
            out.extend_from_slice(&rest[..start]);
            out.extend_from_slice(&rest[start..end]);
        }
        rest = &rest[end..];
    }
    out.extend_from_slice(rest);
    (out, origin)
}

fn rewrite_cropping(
    nal: &[u8],
    new_offsets: impl Fn([u32; 4], (u32, u32)) -> [u32; 4],
) -> Option<(Vec<u8>, (u32, u32))> {
    let (&header, escaped) = nal.split_first()?;
    let rbsp = unescape(escaped);
    let mut r = Reader::new(&rbsp);
    let profile = r.bits(8)?;
    r.bits(16)?; // constraint flags, level
    r.ue()?; // seq_parameter_set_id
    let (mut chroma_format, mut separate_planes) = (1, false);
    if matches!(
        profile,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        chroma_format = r.ue()?;
        if chroma_format == 3 {
            separate_planes = r.bit()?;
        }
        r.ue()?; // bit_depth_luma_minus8
        r.ue()?; // bit_depth_chroma_minus8
        r.bit()?; // qpprime_y_zero_transform_bypass_flag
        if r.bit()? {
            for list in 0..if chroma_format == 3 { 12 } else { 8 } {
                if r.bit()? {
                    skip_scaling_list(&mut r, if list < 6 { 16 } else { 64 })?;
                }
            }
        }
    }
    r.ue()?; // log2_max_frame_num_minus4
    match r.ue()? {
        0 => {
            r.ue()?; // log2_max_pic_order_cnt_lsb_minus4
        }
        1 => {
            r.bit()?; // delta_pic_order_always_zero_flag
            r.se()?; // offset_for_non_ref_pic
            r.se()?; // offset_for_top_to_bottom_field
            for _ in 0..r.ue()? {
                r.se()?; // offset_for_ref_frame
            }
        }
        _ => {}
    }
    r.ue()?; // max_num_ref_frames
    r.bit()?; // gaps_in_frame_num_value_allowed_flag
    r.ue()?; // pic_width_in_mbs_minus1
    r.ue()?; // pic_height_in_map_units_minus1
    let frame_mbs_only = r.bit()?;
    if !frame_mbs_only {
        r.bit()?; // mb_adaptive_frame_field_flag
    }
    r.bit()?; // direct_8x8_inference_flag
    let cropping_at = r.pos;
    let old = if r.bit()? {
        [r.ue()?, r.ue()?, r.ue()?, r.ue()?]
    } else {
        [0; 4]
    };
    let after_cropping = r.pos;

    // Offsets are in crop units: chroma samples horizontally, and also fields when interlaced.
    let chroma_array = if separate_planes { 0 } else { chroma_format };
    let (unit_x, unit_y) = match chroma_array {
        0 => (1, 2 - u32::from(frame_mbs_only)),
        1 => (2, 2 * (2 - u32::from(frame_mbs_only))),
        2 => (2, 2 - u32::from(frame_mbs_only)),
        _ => (1, 2 - u32::from(frame_mbs_only)),
    };
    let new = new_offsets(old, (unit_x, unit_y));
    let origin = (old[0] * unit_x, old[2] * unit_y);

    // The rest of the SPS (the VUI) is copied bit for bit, up to the RBSP stop bit.
    let stop = rbsp_stop_bit(&rbsp)?;
    if stop < after_cropping {
        return None;
    }
    let mut w = Writer::default();
    w.copy(&rbsp, 0, cropping_at);
    w.bit(true);
    for offset in new {
        w.ue(offset);
    }
    w.copy(&rbsp, after_cropping, stop);
    w.bit(true);
    let mut out = vec![header];
    out.extend(escape(&w.finish()));
    Some((out, origin))
}

fn skip_scaling_list(r: &mut Reader, size: usize) -> Option<()> {
    let (mut last, mut next) = (8i64, 8i64);
    for _ in 0..size {
        if next != 0 {
            next = (last + r.se()? + 256) % 256;
        }
        if next != 0 {
            last = next;
        }
    }
    Some(())
}

/// The index of the RBSP stop bit: the last bit set in the payload.
fn rbsp_stop_bit(rbsp: &[u8]) -> Option<usize> {
    let (index, &byte) = rbsp.iter().enumerate().rev().find(|(_, b)| **b != 0)?;
    Some(index * 8 + 7 - byte.trailing_zeros() as usize)
}

/// Remove emulation-prevention bytes (`00 00 03` becomes `00 00`).
fn unescape(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut zeros = 0;
    for &b in data {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

/// Insert emulation-prevention bytes so no start code appears inside the NAL unit.
fn escape(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 4);
    let mut zeros = 0;
    for &b in data {
        if zeros >= 2 && b <= 3 {
            out.push(3);
            zeros = 0;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn bit(&mut self) -> Option<bool> {
        let byte = self.data.get(self.pos / 8)?;
        let bit = byte >> (7 - self.pos % 8) & 1 == 1;
        self.pos += 1;
        Some(bit)
    }

    fn bits(&mut self, n: u32) -> Option<u32> {
        (0..n).try_fold(0, |v, _| Some(v << 1 | u32::from(self.bit()?)))
    }

    /// Unsigned Exp-Golomb.
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while !self.bit()? {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some((1u32 << zeros) - 1 + self.bits(zeros)?)
    }

    /// Signed Exp-Golomb.
    fn se(&mut self) -> Option<i64> {
        let k = i64::from(self.ue()?);
        Some(if k % 2 == 1 { (k + 1) / 2 } else { -k / 2 })
    }
}

#[derive(Default)]
struct Writer {
    out: Vec<u8>,
    len: usize,
}

impl Writer {
    fn bit(&mut self, set: bool) {
        if self.len.is_multiple_of(8) {
            self.out.push(0);
        }
        if set {
            *self.out.last_mut().expect("pushed above") |= 1 << (7 - self.len % 8);
        }
        self.len += 1;
    }

    fn ue(&mut self, value: u32) {
        let v = u64::from(value) + 1;
        let width = 64 - v.leading_zeros();
        for _ in 1..width {
            self.bit(false);
        }
        for n in (0..width).rev() {
            self.bit(v >> n & 1 == 1);
        }
    }

    /// Copy bits `from..to` of `data`.
    fn copy(&mut self, data: &[u8], from: usize, to: usize) {
        for n in from..to {
            self.bit(data[n / 8] >> (7 - n % 8) & 1 == 1);
        }
    }

    fn finish(self) -> Vec<u8> {
        self.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Read back the fields a decoder sizes the picture from.
    fn picture(sps: &[u8]) -> (u32, u32, [u32; 4]) {
        let rbsp = unescape(&sps[1..]);
        let mut r = Reader::new(&rbsp);
        let profile = r.bits(8).unwrap();
        r.bits(16).unwrap();
        r.ue().unwrap();
        if profile == 100 {
            assert_eq!(r.ue().unwrap(), 1);
            r.ue().unwrap();
            r.ue().unwrap();
            r.bit().unwrap();
            assert!(!r.bit().unwrap());
        }
        r.ue().unwrap();
        assert_eq!(r.ue().unwrap(), 0);
        r.ue().unwrap();
        r.ue().unwrap();
        r.bit().unwrap();
        let w = r.ue().unwrap() + 1;
        let h = r.ue().unwrap() + 1;
        assert!(r.bit().unwrap());
        r.bit().unwrap();
        let crop = if r.bit().unwrap() {
            [
                r.ue().unwrap(),
                r.ue().unwrap(),
                r.ue().unwrap(),
                r.ue().unwrap(),
            ]
        } else {
            [0; 4]
        };
        (w * 16, h * 16, crop)
    }

    /// Encode an SPS like a phone's: given profile, size in macroblocks, optional crop and a VUI tail.
    fn sps(profile: u32, mbs: (u32, u32), crop: Option<[u32; 4]>, vui: &[bool]) -> Vec<u8> {
        let mut w = Writer::default();
        for n in (0..8).rev() {
            w.bit(profile >> n & 1 == 1);
        }
        for n in (0..16).rev() {
            w.bit(0x0028u32 >> n & 1 == 1);
        }
        w.ue(0);
        if profile == 100 {
            w.ue(1);
            w.ue(0);
            w.ue(0);
            w.bit(false);
            w.bit(false);
        }
        w.ue(0); // log2_max_frame_num_minus4
        w.ue(0); // pic_order_cnt_type
        w.ue(0);
        w.ue(1); // max_num_ref_frames
        w.bit(false);
        w.ue(mbs.0 - 1);
        w.ue(mbs.1 - 1);
        w.bit(true); // frame_mbs_only
        w.bit(true); // direct_8x8
        match crop {
            Some(c) => {
                w.bit(true);
                c.iter().for_each(|&v| w.ue(v));
            }
            None => w.bit(false),
        }
        vui.iter().for_each(|&b| w.bit(b));
        w.bit(true);
        let mut out = vec![0x67];
        out.extend(escape(&w.finish()));
        out
    }

    #[test]
    fn mach_e_margins_crop_a_1080p_stream_to_its_screen() {
        // 1920x1080 is coded as 120x68 macroblocks (1088 rows) with 8 rows cropped at the bottom.
        let tail = [true, false, true, true, false, false, false, true, true];
        let phone = sps(100, (120, 68), Some([0, 0, 0, 4]), &tail);
        let crop = Crop::centred(878, 0);
        assert_eq!(
            crop,
            Crop {
                left: 438,
                right: 440,
                top: 0,
                bottom: 0
            }
        );
        let out = crop_sps(&phone, crop).unwrap();
        let (w, h, c) = picture(&out);
        assert_eq!((w, h), (1920, 1088));
        assert_eq!(c, [219, 220, 0, 4]);
        assert_eq!(w - 2 * (c[0] + c[1]), 1042);
        assert_eq!(h - 2 * (c[2] + c[3]), 1080);
        assert_eq!(crop.apply((1920, 1080)), (1042, 1080));
        // The VUI after the cropping fields survives unchanged.
        let again = sps(100, (120, 68), Some([219, 220, 0, 4]), &tail);
        assert_eq!(out, again);
    }

    #[test]
    fn an_uncropped_baseline_sps_gains_cropping_and_odd_margins_round_up() {
        let phone = sps(66, (80, 45), None, &[]);
        let crop = Crop::centred(0, 197);
        assert_eq!((crop.top, crop.bottom), (98, 100));
        let (_, _, c) = picture(&crop_sps(&phone, crop).unwrap());
        assert_eq!(c, [0, 0, 49, 50]);
        assert_eq!(crop.apply((1280, 720)), (1280, 522));
    }

    #[test]
    fn only_sps_units_change_in_a_stream() {
        let phone = sps(100, (120, 68), Some([0, 0, 0, 4]), &[true]);
        let pps = [0x68, 0xee, 0x3c, 0x80];
        let idr = [0x65, 0x88, 0x84, 0x00, 0x00, 0x03, 0x01];
        let mut stream = vec![0, 0, 0, 1];
        stream.extend(&phone);
        stream.extend([0, 0, 0, 1]);
        stream.extend(pps);
        stream.extend([0, 0, 1]);
        stream.extend(idr);
        let out = crop_stream(&stream, Crop::centred(878, 0));
        let mut expected = vec![0, 0, 0, 1];
        expected.extend(crop_sps(&phone, Crop::centred(878, 0)).unwrap());
        expected.extend([0, 0, 0, 1]);
        expected.extend(pps);
        expected.extend([0, 0, 1]);
        expected.extend(idr);
        assert_eq!(out, expected);
        assert_eq!(crop_stream(&[1, 2, 3], Crop::centred(2, 2)), [1, 2, 3]);
    }

    #[test]
    fn escaping_round_trips() {
        let raw = [0, 0, 0, 0, 0, 1, 0, 0, 2, 5, 0, 0];
        let escaped = escape(&raw);
        assert!(
            !escaped
                .windows(3)
                .any(|w| w[0] == 0 && w[1] == 0 && w[2] <= 2)
        );
        assert_eq!(unescape(&escaped), raw);
    }

    #[test]
    fn a_truncated_sps_is_not_rewritten() {
        assert_eq!(crop_sps(&[0x67, 0x64], Crop::centred(2, 0)), None);
    }
}
