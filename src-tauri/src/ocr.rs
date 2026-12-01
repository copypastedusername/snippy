//! Text recognition with the OCR engine built into Windows (`Windows.Media.Ocr`).
//!
//! Windows 10 and 11 ship this engine; it recognises the languages whose OCR component Windows
//! installed with the user's display languages, and downloads nothing. Snipping Tool ships its own
//! private OCR engine instead; Snippy uses only the public Windows API.

use image::RgbaImage;
use serde::Serialize;
use windows::core::HSTRING;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

#[derive(Debug, Clone, Serialize)]
pub struct OcrLanguage {
    pub tag: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct OcrWord {
    pub text: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct OcrLine {
    pub text: String,
    pub words: Vec<OcrWord>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OcrText {
    /// Language tag of the engine that read the image.
    pub language: String,
    /// Clockwise angle of the text in degrees, when Windows detected one.
    pub angle: Option<f64>,
    pub lines: Vec<OcrLine>,
}

/// WinRT needs the calling thread in an apartment; workers start without one. Joining the
/// multithreaded apartment is idempotent, and a thread already in another apartment is fine too.
fn ensure_winrt() {
    // SAFETY: RoInitialize has no preconditions; its "already initialised" results are harmless.
    let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
}

fn error(context: &str, error: windows::core::Error) -> String {
    format!("{context}: {}", error.message())
}

/// Languages Windows can read on this PC, in the order Windows lists them.
pub fn languages() -> Result<Vec<OcrLanguage>, String> {
    ensure_winrt();
    let available = OcrEngine::AvailableRecognizerLanguages()
        .map_err(|e| error("Windows text recognition is unavailable", e))?;
    let mut languages = Vec::new();
    for language in available {
        languages.push(OcrLanguage {
            tag: language
                .LanguageTag()
                .map(|tag| tag.to_string())
                .unwrap_or_default(),
            name: language
                .DisplayName()
                .map(|name| name.to_string())
                .unwrap_or_default(),
        });
    }
    Ok(languages)
}

fn engine(language: Option<&str>) -> Result<OcrEngine, String> {
    match language.filter(|tag| !tag.is_empty()) {
        Some(tag) => {
            let language = Language::CreateLanguage(&HSTRING::from(tag))
                .map_err(|e| error("Unknown language", e))?;
            OcrEngine::TryCreateFromLanguage(&language)
                .map_err(|_| format!("Windows has no text recognition for {tag} on this PC"))
        }
        None => auto_engine(),
    }
}

/// Picks an engine when the user did not choose a language. Windows' own default is the first
/// display language, which on a Russian PC with an English interface is English, and the English
/// engine turns Cyrillic into Latin look-alikes. Engines for other scripts (Russian, Greek, ...)
/// also read Latin text, so an installed non-English engine covers both.
fn auto_engine() -> Result<OcrEngine, String> {
    let installed: Vec<String> = languages()?
        .into_iter()
        .map(|language| language.tag)
        .collect();
    if let Some(tag) = preferred_auto_language(&installed) {
        if let Ok(engine) = Language::CreateLanguage(&HSTRING::from(tag))
            .and_then(|language| OcrEngine::TryCreateFromLanguage(&language))
        {
            return Ok(engine);
        }
    }
    OcrEngine::TryCreateFromUserProfileLanguages().map_err(|_| {
        "Windows has no text recognition for your display languages. Add a language with its \
         optical character recognition component in Settings > Time & language."
            .to_owned()
    })
}

fn preferred_auto_language(installed: &[String]) -> Option<&str> {
    installed
        .iter()
        .map(String::as_str)
        .find(|tag| !tag.eq_ignore_ascii_case("en") && !tag.to_ascii_lowercase().starts_with("en-"))
}

/// Reads the text in `image`. Coordinates are in the image's pixels. `language` is a BCP-47 tag;
/// `None` picks automatically: with English and a non-Latin language (Russian, Greek, ...) both
/// installed, both engines read the image and each line comes from the one that suits its script.
pub fn recognize(image: &RgbaImage, language: Option<&str>) -> Result<OcrText, String> {
    ensure_winrt();
    if language.filter(|tag| !tag.is_empty()).is_none() {
        let installed: Vec<String> = languages()?
            .into_iter()
            .map(|language| language.tag)
            .collect();
        if let Some((english, other)) = script_pair(&installed) {
            let latin = read(&engine(Some(english))?, image)?;
            let native = read(&engine(Some(other))?, image)?;
            return Ok(merge_by_script(latin, native));
        }
    }
    read(&engine(language)?, image)
}

/// English plus an installed language written in another script, when both exist. The English
/// engine reads Latin text far better than, say, the Russian one, which turns `I` into `l` and
/// `300` into Cyrillic `ЗОО`; the other engine is needed for its own script.
fn script_pair(installed: &[String]) -> Option<(&str, &str)> {
    let english = installed
        .iter()
        .map(String::as_str)
        .find(|tag| is_english(tag))?;
    let other = installed
        .iter()
        .map(String::as_str)
        .find(|tag| !is_english(tag) && writes_non_latin(tag))?;
    Some((english, other))
}

fn is_english(tag: &str) -> bool {
    tag.eq_ignore_ascii_case("en") || tag.to_ascii_lowercase().starts_with("en-")
}

/// Languages whose OCR engine is meant for a script other than Latin.
fn writes_non_latin(tag: &str) -> bool {
    const NON_LATIN: [&str; 16] = [
        "ru", "uk", "be", "bg", "sr", "mk", "kk", "el", "ja", "zh", "ko", "ar", "he", "hi", "th",
        "fa",
    ];
    let primary = tag
        .split('-')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    NON_LATIN.contains(&primary.as_str())
}

/// A letter outside the Latin alphabets (Cyrillic, Greek, CJK, ...).
fn is_non_latin_letter(character: char) -> bool {
    character.is_alphabetic()
        && !matches!(character, 'A'..='Z' | 'a'..='z' | '\u{00C0}'..='\u{024F}')
}

/// Cyrillic and Greek letters that look like Latin ones in capitals (compared in lower case). The
/// Russian engine reads capitals made only of these, such as `MAX COMBO`, as `мах сомво`.
const LOOK_ALIKES: &str = "авекмнорстухαβεζηικμνορτυχ";

/// The other engine's reading wins a line only when that line really is in its script: at least
/// four such letters, most of the line's letters, and some letters Latin does not have. Short or
/// mostly Latin lines keep the English reading, so a Latin caption read as Cyrillic look-alikes
/// (`TIME)` as `тик)`, `MAX COMBO` as `мах сомво`) is not taken.
fn line_is_non_latin(text: &str) -> bool {
    const MIN_LETTERS: usize = 4;
    const MIN_DISTINCT: usize = 2;
    let letters = text
        .chars()
        .filter(|character| character.is_alphabetic())
        .count();
    let foreign: Vec<char> = text
        .chars()
        .filter(|&character| is_non_latin_letter(character))
        .collect();
    let distinct = foreign
        .iter()
        .filter(|character| {
            !character
                .to_lowercase()
                .all(|lower| LOOK_ALIKES.contains(lower))
        })
        .count();
    foreign.len() >= MIN_LETTERS
        && foreign.len() * 5 >= letters * 3
        && distinct >= MIN_DISTINCT
        && distinct * 5 >= foreign.len()
}

type Bounds = (f64, f64, f64, f64);

fn line_box(line: &OcrLine) -> Option<Bounds> {
    line.words.iter().fold(None, |bounds, word| {
        let next = (word.x, word.y, word.x + word.width, word.y + word.height);
        Some(match bounds {
            None => next,
            Some((l, t, r, b)) => (l.min(next.0), t.min(next.1), r.max(next.2), b.max(next.3)),
        })
    })
}

/// Intersection over union of two line boxes.
fn overlap(first: Bounds, second: Bounds) -> f64 {
    let width = (first.2.min(second.2) - first.0.max(second.0)).max(0.0);
    let height = (first.3.min(second.3) - first.1.max(second.1)).max(0.0);
    let shared = width * height;
    let area = |b: Bounds| (b.2 - b.0) * (b.3 - b.1);
    let union = area(first) + area(second) - shared;
    if union <= 0.0 {
        0.0
    } else {
        shared / union
    }
}

/// Lines from the English reading, each replaced by the other engine's reading of the same place
/// when that is in the other script; other-script lines the English engine missed are added.
fn merge_by_script(latin: OcrText, native: OcrText) -> OcrText {
    const SAME_LINE: f64 = 0.3;
    let foreign: Vec<&OcrLine> = native
        .lines
        .iter()
        .filter(|line| line_is_non_latin(&line.text))
        .collect();
    let mut used = vec![false; foreign.len()];
    let mut lines = Vec::new();
    for line in latin.lines {
        let replacement = line_box(&line).and_then(|place| {
            foreign
                .iter()
                .enumerate()
                .filter(|(index, _)| !used[*index])
                .filter_map(|(index, candidate)| {
                    let score = overlap(place, line_box(candidate)?);
                    (score >= SAME_LINE).then_some((index, score))
                })
                .max_by(|a, b| a.1.total_cmp(&b.1))
        });
        match replacement {
            Some((index, _)) => {
                used[index] = true;
                lines.push(foreign[index].clone());
            }
            None => lines.push(line),
        }
    }
    lines.extend(
        foreign
            .iter()
            .zip(&used)
            .filter(|(_, taken)| !**taken)
            .map(|(line, _)| (*line).clone()),
    );
    // Reading order: top to bottom, then left to right.
    let key = |line: &OcrLine| line_box(line).map_or((0.0, 0.0), |b| (b.1, b.0));
    lines.sort_by(|a, b| {
        let (a, b) = (key(a), key(b));
        a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1))
    });
    let language = if lines.iter().any(|line| line_is_non_latin(&line.text)) {
        format!("{}+{}", latin.language, native.language)
    } else {
        latin.language
    };
    OcrText {
        language,
        angle: latin.angle.or(native.angle),
        lines,
    }
}

/// How much larger the second reading is. Windows' engine misses short or stylised words in small
/// text (a "300" in a slanted game font) that it reads once the picture is three times larger.
const ENLARGE: u32 = 3;
/// Above this many pixels after enlarging, the second reading is skipped: it would be slow, and
/// text that large is read well at its own size.
const MAX_ENLARGED_PIXELS: u64 = 24_000_000;

/// Reads `image`, then reads it again enlarged and keeps a line's enlarged reading only where it
/// holds the normal one and more. Lines only the enlarged reading finds are not added: in tests
/// they were mostly noise read into tiny icons and timers.
fn read(engine: &OcrEngine, image: &RgbaImage) -> Result<OcrText, String> {
    let normal = read_once(engine, image)?;
    let limit = OcrEngine::MaxImageDimension().unwrap_or(10_000).max(1);
    if !worth_enlarging(image.width(), image.height(), limit) {
        return Ok(normal);
    }
    let enlarged = image::imageops::resize(
        image,
        image.width() * ENLARGE,
        image.height() * ENLARGE,
        image::imageops::FilterType::CatmullRom,
    );
    let mut large = read_once(engine, &enlarged)?;
    let factor = f64::from(ENLARGE);
    for word in large
        .lines
        .iter_mut()
        .flat_map(|line| line.words.iter_mut())
    {
        word.x /= factor;
        word.y /= factor;
        word.width /= factor;
        word.height /= factor;
    }
    Ok(prefer_fuller_lines(normal, &large))
}

fn worth_enlarging(width: u32, height: u32, limit: u32) -> bool {
    let longest = width.max(height);
    longest.saturating_mul(ENLARGE) <= limit
        && u64::from(width) * u64::from(height) * u64::from(ENLARGE * ENLARGE)
            <= MAX_ENLARGED_PIXELS
}

/// Letters and digits only, lower case: what two readings of a line are compared on.
fn comparable(text: &str) -> String {
    text.chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Each line of `normal`, replaced by the enlarged reading of the same place when that contains
/// the normal reading and adds to it.
fn prefer_fuller_lines(normal: OcrText, large: &OcrText) -> OcrText {
    const SAME_LINE: f64 = 0.3;
    let lines = normal
        .lines
        .into_iter()
        .map(|line| {
            let (Some(place), wanted) = (line_box(&line), comparable(&line.text)) else {
                return line;
            };
            large
                .lines
                .iter()
                .filter(|candidate| {
                    let text = comparable(&candidate.text);
                    text.len() > wanted.len() && text.contains(&wanted)
                })
                .filter_map(|candidate| {
                    let score = overlap(place, line_box(candidate)?);
                    (score >= SAME_LINE).then_some((candidate, score))
                })
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .map_or(line, |(candidate, _)| candidate.clone())
        })
        .collect();
    OcrText { lines, ..normal }
}

fn read_once(engine: &OcrEngine, image: &RgbaImage) -> Result<OcrText, String> {
    let limit = OcrEngine::MaxImageDimension().unwrap_or(10_000).max(1);
    let (image, scale) = fit_within(image, limit);

    let writer = DataWriter::new().map_err(|e| error("Could not prepare the image", e))?;
    writer
        .WriteBytes(image.as_raw())
        .map_err(|e| error("Could not prepare the image", e))?;
    let buffer = writer
        .DetachBuffer()
        .map_err(|e| error("Could not prepare the image", e))?;
    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
        &buffer,
        BitmapPixelFormat::Rgba8,
        image.width() as i32,
        image.height() as i32,
    )
    .map_err(|e| error("Could not prepare the image", e))?;

    let result = engine
        .RecognizeAsync(&bitmap)
        .and_then(|operation| operation.get())
        .map_err(|e| error("Text recognition failed", e))?;

    let mut lines = Vec::new();
    for line in result
        .Lines()
        .map_err(|e| error("Text recognition failed", e))?
    {
        let mut words = Vec::new();
        for word in line
            .Words()
            .map_err(|e| error("Text recognition failed", e))?
        {
            let rect = word
                .BoundingRect()
                .map_err(|e| error("Text recognition failed", e))?;
            words.push(OcrWord {
                text: word.Text().map(|text| text.to_string()).unwrap_or_default(),
                x: f64::from(rect.X) / scale,
                y: f64::from(rect.Y) / scale,
                width: f64::from(rect.Width) / scale,
                height: f64::from(rect.Height) / scale,
            });
        }
        lines.push(OcrLine {
            text: line.Text().map(|text| text.to_string()).unwrap_or_default(),
            words,
        });
    }
    Ok(OcrText {
        language: engine
            .RecognizerLanguage()
            .and_then(|language| language.LanguageTag())
            .map(|tag| tag.to_string())
            .unwrap_or_default(),
        angle: result.TextAngle().ok().and_then(|angle| angle.Value().ok()),
        lines,
    })
}

/// Shrinks images larger than the engine accepts; returns the image and the scale applied.
fn fit_within(image: &RgbaImage, limit: u32) -> (std::borrow::Cow<'_, RgbaImage>, f64) {
    let longest = image.width().max(image.height());
    if longest <= limit {
        return (std::borrow::Cow::Borrowed(image), 1.0);
    }
    let scale = f64::from(limit) / f64::from(longest);
    let width = ((f64::from(image.width()) * scale) as u32).max(1);
    let height = ((f64::from(image.height()) * scale) as u32).max(1);
    let resized =
        image::imageops::resize(image, width, height, image::imageops::FilterType::Triangle);
    (std::borrow::Cow::Owned(resized), scale)
}

#[cfg(test)]
mod tests {
    use super::{
        fit_within, languages, line_is_non_latin, merge_by_script, prefer_fuller_lines,
        preferred_auto_language, recognize, script_pair, worth_enlarging, OcrLine, OcrText,
        OcrWord,
    };

