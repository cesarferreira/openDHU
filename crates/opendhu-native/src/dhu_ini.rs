//! The car screen a DHU `.ini` file describes, for the native head unit.
//!
//! Google's DHU reads its screen from `[general]`: `resolution` (the video size, one of Android
//! Auto's), `marginwidth` and `marginheight` (what the phone leaves blank, for a screen smaller than
//! the video) and `dpi`. The native head unit projects the same screen from the same file. Every
//! other setting is the DHU's own and is ignored here.

use std::path::Path;

use opendhu_core::{Error, Result};

/// A screen as the native head unit declares it to the phone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Screen {
    /// The video preset: `480p`, `720p` or `1080p`.
    pub resolution: &'static str,
    /// `marginwidth` x `marginheight`, in pixels.
    pub margins: (u16, u16),
    /// `dpi`, when the file gives one.
    pub dpi: Option<u16>,
}

/// The video sizes the native head unit offers, as the DHU names them.
const SIZES: [(&str, &str, (u16, u16)); 3] = [
    ("800x480", "480p", (800, 480)),
    ("1280x720", "720p", (1280, 720)),
    ("1920x1080", "1080p", (1920, 1080)),
];

pub fn read(path: &Path) -> Result<Screen> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| Error::InvalidArgs(format!("cannot read {}: {e}", path.display())))?;
    parse(&text).map_err(|e| Error::InvalidArgs(format!("{}: {e}", path.display())))
}

pub fn parse(text: &str) -> std::result::Result<Screen, String> {
    let (mut resolution, mut margin_width, mut margin_height, mut dpi) = (None, 0, 0, None);
    let mut general = false;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if let Some(section) = line.strip_prefix('[') {
            general = section.trim_end_matches(']').trim() == "general";
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if !general {
            continue;
        }
        let value = value.split([';', '#']).next().unwrap_or("").trim();
        let number = |name: &str| {
            value
                .parse::<u16>()
                .map_err(|_| format!("{name} = {value:?} is not a number of pixels"))
        };
        match key.trim() {
            "resolution" => {
                let found = SIZES.iter().find(|(name, _, _)| *name == value);
                resolution = Some(*found.ok_or_else(|| {
                    format!(
                        "resolution = {value} is not one the native head unit offers (800x480, 1280x720 or 1920x1080)"
                    )
                })?);
            }
            "marginwidth" => margin_width = number("marginwidth")?,
            "marginheight" => margin_height = number("marginheight")?,
            "dpi" => {
                dpi = Some(
                    value
                        .parse::<u16>()
                        .ok()
                        .filter(|d| (1..=1000).contains(d))
                        .ok_or_else(|| format!("dpi = {value:?} is not a dpi"))?,
                );
            }
            _ => {}
        }
    }
    let (_, preset, (width, height)) = resolution.unwrap_or(SIZES[0]);
    if margin_width >= width || margin_height >= height {
        return Err(format!(
            "margins {margin_width}x{margin_height} leave nothing of the {width}x{height} video"
        ));
    }
    Ok(Screen {
        resolution: preset,
        margins: (margin_width, margin_height),
        dpi,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MACH_E: &str = "; # Mustang Mach-E DHU Configuration\n;\n; DHU 1080p crop\n\n[general]\ntouch = true\nresolution = 1920x1080\nmarginwidth = 878\nmarginheight = 0\ncropmargins = true\n\ndpi = 185\nrealdpi = 185\nframerate = 30\n; normalizedpi = false\n\n[sensors]\nlocation = true\n";

    #[test]
    fn a_car_ini_gives_its_video_margins_and_dpi() {
        assert_eq!(
            parse(MACH_E).unwrap(),
            Screen {
                resolution: "1080p",
                margins: (878, 0),
                dpi: Some(185),
            }
        );
    }

    #[test]
    fn settings_default_like_the_dhu_and_other_sections_are_ignored() {
        assert_eq!(
            parse("[sensors]\nresolution = 1920x1080\ndpi = 9\n").unwrap(),
            Screen {
                resolution: "480p",
                margins: (0, 0),
                dpi: None,
            }
        );
        assert_eq!(
            parse("[general]\nresolution = 1280x720 ; landscape\nmarginheight=196\n")
                .unwrap()
                .margins,
            (0, 196)
        );
    }

    #[test]
    fn sizes_and_values_the_native_head_unit_cannot_use_are_refused() {
        for (text, says) in [
            ("[general]\nresolution = 2560x1440\n", "2560x1440"),
            (
                "[general]\nresolution = 800x480\nmarginwidth = 800\n",
                "leave nothing",
            ),
            ("[general]\nmarginheight = lots\n", "marginheight"),
            ("[general]\ndpi = 0\n", "dpi"),
        ] {
            let error = parse(text).unwrap_err();
            assert!(error.contains(says), "{text:?}: {error}");
        }
    }
}
