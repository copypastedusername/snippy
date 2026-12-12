//! What the overlay's C and T keys put on the clipboard: the colour of one pixel, or the text and
//! QR codes inside an area. Everything runs on this PC; nothing is uploaded.

use crate::capture::CopiedText;
use image::RgbaImage;

/// The colour of the pixel at `(x, y)` as `#RRGGBB`, with RGB and HSL for the flyout.
pub fn colour_at(image: &RgbaImage, x: u32, y: u32) -> Result<CopiedText, String> {
    let pixel = image
        .get_pixel_checked(x, y)
        .ok_or_else(|| "The pointer is outside the screenshot".to_owned())?;
    let [red, green, blue, _] = pixel.0;
    let hex = format!("#{red:02X}{green:02X}{blue:02X}");
    let (hue, saturation, lightness) = hsl(red, green, blue);
    Ok(CopiedText {
        title: format!("Colour {hex} copied"),
        detail: format!("rgb({red}, {green}, {blue}) · hsl({hue}, {saturation}%, {lightness}%)"),
        swatch: Some(hex.clone()),
        text: hex,
    })
}

/// Hue in degrees, saturation and lightness in percent, rounded as colour pickers show them.
fn hsl(red: u8, green: u8, blue: u8) -> (u32, u32, u32) {
    let [r, g, b] = [red, green, blue].map(|channel| f64::from(channel) / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let lightness = (max + min) / 2.0;
    let delta = max - min;
    if delta == 0.0 {
        return (0, 0, (lightness * 100.0).round() as u32);
    }
    let saturation = delta / (1.0 - (2.0 * lightness - 1.0).abs());
    let hue = if max == r {
        60.0 * ((g - b) / delta).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / delta + 2.0)
    } else {
        60.0 * ((r - g) / delta + 4.0)
    };
    (
        hue.round() as u32 % 360,
        (saturation * 100.0).round() as u32,
        (lightness * 100.0).round() as u32,
    )
}

/// QR codes in the area when there are any (their contents, one per line); otherwise the text
/// Windows' own OCR engine reads there.
pub fn read_area(area: &RgbaImage) -> Result<CopiedText, String> {
    read_qr(area).or_else(|_| read_text(area))
}

/// The QR codes in the area, one per line.
pub fn read_qr(area: &RgbaImage) -> Result<CopiedText, String> {
    let codes = qr_codes(area);
    if codes.is_empty() {
        return Err("No QR code was found in this picture".to_owned());
    }
    let title = if codes.len() == 1 {
        "QR code copied".to_owned()
    } else {
        format!("{} QR codes copied", codes.len())
    };
    let text = codes.join("\n");
    Ok(CopiedText {
        title,
        detail: first_line(&text),
        swatch: None,
        text,
    })
}

/// The text Windows' own OCR engine reads in the area.
pub fn read_text(area: &RgbaImage) -> Result<CopiedText, String> {
    let recognised = crate::ocr::recognize(area, None)?;
    let text = recognised
        .lines
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    if text.trim().is_empty() {
        return Err("No text was found in this picture".to_owned());
    }
    Ok(CopiedText {
        title: "Text copied".to_owned(),
        detail: first_line(&text),
        swatch: None,
        text,
    })
}

