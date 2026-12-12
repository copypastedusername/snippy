//! Text recognition with the OCR engine built into Windows (`Windows.Media.Ocr`).
//!
//! Windows 10 and 11 ship this engine; it recognises the languages whose OCR component Windows
//! installed with the user's display languages, and downloads nothing. Snipping Tool ships its own
//! private OCR engine instead; Snippy uses only the public Windows API.

use image::RgbaImage;
use serde::Serialize;
use std::marker::PhantomData;
use windows::core::HSTRING;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};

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

/// Joins the calling thread to WinRT's multithreaded apartment for the duration of the call,
/// releasing it on drop so pooled `spawn_blocking` worker threads are never left poisoned as MTA.
struct WinRtGuard {
    uninitialize: bool,
    _same_thread: PhantomData<*const ()>,
}

impl WinRtGuard {
    fn enter() -> Self {
        // Keep the process-wide MTA alive so WinRT async threadpool callbacks in
        // Windows.Media.Ocr never crash when a worker thread calls `RoUninitialize()`.
        static MTA_ANCHOR: std::sync::OnceLock<()> = std::sync::OnceLock::new();
        MTA_ANCHOR.get_or_init(|| {
            // SAFETY: intentionally held for the process lifetime per Microsoft's MTA guidance.
            let _ = unsafe { windows::Win32::System::Com::CoIncrementMTAUsage() };
        });
        // SAFETY: paired with RoUninitialize on Drop whenever S_OK or S_FALSE is returned.
        let result = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
        Self {
            uninitialize: result
                .map(|()| true)
                .or_else(|e| {
                    if e.code() == RPC_E_CHANGED_MODE {
                        Ok(false)
                    } else {
                        Err(e)
                    }
                })
                .unwrap_or(false),
            _same_thread: PhantomData,
        }
    }
}

impl Drop for WinRtGuard {
    fn drop(&mut self) {
        if self.uninitialize {
            // SAFETY: matches RoInitialize on this thread.
            unsafe { RoUninitialize() };
        }
    }
}

fn error(context: &str, error: windows::core::Error) -> String {
    format!("{context}: {}", error.message())
}