    fn line(text: &str, y: f64) -> OcrLine {
        OcrLine {
            text: text.to_owned(),
            words: vec![OcrWord {
                text: text.to_owned(),
                x: 10.0,
                y,
                width: 200.0,
                height: 20.0,
            }],
        }
    }

    fn reading(language: &str, lines: Vec<OcrLine>) -> OcrText {
        OcrText {
            language: language.to_owned(),
            angle: None,
            lines,
        }
    }

    #[test]
    fn english_and_a_non_latin_language_are_read_together() {
        let tags = |list: &[&str]| list.iter().map(|tag| (*tag).to_owned()).collect::<Vec<_>>();
        assert_eq!(script_pair(&tags(&["en-US", "ru"])), Some(("en-US", "ru")));
        // German reads Latin itself, so it is used alone as before.
        assert_eq!(script_pair(&tags(&["en-US", "de-DE"])), None);
        assert_eq!(script_pair(&tags(&["ru"])), None);
    }

    #[test]
    fn latin_lines_keep_the_english_reading_and_cyrillic_lines_the_russian_one() {
        // What the two engines made of a game's shop caption and a Russian line below it.
        let latin = reading(
            "en-US",
            vec![
                line("UNITS (LIMITED-", 0.0),
                line("TIME)", 30.0),
                line("*Limited-time item: will disappear after a set", 60.0),
                line("npnBeT, 3TO npoBepKa", 90.0),
            ],
        );
        let native = reading(
            "ru",
            vec![
                line("ЗОО UNlTS (LlMlTED-", 0.0),
                line("тик)", 30.0),
                line("*Limited-time item: witt disappear after а set", 60.0),
                line("Привет, это проверка", 90.0),
                line("Только по-русски", 120.0),
            ],
        );
        let merged = merge_by_script(latin, native);
        let texts: Vec<&str> = merged.lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "UNITS (LIMITED-",
                "TIME)",
                "*Limited-time item: will disappear after a set",
                "Привет, это проверка",
                "Только по-русски",
            ]
        );
        assert_eq!(merged.language, "en-US+ru");
    }

    #[test]
    fn an_enlarged_reading_only_adds_to_a_line_it_contains() {
        let normal = reading(
            "en-US",
            vec![line("UNITS (LIMITED-", 0.0), line("TIME)", 30.0)],
        );
        let large = reading(
            "en-US",
            vec![
                line("300 UNITS (LIMITED-", 0.0),
                // A different reading of the same place is not taken.
                line("TIMF", 30.0),
                // Nor a line the normal reading did not have.
                line("0 1211", 60.0),
            ],
        );
        let refined = prefer_fuller_lines(normal, &large);
        let texts: Vec<&str> = refined
            .lines
            .iter()
            .map(|line| line.text.as_str())
            .collect();
        assert_eq!(texts, ["300 UNITS (LIMITED-", "TIME)"]);
    }

    #[test]
    fn only_moderate_images_are_read_enlarged() {
        assert!(worth_enlarging(1495, 679, 10_000));
        assert!(!worth_enlarging(3840, 2160, 10_000));
        assert!(!worth_enlarging(4000, 100, 10_000));
    }

    #[test]
    fn a_few_look_alike_letters_do_not_make_a_line_cyrillic() {
        assert!(!line_is_non_latin("тик)"));
        assert!(!line_is_non_latin("ЗОО UNlTS (LlMlTED-"));
        assert!(!line_is_non_latin("will disappear after а set"));
        assert!(line_is_non_latin("Последний вход: Лиза"));
        assert!(line_is_non_latin("Привет, это проверка распознавания"));
        // Capitals made only of shared shapes are Latin read as Cyrillic.
        assert!(!line_is_non_latin("мах сомво"));
        assert!(!line_is_non_latin("НЕАТ"));
        assert!(!line_is_non_latin("вдск"));
    }

    #[test]
    fn auto_prefers_an_engine_that_also_reads_latin() {
        let tags = |list: &[&str]| list.iter().map(|tag| (*tag).to_owned()).collect::<Vec<_>>();
        assert_eq!(preferred_auto_language(&tags(&["en-US", "ru"])), Some("ru"));
        assert_eq!(preferred_auto_language(&tags(&["en-GB", "en"])), None);
        assert_eq!(
            preferred_auto_language(&tags(&["de-DE", "en-US"])),
            Some("de-DE")
        );
    }
    use image::{Rgba, RgbaImage};

    #[test]
    fn large_images_are_scaled_into_the_engine_limit() {
        let image = RgbaImage::new(400, 100);
        let (fitted, scale) = fit_within(&image, 200);
        assert_eq!(fitted.dimensions(), (200, 50));
        assert!((scale - 0.5).abs() < f64::EPSILON);
        let (same, unit) = fit_within(&image, 1000);
        assert_eq!(same.dimensions(), (400, 100));
        assert!((unit - 1.0).abs() < f64::EPSILON);
    }

    /// Exercises the real Windows engine; skipped where no OCR language is installed.
    #[test]
    fn a_blank_image_has_no_text() {
        if languages().map(|list| list.is_empty()).unwrap_or(true) {
            return;
        }
        let blank = RgbaImage::from_pixel(64, 64, Rgba([255, 255, 255, 255]));
        let text = recognize(&blank, None).unwrap_or_else(|error| panic!("{error}"));
        assert!(text.lines.is_empty());
    }
}