/// The contents of every QR code found in the area.
///
/// Uses a fast padded greyscale pass first (covering normal, transparent-dark, and tightly cropped
/// QR codes in one pass), then falls back to inverted dark-mode / white-on-transparent compositing,
/// contrast-stretched / colour-channel extraction for low-contrast or coloured QR codes, and
/// nearest-neighbour upscaling for small 1–2 px/module QR codes.
pub fn qr_codes(area: &RgbaImage) -> Vec<String> {
    const QUIET_PAD: usize = 16;
    const SMALL_UPSCALE_3X_MAX: usize = 500;
    const SMALL_UPSCALE_2X_MAX: usize = 800;

    let (width_u32, height_u32) = area.dimensions();
    let (width, height) = (width_u32 as usize, height_u32 as usize);
    if width == 0 || height == 0 {
        return Vec::new();
    }

    let pixel_count = width.saturating_mul(height);
    let mut luma_white = Vec::with_capacity(pixel_count);
    let mut luma_black = Vec::with_capacity(pixel_count);
    let mut min_luma = 255u8;
    let mut max_luma = 0u8;
    let mut min_ch = [255u8; 3];
    let mut max_ch = [0u8; 3];
    let mut has_transparency = false;

    for pixel in area.pixels() {
        let [red, green, blue, alpha] = pixel.0;
        let (rw, gw, bw, rb, gb, bb) = if alpha == 255 {
            (
                u32::from(red),
                u32::from(green),
                u32::from(blue),
                u32::from(red),
                u32::from(green),
                u32::from(blue),
            )
        } else {
            has_transparency = true;
            let a = u32::from(alpha);
            let inv = 255 - a;
            (
                (u32::from(red) * a + 255 * inv + 127) / 255,
                (u32::from(green) * a + 255 * inv + 127) / 255,
                (u32::from(blue) * a + 255 * inv + 127) / 255,
                (u32::from(red) * a + 127) / 255,
                (u32::from(green) * a + 127) / 255,
                (u32::from(blue) * a + 127) / 255,
            )
        };
        let lw = ((rw * 299 + gw * 587 + bw * 114) / 1000) as u8;
        let lb = ((rb * 299 + gb * 587 + bb * 114) / 1000) as u8;
        luma_white.push(lw);
        luma_black.push(lb);
        min_luma = min_luma.min(lw);
        max_luma = max_luma.max(lw);
        for (i, v) in [rw as u8, gw as u8, bw as u8].into_iter().enumerate() {
            min_ch[i] = min_ch[i].min(v);
            max_ch[i] = max_ch[i].max(v);
        }
    }

    let decode_padded = |plane: &[u8], invert: bool, scale: usize| -> Vec<String> {
        let sw = width * scale;
        let sh = height * scale;
        let pw = sw + QUIET_PAD * 2;
        let ph = sh + QUIET_PAD * 2;
        let mut prepared = rqrr::PreparedImage::prepare_from_greyscale(pw, ph, |x, y| {
            if x < QUIET_PAD || y < QUIET_PAD || x >= QUIET_PAD + sw || y >= QUIET_PAD + sh {
                255
            } else {
                let sx = (x - QUIET_PAD) / scale;
                let sy = (y - QUIET_PAD) / scale;
                let value = plane[sy * width + sx];
                if invert {
                    255 - value
                } else {
                    value
                }
            }
        });
        dedup_preserve_order(
            prepared
                .detect_grids()
                .into_iter()
                .filter_map(|grid| grid.decode().ok().map(|(_, content)| content))
                .filter(|content| !content.is_empty())
                .collect(),
        )
    };

    // Pass 1: normal dark-on-light (also covers transparent-dark and tightly cropped QR codes).
    let found = decode_padded(&luma_white, false, 1);
    if !found.is_empty() {
        return found;
    }

    // Pass 2: inverted light-on-dark (and white-on-transparent via black matte).
    let inverted_source = if has_transparency {
        &luma_black
    } else {
        &luma_white
    };
    let found = decode_padded(inverted_source, true, 1);
    if !found.is_empty() {
        return found;
    }

    // Pass 3: contrast-stretched luma for washed-out / low-contrast QR codes.
    let luma_span = max_luma.saturating_sub(min_luma);
    let stretched = if (12..=210).contains(&luma_span) {
        Some(stretch_plane(&luma_white, min_luma, max_luma))
    } else {
        None
    };
    if let Some(plane) = stretched.as_deref() {
        let found = decode_padded(plane, false, 1);
        if !found.is_empty() {
            return found;
        }
        let found = decode_padded(plane, true, 1);
        if !found.is_empty() {
            return found;
        }
    }

    // Pass 4: single highest-contrast colour channel when colour separation beats luma
    // (for example yellow or cyan QR codes on white, or blue QR codes on dark backgrounds).
    let best_channel = (0..3usize)
        .map(|i| (i, max_ch[i].saturating_sub(min_ch[i])))
        .max_by_key(|&(_, span)| span)
        .filter(|&(_, span)| span >= 24 && span > luma_span.saturating_add(15))
        .map(|(channel, _)| {
            let (plane_w, min_w, max_w) = extract_channel(area, channel, 255);
            let plane_w = stretch_plane(&plane_w, min_w, max_w);
            let plane_b = if has_transparency {
                let (plane_b, min_b, max_b) = extract_channel(area, channel, 0);
                Some(stretch_plane(&plane_b, min_b, max_b))
            } else {
                None
            };
            (plane_w, plane_b)
        });
    if let Some((ref plane_w, ref plane_b)) = best_channel {
        let found = decode_padded(plane_w, false, 1);
        if !found.is_empty() {
            return found;
        }
        let inv_plane = plane_b.as_deref().unwrap_or(plane_w.as_slice());
        let found = decode_padded(inv_plane, true, 1);
        if !found.is_empty() {
            return found;
        }
    }

    // Pass 5: nearest-neighbour upscale for tiny (1–2 px/module) QR codes on small crops.
    let scale = if width <= SMALL_UPSCALE_3X_MAX && height <= SMALL_UPSCALE_3X_MAX {
        3
    } else if width <= SMALL_UPSCALE_2X_MAX && height <= SMALL_UPSCALE_2X_MAX {
        2
    } else {
        1
    };
    if scale > 1 {
        let found = decode_padded(&luma_white, false, scale);
        if !found.is_empty() {
            return found;
        }
        let found = decode_padded(inverted_source, true, scale);
        if !found.is_empty() {
            return found;
        }
        if let Some(plane) = stretched.as_deref() {
            let found = decode_padded(plane, false, scale);
            if !found.is_empty() {
                return found;
            }
            let found = decode_padded(plane, true, scale);
            if !found.is_empty() {
                return found;
            }
        }
        if let Some((ref plane_w, ref plane_b)) = best_channel {
            let found = decode_padded(plane_w, false, scale);
            if !found.is_empty() {
                return found;
            }
            let inv_plane = plane_b.as_deref().unwrap_or(plane_w.as_slice());
            let found = decode_padded(inv_plane, true, scale);
            if !found.is_empty() {
                return found;
            }
        }
    }

    Vec::new()
}