/// Languages Windows can read on this PC, in the order Windows lists them.
pub fn languages() -> Result<Vec<OcrLanguage>, String> {
    let _winrt = WinRtGuard::enter();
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
    if image.width() == 0 || image.height() == 0 {
        return Ok(OcrText {
            language: language.unwrap_or_default().to_owned(),
            angle: None,
            lines: Vec::new(),
        });
    }
    let _winrt = WinRtGuard::enter();
    // Every WinRT object (`OcrEngine`, `PreparedBitmaps`) must live in locals declared after
    // `_winrt` so they drop before `RoUninitialize()` runs (never as temporaries in the tail expr).
    let result = if language.filter(|tag| !tag.is_empty()).is_none() {
        let installed: Vec<String> = languages()?
            .into_iter()
            .map(|language| language.tag)
            .collect();
        if let Some((english, other)) = script_pair(&installed) {
            let prepared = PreparedBitmaps::new(image)?;
            let english_engine = engine(Some(english))?;
            let other_engine = engine(Some(other))?;
            let latin = prepared.read(&english_engine)?;
            let native = prepared.read(&other_engine)?;
            merge_by_script(latin, native)
        } else {
            let prepared = PreparedBitmaps::new(image)?;
            let chosen = engine(language)?;
            prepared.read(&chosen)?
        }
    } else {
        let prepared = PreparedBitmaps::new(image)?;
        let chosen = engine(language)?;
        prepared.read(&chosen)?
    };
    Ok(result)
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

/// Cyrillic and Greek characters: scripts with Latin capital look-alikes.
fn is_look_alike_script(character: char) -> bool {
    matches!(character, '\u{0370}'..='\u{052F}' | '\u{1F00}'..='\u{1FFF}' | '\u{2DE0}'..='\u{2DFF}' | '\u{A640}'..='\u{A69F}')
}

/// The other engine's reading wins a line only when that line really is in its script:
/// - For Cyrillic/Greek (which have Latin capital look-alikes such as `MAX COMBO` -> `мах сомво`),
///   require at least four non-Latin letters, mostly non-Latin, and at least two non-look-alike letters.
/// - For scripts without Latin look-alikes (CJK, Kana, Hangul, Arabic, Hebrew, Thai, Devanagari),
///   even 1-3 character UI labels (e.g. "保存", "閉じる") are accepted.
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
    if foreign.is_empty() || foreign.len() * 5 < letters * 3 {
        return false;
    }
    let has_non_look_alike_script = foreign.iter().any(|&c| !is_look_alike_script(c));
    if has_non_look_alike_script {
        return true;
    }
    let distinct = foreign
        .iter()
        .filter(|character| {
            !character
                .to_lowercase()
                .all(|lower| LOOK_ALIKES.contains(lower))
        })
        .count();
    foreign.len() >= MIN_LETTERS && distinct >= MIN_DISTINCT && distinct * 5 >= foreign.len()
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

/// Fraction of `inner` covered by `outer`.
fn coverage(inner: Bounds, outer: Bounds) -> f64 {
    let width = (inner.2.min(outer.2) - inner.0.max(outer.0)).max(0.0);
    let height = (inner.3.min(outer.3) - inner.1.max(outer.1)).max(0.0);
    let area = (inner.2 - inner.0) * (inner.3 - inner.1);
    if area <= 0.0 {
        0.0
    } else {
        (width * height) / area
    }
}

/// Lines from the English reading, each replaced by the other engine's reading of the same place
/// when that is in the other script; other-script lines the English engine missed are added.
/// Any Latin fragment substantially covered by a foreign line is dropped so split lines never
/// duplicate text.
fn merge_by_script(latin: OcrText, native: OcrText) -> OcrText {
    const SAME_LINE: f64 = 0.3;
    const COVERED: f64 = 0.5;
    let foreign: Vec<(&OcrLine, Option<Bounds>)> = native
        .lines
        .iter()
        .filter(|line| line_is_non_latin(&line.text))
        .map(|line| (line, line_box(line)))
        .collect();
    let mut used = vec![false; foreign.len()];
    let mut lines = Vec::new();
    for line in latin.lines {
        if let Some(place) = line_box(&line) {
            let best = foreign
                .iter()
                .enumerate()
                .filter_map(|(index, (_, bounds))| {
                    let bounds = (*bounds)?;
                    let iou = overlap(place, bounds);
                    let cov = coverage(place, bounds).max(coverage(bounds, place));
                    (iou >= SAME_LINE || cov >= COVERED).then_some((index, iou.max(cov)))
                })
                .max_by(|a, b| a.1.total_cmp(&b.1));
            if let Some((index, _)) = best {
                if !used[index] {
                    used[index] = true;
                    lines.push(foreign[index].0.clone());
                }
                continue;
            }
        }
        lines.push(line);
    }
    lines.extend(
        foreign
            .iter()
            .zip(&used)
            .filter(|(_, taken)| !**taken)
            .map(|((line, _), _)| (*line).clone()),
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

struct PreparedBitmap {
    bitmap: SoftwareBitmap,
    scale_x: f64,
    scale_y: f64,
}

impl Drop for PreparedBitmap {
    fn drop(&mut self) {
        let _ = self.bitmap.Close();
    }
}

/// Normal and optional 3× enlarged `SoftwareBitmap` prepared once and reused across engines
/// (avoiding duplicate CatmullRom resizes and ~100 MB allocations in dual-script mode).
struct PreparedBitmaps {
    normal: PreparedBitmap,
    enlarged: Option<PreparedBitmap>,
}

impl PreparedBitmaps {
    fn new(image: &RgbaImage) -> Result<Self, String> {
        let limit = OcrEngine::MaxImageDimension().unwrap_or(10_000).max(1);
        let normal = prepare_bitmap(image, limit)?;
        let enlarged = if worth_enlarging(image.width(), image.height(), limit) {
            let resized = image::imageops::resize(
                image,
                image.width() * ENLARGE,
                image.height() * ENLARGE,
                image::imageops::FilterType::CatmullRom,
            );
            let mut prepared = prepare_bitmap(&resized, limit)?;
            prepared.scale_x *= f64::from(ENLARGE);
            prepared.scale_y *= f64::from(ENLARGE);
            Some(prepared)
        } else {
            None
        };
        Ok(Self { normal, enlarged })
    }

    fn read(&self, engine: &OcrEngine) -> Result<OcrText, String> {
        let normal = read_bitmap(engine, &self.normal)?;
        let Some(enlarged) = &self.enlarged else {
            return Ok(normal);
        };
        let large = read_bitmap(engine, enlarged)?;
        Ok(prefer_fuller_lines(normal, &large))
    }
}

fn prepare_bitmap(image: &RgbaImage, limit: u32) -> Result<PreparedBitmap, String> {
    let (fitted, scale_x, scale_y) = fit_within_axes(image, limit);
    let writer = DataWriter::new().map_err(|e| error("Could not prepare the image", e))?;
    writer
        .WriteBytes(fitted.as_raw())
        .map_err(|e| error("Could not prepare the image", e))?;
    let buffer = writer
        .DetachBuffer()
        .map_err(|e| error("Could not prepare the image", e))?;
    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
        &buffer,
        BitmapPixelFormat::Rgba8,
        fitted.width() as i32,
        fitted.height() as i32,
    )
    .map_err(|e| error("Could not prepare the image", e))?;
    Ok(PreparedBitmap {
        bitmap,
        scale_x,
        scale_y,
    })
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
    const CONTAINED: f64 = 0.5;
    let lines = normal
        .lines
        .into_iter()
        .map(|line| {
            let (Some(place), wanted) = (line_box(&line), comparable(&line.text)) else {
                return line;
            };
            if wanted.is_empty() {
                return line;
            }
            large
                .lines
                .iter()
                .filter(|candidate| {
                    let text = comparable(&candidate.text);
                    text.len() > wanted.len() && text.contains(&wanted)
                })
                .filter_map(|candidate| {
                    let candidate_box = line_box(candidate)?;
                    let iou = overlap(place, candidate_box);
                    let cov = coverage(place, candidate_box);
                    (iou >= SAME_LINE || cov >= CONTAINED).then_some((candidate, iou.max(cov)))
                })
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .map_or(line, |(candidate, _)| candidate.clone())
        })
        .collect();
    OcrText { lines, ..normal }
}

fn read_bitmap(engine: &OcrEngine, prepared: &PreparedBitmap) -> Result<OcrText, String> {
    let result = engine
        .RecognizeAsync(&prepared.bitmap)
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
                x: f64::from(rect.X) / prepared.scale_x,
                y: f64::from(rect.Y) / prepared.scale_y,
                width: f64::from(rect.Width) / prepared.scale_x,
                height: f64::from(rect.Height) / prepared.scale_y,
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

/// Shrinks images larger than the engine accepts; returns the image and the exact per-axis scales.
fn fit_within_axes(image: &RgbaImage, limit: u32) -> (std::borrow::Cow<'_, RgbaImage>, f64, f64) {
    let longest = image.width().max(image.height());
    if longest <= limit {
        return (std::borrow::Cow::Borrowed(image), 1.0, 1.0);
    }
    let scale = f64::from(limit) / f64::from(longest);
    let width = ((f64::from(image.width()) * scale) as u32).max(1);
    let height = ((f64::from(image.height()) * scale) as u32).max(1);
    let resized =
        image::imageops::resize(image, width, height, image::imageops::FilterType::Triangle);
    let scale_x = f64::from(width) / f64::from(image.width());
    let scale_y = f64::from(height) / f64::from(image.height());
    (std::borrow::Cow::Owned(resized), scale_x, scale_y)
}

#[cfg(test)]
fn fit_within(image: &RgbaImage, limit: u32) -> (std::borrow::Cow<'_, RgbaImage>, f64) {
    let (fitted, scale_x, _) = fit_within_axes(image, limit);
    (fitted, scale_x)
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
