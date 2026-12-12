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

/// The contents of every QR code found in the area. Composites transparent pixels onto white so
/// transparent PNG QR codes decode, and retries with a white quiet zone and inverted luma for
/// tightly cropped or dark-mode QR codes.
pub fn qr_codes(area: &RgbaImage) -> Vec<String> {
    let (width, height) = area.dimensions();
    if width == 0 || height == 0 {
        return Vec::new();
    }
    let luma = |x: usize, y: usize| -> u8 {
        let [red, green, blue, alpha] = area.get_pixel(x as u32, y as u32).0;
        let composite = |channel: u8| -> u32 {
            let a = u32::from(alpha);
            (u32::from(channel) * a + 255 * (255 - a) + 127) / 255
        };
        let (r, g, b) = (composite(red), composite(green), composite(blue));
        ((r * 299 + g * 587 + b * 114) / 1000) as u8
    };
    let decode_greyscale = |w: usize, h: usize, pixel: &dyn Fn(usize, usize) -> u8| -> Vec<String> {
        let mut prepared = rqrr::PreparedImage::prepare_from_greyscale(w, h, pixel);
        prepared
            .detect_grids()
            .into_iter()
            .filter_map(|grid| grid.decode().ok().map(|(_, content)| content))
            .filter(|content| !content.is_empty())
            .collect()
    };

    let found = decode_greyscale(width as usize, height as usize, &luma);
    if !found.is_empty() {
        return found;
    }

    // Retry with a small white quiet-zone border (helps tightly cropped QR codes).
    let pad = 16usize;
    let (pw, ph) = (width as usize + pad * 2, height as usize + pad * 2);
    let found = decode_greyscale(pw, ph, &|x, y| {
        if x < pad || y < pad || x >= pad + width as usize || y >= pad + height as usize {
            255
        } else {
            luma(x - pad, y - pad)
        }
    });
    if !found.is_empty() {
        return found;
    }

    // Retry inverted for light-on-dark (dark-mode) QR codes.
    decode_greyscale(pw, ph, &|x, y| {
        if x < pad || y < pad || x >= pad + width as usize || y >= pad + height as usize {
            255
        } else {
            255 - luma(x - pad, y - pad)
        }
    })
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

    /// Draws a QR code with 4 px modules and a 4-module white margin, as a QR code on screen.
    fn draw_qr(rows: &[&str]) -> RgbaImage {
        const MODULE: u32 = 4;
        const MARGIN: u32 = 4 * MODULE;
        let side = rows.len() as u32 * MODULE + 2 * MARGIN;
        let mut qr = RgbaImage::from_pixel(side, side, image::Rgba([255, 255, 255, 255]));
        for (row, line) in rows.iter().enumerate() {
            for (column, module) in line.chars().enumerate() {
                if module != '#' {
                    continue;
                }
                let (left, top) = (
                    MARGIN + column as u32 * MODULE,
                    MARGIN + row as u32 * MODULE,
                );
                for y in top..top + MODULE {
                    for x in left..left + MODULE {
                        qr.put_pixel(x, y, image::Rgba([0, 0, 0, 255]));
                    }
                }
            }
        }
        qr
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
    fn a_blank_area_has_no_qr_codes() {
        let blank = RgbaImage::from_pixel(64, 64, image::Rgba([255, 255, 255, 255]));
        assert!(qr_codes(&blank).is_empty());
    }
}