fn stretch_plane(plane: &[u8], min: u8, max: u8) -> Vec<u8> {
    let span = u32::from(max.saturating_sub(min));
    if span == 0 {
        return plane.to_vec();
    }
    plane
        .iter()
        .map(|&v| ((u32::from(v.saturating_sub(min)) * 255 + span / 2) / span) as u8)
        .collect()
}

fn extract_channel(area: &RgbaImage, channel: usize, matte: u8) -> (Vec<u8>, u8, u8) {
    let (width, height) = area.dimensions();
    let mut plane = Vec::with_capacity((width as usize).saturating_mul(height as usize));
    let mut min = 255u8;
    let mut max = 0u8;
    let matte = u32::from(matte);
    for pixel in area.pixels() {
        let value = pixel.0[channel];
        let alpha = pixel.0[3];
        let blended = if alpha == 255 {
            value
        } else {
            let a = u32::from(alpha);
            ((u32::from(value) * a + matte * (255 - a) + 127) / 255) as u8
        };
        min = min.min(blended);
        max = max.max(blended);
        plane.push(blended);
    }
    (plane, min, max)
}

fn dedup_preserve_order(codes: Vec<String>) -> Vec<String> {
    let mut unique = Vec::with_capacity(codes.len());
    for code in codes {
        if !unique.contains(&code) {
            unique.push(code);
        }
    }
    unique
}

/// The first line, shortened for the flyout.
fn first_line(text: &str) -> String {
    const LIMIT: usize = 80;
    let line = text.lines().next().unwrap_or_default().trim();
    let mut shown: String = line.chars().take(LIMIT).collect();
    if line.chars().count() > LIMIT || text.lines().nth(1).is_some() {
        shown.push('…');
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hsl_matches_common_colour_pickers() {
        assert_eq!(hsl(255, 0, 0), (0, 100, 50));
        assert_eq!(hsl(0, 128, 0), (120, 100, 25));
        assert_eq!(hsl(252, 252, 252), (0, 0, 99));
        assert_eq!(hsl(51, 153, 255), (210, 100, 60));
    }

    #[test]
    fn a_pixel_is_copied_as_upper_case_hex() {
        let image = RgbaImage::from_pixel(3, 3, image::Rgba([252, 207, 0, 255]));
        let copied = colour_at(&image, 1, 2).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(copied.text, "#FCCF00");
        assert_eq!(copied.detail, "rgb(252, 207, 0) · hsl(49, 100%, 49%)");
        assert!(colour_at(&image, 3, 0).is_err());
    }

    #[test]
    fn long_or_multi_line_text_is_shortened_for_the_flyout() {
        assert_eq!(first_line("one line"), "one line");
        assert_eq!(first_line("first\nsecond"), "first…");
        assert_eq!(first_line(&"x".repeat(90)).chars().count(), 81);
    }

    /// The QR code of the repository address, one string per row of modules (`#` is dark).
    const REPOSITORY_QR: [&str; 33] = [
        "#######.#.#.###.##.##..#..#######",
        "#.....#.####.#....#..####.#.....#",
        "#.###.#..##......#..###.#.#.###.#",
        "#.###.#.#####.###..####.#.#.###.#",
        "#.###.#...#...#..#..#..#..#.###.#",
        "#.....#..#..###....####.#.#.....#",
        "#######.#.#.#.#.#.#.#.#.#.#######",
        "........##.##....#..#..#.........",
        "#.##.###.##...#.####.####.#..#.##",
        ".#..#....#.#..#.#..###.#..##.##.#",
        "..#..###......#.##.....#..####.##",
        "##.#...#..#..##...#.......##.#.##",
        ".#..#.###..##..#..#..#.#.#..##...",
        "##...#.#..##....#.#..##.#..#..##.",
        "##.#.##.##.....##....#....##..#..",
        "#.#.#....###..#.#..###..###.###..",
        "#.....##..######..######.##.###..",
        "##.#.#..#.##.###.##.#######.##..#",
        "#.#.#.#..##.##.#.#..#.#.#####.##.",
        "##.#.#.##..##.#.#..#.#.##...#..##",
        "##.#..##...#.#....#.#...#....##..",
        "#.#.##.##.###..#..#..#.#..##..#.#",
        "..#.#.##..###.#.##...#.#.###...##",
        ".#####.###.#.#..#..#......####.#.",
        "#.##.###.#.#.#####....#.#####..##",
        "........#.#.#..###.##...#...##...",
        "#######.###.#.#....##.###.#.#....",
        "#.....#.#.#.#.......#####...#####",
        "#.###.#..#....#..#.##..######.#.#",
        "#.###.#.#..##.#...####.#...#.####",
        "#.###.#.##...#....##..#...##.##..",
        "#.....#....##.######..#.#..##...#",
        "#######.#..###.#.##..#.#....#.#..",
    ];

    /// Draws a QR code with configurable module size, margin, foreground and background colours.
    fn draw_qr_styled(
        rows: &[&str],
        module_px: u32,
        margin_px: u32,
        fg: [u8; 4],
        bg: [u8; 4],
    ) -> RgbaImage {
        let side = rows.len() as u32 * module_px + 2 * margin_px;
        let mut qr = RgbaImage::from_pixel(side, side, image::Rgba(bg));
        for (row, line) in rows.iter().enumerate() {
            for (column, module) in line.chars().enumerate() {
                if module != '#' {
                    continue;
                }
                let (left, top) = (
                    margin_px + column as u32 * module_px,
                    margin_px + row as u32 * module_px,
                );
                for y in top..top + module_px {
                    for x in left..left + module_px {
                        qr.put_pixel(x, y, image::Rgba(fg));
                    }
                }
            }
        }
        qr
    }

    /// Draws a QR code with 4 px modules and a 4-module white margin, as a QR code on screen.
    fn draw_qr(rows: &[&str]) -> RgbaImage {
        draw_qr_styled(rows, 4, 16, [0, 0, 0, 255], [255, 255, 255, 255])
    }

    #[test]
    fn a_qr_code_in_the_area_is_read_before_any_text() {
        let qr = draw_qr(&REPOSITORY_QR);
        // On a larger screenshot-like background, as a snip would see it.
        let mut area = RgbaImage::from_pixel(400, 300, image::Rgba([240, 240, 240, 255]));
        image::imageops::overlay(&mut area, &qr, 60, 40);
        let copied = read_area(&area).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(copied.title, "QR code copied");
        assert_eq!(copied.text, "https://github.com/copypastedusername/snippy");
    }

    #[test]
    fn tightly_cropped_qr_code_decodes() {
        let qr = draw_qr_styled(&REPOSITORY_QR, 4, 0, [0, 0, 0, 255], [255, 255, 255, 255]);
        assert_eq!(
            qr_codes(&qr),
            vec!["https://github.com/copypastedusername/snippy"]
        );
    }

    #[test]
    fn light_on_dark_qr_code_decodes() {
        let qr = draw_qr_styled(&REPOSITORY_QR, 4, 8, [240, 240, 240, 255], [24, 24, 28, 255]);
        assert_eq!(
            qr_codes(&qr),
            vec!["https://github.com/copypastedusername/snippy"]
        );
    }

    #[test]
    fn white_qr_on_transparent_background_decodes() {
        let qr = draw_qr_styled(&REPOSITORY_QR, 4, 4, [255, 255, 255, 255], [0, 0, 0, 0]);
        assert_eq!(
            qr_codes(&qr),
            vec!["https://github.com/copypastedusername/snippy"]
        );
    }

    #[test]
    fn tiny_one_pixel_module_qr_code_decodes() {
        let qr = draw_qr_styled(&REPOSITORY_QR, 1, 2, [0, 0, 0, 255], [255, 255, 255, 255]);
        assert_eq!(
            qr_codes(&qr),
            vec!["https://github.com/copypastedusername/snippy"]
        );
    }

    #[test]
    fn low_contrast_and_coloured_qr_codes_decode() {
        let grey = draw_qr_styled(
            &REPOSITORY_QR,
            4,
            8,
            [115, 115, 115, 255],
            [165, 165, 165, 255],
        );
        assert_eq!(
            qr_codes(&grey),
            vec!["https://github.com/copypastedusername/snippy"]
        );

        let yellow_on_white = draw_qr_styled(
            &REPOSITORY_QR,
            4,
            8,
            [255, 255, 0, 255],
            [255, 255, 255, 255],
        );
        assert_eq!(
            qr_codes(&yellow_on_white),
            vec!["https://github.com/copypastedusername/snippy"]
        );

        let blue_on_dark =
            draw_qr_styled(&REPOSITORY_QR, 4, 8, [0, 0, 255, 255], [20, 20, 20, 255]);
        assert_eq!(
            qr_codes(&blue_on_dark),
            vec!["https://github.com/copypastedusername/snippy"]
        );
    }

    #[test]
    fn dedup_preserves_first_seen_order() {
        assert_eq!(
            dedup_preserve_order(vec![
                "a".to_owned(),
                "b".to_owned(),
                "a".to_owned(),
                "c".to_owned(),
                "b".to_owned(),
            ]),
            vec!["a", "b", "c"]
        );
    }

    #[test]
    fn a_blank_area_has_no_qr_codes() {
        let blank = RgbaImage::from_pixel(64, 64, image::Rgba([255, 255, 255, 255]));
        assert!(qr_codes(&blank).is_empty());
    }
}
