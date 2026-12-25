//! Offline English text recognition for reference artwork.
//!
//! Ported from `src/hoi4_agent_tools/map/reference-labels.ts` (packet at5-map-refs). No image
//! paths, URLs, commands or model paths are accepted from callers. The recogniser itself is
//! plugged in through [`OcrEngine`]; everything around it is the TypeScript behaviour: the byte and
//! signature checks, decoding, flattening on white, the 2560 pixel side limit, the one active
//! recognition per process (`MAP_REFERENCE_OCR_BUSY`), the 30 second limit
//! (`MAP_REFERENCE_OCR_TIMEOUT`), the unavailable-engine refusal (`MAP_REFERENCE_OCR_UNAVAILABLE`)
//! and the validation and grouping of the recognised words into labels
//! ([`parse_reference_label_tsv`] for a Tesseract TSV, [`reference_labels_from_words`] for words an
//! engine returns directly; both share one routine).
//!
//! Differences from the TypeScript:
//!
//! - `\p{L}` and `\p{M}` come from the `regex` crate's Unicode tables, whose Unicode version can
//!   differ from the one of the Node runtime the TypeScript ran on.
//! - The image is decoded with the `image` crate: flattening on white rounds to nearest and the
//!   resize is a Lanczos3 filter, as the `sharp` default is, but the pixels are not bit-equal to
//!   `sharp`'s. A decode failure, and a picture over 40 million pixels, refuse with
//!   `MAP_REFERENCE_OCR_UNAVAILABLE`, as a `sharp` failure did.
//! - A recognition that times out is abandoned, not killed: the engine's `cancel` is called and the
//!   busy flag stays set until its thread ends, so abandoned work never piles up.

use std::io::Cursor;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use hoi4_core::canonical::compare_code_units;
use image::imageops::FilterType;
use image::{ImageFormat, ImageReader, RgbImage};
use regex::Regex;
use serde::Serialize;
use serde_json::json;
use unicode_normalization::UnicodeNormalization;

use super::sheets::js_round;
use crate::model::MapError;

/// `ReferenceLabel`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ReferenceLabel {
    pub text: String,
    /// Tesseract confidence, 0..100; it is evidence, not a correctness guarantee.
    pub confidence: f64,
    /// Centre and extent in normalized top-left image coordinates.
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// `ReferenceLabelResult`.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ReferenceLabelResult {
    pub labels: Vec<ReferenceLabel>,
    pub warnings: Vec<String>,
}

/// One recognised word, in pixels of the image the engine was given (top-left origin).
#[derive(Clone, Debug, PartialEq)]
pub struct WordBox {
    pub text: String,
    /// 0..100.
    pub confidence: f64,
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
    /// The line the engine put the word on (a Tesseract TSV gives `page:block:par:line`). Words
    /// share a label only within one line. An engine that reports no line structure gives each
    /// text row its own value, for example the row index of a vertical band.
    pub line: String,
}

/// The recogniser behind [`extract_reference_labels`]. It sees only the decoded picture, never a
/// path, and must not reach the network.
pub trait OcrEngine: Send + Sync {
    /// Recognise the words of a picture flattened on white and sized to at most 2560 pixels a side.
    /// An error is reported to the caller as `MAP_REFERENCE_OCR_UNAVAILABLE`, without its text.
    fn recognize(&self, image: &RgbImage) -> Result<Vec<WordBox>, String>;

    /// Called when the recognition outlives its time limit: stop the work (the TypeScript
    /// terminated its worker thread).
    fn cancel(&self) {}
}

pub const MAX_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_PIXELS: u64 = 40_000_000;
pub const MAX_OCR_SIDE: u32 = 2560;
pub const MAX_LABELS: usize = 512;
pub const MAX_TSV_BYTES: usize = 2 * 1024 * 1024;
pub const OCR_TIMEOUT: Duration = Duration::from_millis(30_000);

const BYTE_BOUNDS_WARNING: &str = "Reference text image exceeded safe byte bounds.";
const RASTER_WARNING: &str = "Reference text recognition requires a supported raster image.";
const TSV_BOUNDS_WARNING: &str = "Reference text output exceeded safe bounds.";

/// `hasRasterSignature`: PNG, JPEG, GIF, WebP or TIFF magic bytes. The TypeScript reads the
/// GIF and WebP markers with Node's `ascii` decoding, which drops the high bit of each byte, so a
/// byte 0xC7 counts as `G`.
pub fn has_raster_signature(image: &[u8]) -> bool {
    let ascii = |range: std::ops::Range<usize>| -> Option<Vec<u8>> { image.get(range).map(|bytes| bytes.iter().map(|b| b & 0x7f).collect()) };
    image.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10])
        || image.starts_with(&[255, 216, 255])
        || ascii(0..6).is_some_and(|head| head == b"GIF87a" || head == b"GIF89a")
        || (ascii(0..4).is_some_and(|head| head == b"RIFF") && ascii(8..12).is_some_and(|tag| tag == b"WEBP"))
        || image.starts_with(&[73, 73, 42, 0])
        || image.starts_with(&[77, 77, 0, 42])
}

/// `Number.isSafeInteger`.
fn is_safe_integer(value: f64) -> bool {
    value.is_finite() && value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0
}

fn is_js_space(c: char) -> bool {
    hoi4_engine::symbol_index::reader::is_js_space(c)
}

/// `String.prototype.trim`.
fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

/// `Number(text)` of a JavaScript string: `NaN` for anything that is not a numeric literal.
fn js_number(text: &str) -> f64 {
    let text = js_trim(text);
    if text.is_empty() {
        return 0.0;
    }
    match text {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    let radix = |prefix: &[&str], base: u32| -> Option<f64> {
        let digits = prefix.iter().find_map(|p| text.strip_prefix(p))?;
        if digits.is_empty() {
            return Some(f64::NAN);
        }
        let mut value = 0.0_f64;
        for c in digits.chars() {
            match c.to_digit(base) {
                Some(d) => value = value * f64::from(base) + f64::from(d),
                None => return Some(f64::NAN),
            }
        }
        Some(value)
    };
    for (prefix, base) in [(["0x", "0X"], 16), (["0b", "0B"], 2), (["0o", "0O"], 8)] {
        if let Some(value) = radix(&prefix, base) {
            return value;
        }
    }
    // [+-]? (digits [. digits?] | . digits) ([eE] [+-]? digits)?
    let bytes = text.as_bytes();
    let mut at = 0;
    if matches!(bytes.first(), Some(b'+' | b'-')) {
        at = 1;
    }
    let digits = |at: &mut usize| -> usize {
        let start = *at;
        while bytes.get(*at).is_some_and(u8::is_ascii_digit) {
            *at += 1;
        }
        *at - start
    };
    let whole = digits(&mut at);
    let mut fraction = 0;
    if bytes.get(at) == Some(&b'.') {
        at += 1;
        fraction = digits(&mut at);
    }
    if whole + fraction == 0 {
        return f64::NAN;
    }
    if matches!(bytes.get(at), Some(b'e' | b'E')) {
        at += 1;
        if matches!(bytes.get(at), Some(b'+' | b'-')) {
            at += 1;
        }
        if digits(&mut at) == 0 {
            return f64::NAN;
        }
    }
    if at != bytes.len() {
        return f64::NAN;
    }
    text.parse::<f64>().unwrap_or(f64::NAN)
}

/// `text.split(/\r?\n/)`: the rows, each without its line break.
fn split_rows(text: &str) -> Vec<&str> {
    let mut rows: Vec<&str> = text.split('\n').collect();
    let last = rows.len() - 1;
    for (index, row) in rows.iter_mut().enumerate() {
        if index < last {
            *row = row.strip_suffix('\r').unwrap_or(*row);
        }
    }
    rows
}

fn utf16_length(text: &str) -> usize {
    text.encode_utf16().count()
}

fn word_pattern() -> &'static Regex {
    static PATTERN: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    // /^[\p{L}\p{M}\d][\p{L}\p{M}\d.,'’()-]*$/u, with `\d` the ASCII digits it means in JavaScript.
    PATTERN.get_or_init(|| Regex::new(r"^[\p{L}\p{M}0-9][\p{L}\p{M}0-9.,'’()-]*$").expect("the word pattern is valid"))
}

fn letter_pattern() -> &'static Regex {
    static PATTERN: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(r"\p{L}").expect("the letter pattern is valid"))
}

/// Validate and normalize the engine's TSV instead of trusting its untyped nested output
/// (`parseReferenceLabelTsv`). `width` and `height` are the pixels of the recognised image.
pub fn parse_reference_label_tsv(tsv: &str, width: f64, height: f64) -> ReferenceLabelResult {
    if tsv.len() > MAX_TSV_BYTES || !is_safe_integer(width) || !is_safe_integer(height) || width <= 0.0 || height <= 0.0 {
        return ReferenceLabelResult { labels: Vec::new(), warnings: vec![TSV_BOUNDS_WARNING.to_string()] };
    }
    let mut words = Vec::new();
    for row in split_rows(tsv).into_iter().skip(1) {
        if js_trim(row).is_empty() {
            continue;
        }
        let fields: Vec<&str> = row.split('\t').collect();
        if fields[0] != "5" {
            continue;
        }
        let key = fields[1..fields.len().min(5)].join(":");
        let text = if fields.len() > 11 { fields[11..].join(" ") } else { String::new() };
        // A row with fewer than 12 fields has no text and is refused with the others.
        let number = |at: usize| fields.get(at).map_or(f64::NAN, |field| js_number(field));
        words.push(WordBox { text, confidence: number(10), left: number(6), top: number(7), width: number(8), height: number(9), line: key });
    }
    reference_labels_from_words(&words, width, height)
}

/// The validation and grouping both the TSV and an engine's words go through: words are checked,
/// grouped by line, joined into labels when close together, and sorted by image position.
pub fn reference_labels_from_words(input: &[WordBox], width: f64, height: f64) -> ReferenceLabelResult {
    if !is_safe_integer(width) || !is_safe_integer(height) || width <= 0.0 || height <= 0.0 {
        return ReferenceLabelResult { labels: Vec::new(), warnings: vec![TSV_BOUNDS_WARNING.to_string()] };
    }
    let mut lines: Vec<(String, Vec<WordBox>)> = Vec::new();
    let mut uncertain_lines: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut rejected = 0usize;
    for word in input {
        let text: String = word.text.nfc().collect();
        let text = js_trim(&text).to_string();
        let numbers = [word.left, word.top, word.width, word.height, word.confidence];
        if text.is_empty()
            || !numbers.iter().all(|n| n.is_finite())
            || word.left < 0.0
            || word.top < 0.0
            || word.width <= 0.0
            || word.height <= 0.0
            || word.left + word.width > width
            || word.top + word.height > height
            || word.confidence < 70.0
            || word.confidence > 100.0
            || !word_pattern().is_match(&text)
            || utf16_length(&text) > 80
        {
            rejected += 1;
            uncertain_lines.insert(word.line.clone());
            continue;
        }
        let checked = WordBox { text, ..word.clone() };
        match lines.iter_mut().find(|(key, _)| *key == checked.line) {
            Some((_, group)) => group.push(checked),
            None => lines.push((checked.line.clone(), vec![checked])),
        }
    }
    let mut labels: Vec<ReferenceLabel> = Vec::new();
    for (key, mut words) in lines {
        // A readable half of an uncertain multiword name is not a reliable place name.
        if uncertain_lines.contains(&key) {
            continue;
        }
        words.sort_by(|a, b| {
            a.left.partial_cmp(&b.left).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.top.partial_cmp(&b.top).unwrap_or(std::cmp::Ordering::Equal))
        });
        let mut groups: Vec<Vec<WordBox>> = Vec::new();
        for word in words {
            let starts_new = match groups.last().and_then(|group| group.last()) {
                None => true,
                Some(previous) => word.left - (previous.left + previous.width) > 2.5 * previous.height.max(word.height),
            };
            if starts_new {
                groups.push(vec![word]);
            } else if let Some(group) = groups.last_mut() {
                group.push(word);
            }
        }
        for group in groups {
            let text = group.iter().map(|word| word.text.as_str()).collect::<Vec<_>>().join(" ");
            let confidence = group.iter().fold(0.0, |sum, word| sum + word.confidence) / group.len() as f64;
            if confidence < 80.0 || utf16_length(&text) < 2 || utf16_length(&text) > 80 || !letter_pattern().is_match(&text) {
                rejected += 1;
                continue;
            }
            let left = group.iter().map(|word| word.left).fold(f64::INFINITY, f64::min);
            let top = group.iter().map(|word| word.top).fold(f64::INFINITY, f64::min);
            let right = group.iter().map(|word| word.left + word.width).fold(f64::NEG_INFINITY, f64::max);
            let bottom = group.iter().map(|word| word.top + word.height).fold(f64::NEG_INFINITY, f64::max);
            labels.push(ReferenceLabel {
                text,
                confidence: js_round(confidence * 100.0) / 100.0,
                x: (left + right) / (2.0 * width),
                y: (top + bottom) / (2.0 * height),
                width: (right - left) / width,
                height: (bottom - top) / height,
            });
        }
    }
    labels.sort_by(|a, b| {
        a.y.partial_cmp(&b.y)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal))
            .then_with(|| compare_code_units(&a.text, &b.text))
    });
    let mut warnings = Vec::new();
    if rejected > 0 {
        warnings.push(format!("{rejected} uncertain or invalid reference text fragment(s) were omitted."));
    }
    if labels.len() > MAX_LABELS {
        warnings.push("Reference text was limited to 512 labels.".to_string());
    }
    if labels.is_empty() {
        warnings.push("No reliable English labels were readable in the reference image.".to_string());
    }
    labels.truncate(MAX_LABELS);
    ReferenceLabelResult { labels, warnings }
}

/// One active recognition per process: contention is retryable instead of changing generated
/// names. No queue retains reference image bytes.
static ACTIVE: AtomicBool = AtomicBool::new(false);

struct BusyGuard;

impl BusyGuard {
    fn acquire() -> Result<Self, MapError> {
        if ACTIVE.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
            return Err(MapError::new(
                "MAP_REFERENCE_OCR_BUSY",
                "Offline reference text recognition is busy; retry the request.",
                json!({ "retryable": true }),
            ));
        }
        Ok(Self)
    }
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        ACTIVE.store(false, Ordering::Release);
    }
}

fn unavailable() -> MapError {
    MapError::new(
        "MAP_REFERENCE_OCR_UNAVAILABLE",
        "Offline reference text recognition could not complete; verify the installed OCR dependencies and retry the request.",
        json!({ "retryable": true }),
    )
}

fn timed_out() -> MapError {
    MapError::new("MAP_REFERENCE_OCR_TIMEOUT", "Offline reference text recognition exceeded its time limit; retry the request.", json!({ "retryable": true }))
}

fn warned(warning: &str) -> ReferenceLabelResult {
    ReferenceLabelResult { labels: Vec::new(), warnings: vec![warning.to_string()] }
}

/// Decode, flatten on white and shrink a picture to the size the engine reads. `Ok(None)` is a
/// picture in a format the recogniser does not take; `Err` a picture that cannot be read.
fn prepare_image(bytes: &[u8]) -> Result<Option<RgbImage>, ()> {
    let reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format().map_err(|_| ())?;
    let Some(format) = reader.format() else { return Err(()) };
    if !matches!(format, ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Tiff | ImageFormat::Gif) {
        return Ok(None);
    }
    let (width, height) = reader.into_dimensions().map_err(|_| ())?;
    if width == 0 || height == 0 {
        return Ok(None);
    }
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(());
    }
    let decoded = ImageReader::new(Cursor::new(bytes)).with_guessed_format().map_err(|_| ())?.decode().map_err(|_| ())?;
    let rgba = decoded.to_rgba8();
    let mut flat = RgbImage::new(width, height);
    for (source, target) in rgba.pixels().zip(flat.pixels_mut()) {
        let alpha = u32::from(source[3]);
        for channel in 0..3 {
            // The picture over white: (c a + 255 (255 - a)) / 255, rounded to nearest.
            target[channel] = ((u32::from(source[channel]) * alpha + 255 * (255 - alpha) + 127) / 255) as u8;
        }
    }
    if width.max(height) > MAX_OCR_SIDE {
        let scaled = |side: u32, long: u32| -> u32 { ((f64::from(side) * f64::from(MAX_OCR_SIDE) / f64::from(long)).round() as u32).max(1) };
        let long = width.max(height);
        let (new_width, new_height) = if width >= height { (MAX_OCR_SIDE, scaled(height, long)) } else { (scaled(width, long), MAX_OCR_SIDE) };
        flat = image::imageops::resize(&flat, new_width, new_height, FilterType::Lanczos3);
    }
    Ok(Some(flat))
}

/// `extractReferenceLabels` with the 30 second limit of the TypeScript.
pub fn extract_reference_labels(image_bytes: &[u8], engine: Arc<dyn OcrEngine>) -> Result<ReferenceLabelResult, MapError> {
    extract_reference_labels_with_timeout(image_bytes, engine, OCR_TIMEOUT)
}

/// `extractReferenceLabels` with an explicit time limit (for tests and for hosts that shorten it).
pub fn extract_reference_labels_with_timeout(image_bytes: &[u8], engine: Arc<dyn OcrEngine>, timeout: Duration) -> Result<ReferenceLabelResult, MapError> {
    if image_bytes.is_empty() || image_bytes.len() > MAX_BYTES {
        return Ok(warned(BYTE_BOUNDS_WARNING));
    }
    if !has_raster_signature(image_bytes) {
        return Ok(warned(RASTER_WARNING));
    }
    let guard = BusyGuard::acquire()?;
    let image = match prepare_image(image_bytes) {
        Ok(Some(image)) => image,
        Ok(None) => return Ok(warned(RASTER_WARNING)),
        Err(()) => return Err(unavailable()),
    };
    let (width, height) = (f64::from(image.width()), f64::from(image.height()));
    let (sender, receiver) = mpsc::channel();
    let worker_engine = Arc::clone(&engine);
    let spawned = std::thread::Builder::new().name("reference-ocr".to_string()).spawn(move || {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| worker_engine.recognize(&image)));
        // The flag is released before the result is sent, so a caller that gets the result can
        // start the next recognition at once.
        drop(guard);
        let _ = sender.send(outcome);
    });
    if spawned.is_err() {
        return Err(unavailable());
    }
    match receiver.recv_timeout(timeout) {
        Ok(Ok(Ok(words))) => Ok(reference_labels_from_words(&words, width, height)),
        Ok(_) | Err(mpsc::RecvTimeoutError::Disconnected) => Err(unavailable()),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            engine.cancel();
            Err(timed_out())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Condvar, Mutex};

    const HEADER: &str = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext";

    fn word(text: &str, confidence: f64, left: u32, line: u32) -> String {
        format!("5\t1\t1\t1\t{line}\t1\t{left}\t100\t80\t20\t{confidence}\t{text}")
    }

    fn tsv(rows: &[String]) -> String {
        std::iter::once(HEADER.to_string()).chain(rows.iter().cloned()).collect::<Vec<_>>().join("\n")
    }

    fn label(text: &str, confidence: f64, x: f64, y: f64, width: f64, height: f64) -> ReferenceLabel {
        ReferenceLabel { text: text.to_string(), confidence, x, y, width, height }
    }

    #[test]
    fn groups_nearby_words_and_normalizes_label_centres_sorting_by_image_position() {
        let result = parse_reference_label_tsv(&tsv(&[word("North", 95.0, 100, 1), word("Harbor", 97.0, 190, 1), word("Aurora", 96.0, 400, 2)]), 1000.0, 500.0);
        assert!(result.warnings.is_empty());
        assert_eq!(result.labels, [label("North Harbor", 96.0, 0.185, 0.22, 0.17, 0.04), label("Aurora", 96.0, 0.44, 0.22, 0.08, 0.04)]);
    }

    #[test]
    fn does_not_merge_distinct_distant_city_labels_on_the_same_ocr_line() {
        let result = parse_reference_label_tsv(&tsv(&[word("Aurora", 95.0, 100, 1), word("Brindle", 95.0, 500, 1)]), 1000.0, 500.0);
        assert_eq!(result.labels.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["Aurora", "Brindle"]);
    }

    #[test]
    fn suppresses_uncertain_malformed_numeric_and_out_of_bounds_text_with_warnings() {
        let result = parse_reference_label_tsv(
            &tsv(&[
                word("Guess", 20.0, 100, 1),
                word("123", 98.0, 100, 1),
                word("Outside", 98.0, 980, 1),
                word("NaN", f64::NAN, 100, 1),
                word("<script>", 99.0, 100, 1),
            ]),
            1000.0,
            500.0,
        );
        assert!(result.labels.is_empty());
        let warnings = result.warnings.join(" ");
        assert!(warnings.contains("omitted"));
        assert!(warnings.contains("No reliable English labels"));
    }

    #[test]
    fn bounds_engine_output_and_invalid_dimensions() {
        assert!(parse_reference_label_tsv(&"x".repeat(2 * 1024 * 1024 + 1), 100.0, 100.0).labels.is_empty());
        assert!(parse_reference_label_tsv(HEADER, f64::NAN, 100.0).warnings.contains(&"Reference text output exceeded safe bounds.".to_string()));
        assert!(parse_reference_label_tsv(HEADER, 100.0, 0.0).warnings.contains(&"Reference text output exceeded safe bounds.".to_string()));
        assert!(parse_reference_label_tsv(HEADER, 100.5, 100.0).labels.is_empty());
    }

    #[test]
    fn does_not_turn_the_readable_half_of_an_uncertain_multiword_name_into_a_new_place() {
        let result = parse_reference_label_tsv(&tsv(&[word("North", 95.0, 100, 1), word("Harbor", 30.0, 190, 1)]), 1000.0, 500.0);
        assert!(result.labels.is_empty());
    }

    #[test]
    fn reads_crlf_rows_unicode_names_and_short_rows() {
        let rows = [word("Zürich", 99.0, 100, 1), "5\t1\t1\t1\t2\t1\t100\t200".to_string(), String::new()];
        let text = format!("{HEADER}\r\n{}\r\n{}\r\n{}\r\n", rows[0], rows[1], rows[2]);
        let result = parse_reference_label_tsv(&text, 1000.0, 500.0);
        assert_eq!(result.labels.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["Zürich"]);
        // The short row is one omitted fragment.
        assert!(result.warnings[0].starts_with("1 uncertain or invalid"));
        // A decomposed name is normalized to NFC.
        let decomposed = parse_reference_label_tsv(&tsv(&[word("Zu\u{308}rich", 99.0, 100, 1)]), 1000.0, 500.0);
        assert_eq!(decomposed.labels[0].text, "Zürich");
    }

    #[test]
    fn reads_numbers_as_javascript_does() {
        assert_eq!(js_number(" 12 "), 12.0);
        assert_eq!(js_number(""), 0.0);
        assert_eq!(js_number("0x10"), 16.0);
        assert_eq!(js_number("1e2"), 100.0);
        assert_eq!(js_number(".5"), 0.5);
        assert_eq!(js_number("-5."), -5.0);
        assert!(js_number("NaN").is_nan());
        assert!(js_number("12abc").is_nan());
        assert!(js_number("-0x10").is_nan());
        assert!(js_number("1e").is_nan());
        assert!(js_number(".").is_nan());
        assert_eq!(js_number("-Infinity"), f64::NEG_INFINITY);
    }

    #[test]
    fn rejects_url_bytes_and_vector_images_without_launching_ocr() {
        let engine: Arc<dyn OcrEngine> = Arc::new(Scripted::new(Behaviour::Words(Vec::new())));
        let url = extract_reference_labels(b"https://example.invalid/image.png", Arc::clone(&engine)).unwrap();
        assert!(url.labels.is_empty());
        let svg = extract_reference_labels(br#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"/>"#, Arc::clone(&engine)).unwrap();
        assert_eq!(svg.warnings, ["Reference text recognition requires a supported raster image."]);
        assert_eq!(extract_reference_labels(&[], engine).unwrap().warnings, ["Reference text image exceeded safe byte bounds."]);
    }

    #[test]
    fn knows_the_raster_signatures() {
        assert!(has_raster_signature(&[137, 80, 78, 71, 13, 10, 26, 10, 0]));
        assert!(has_raster_signature(&[255, 216, 255, 224]));
        assert!(has_raster_signature(b"GIF89a...."));
        assert!(has_raster_signature(b"RIFF\0\0\0\0WEBPVP8 "));
        assert!(has_raster_signature(&[73, 73, 42, 0]));
        assert!(has_raster_signature(&[77, 77, 0, 42]));
        assert!(!has_raster_signature(b"RIFF\0\0\0\0WAVE"));
        assert!(!has_raster_signature(&[255, 216]));
        assert!(!has_raster_signature(b"<svg"));
    }

    // The recognition tests share the process-wide busy flag, so they run one at a time.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    enum Behaviour {
        Words(Vec<WordBox>),
        Fail,
        Panic,
        /// Blocks until `release` is called.
        Stall,
    }

    struct Scripted {
        behaviour: Behaviour,
        started: Mutex<bool>,
        started_signal: Condvar,
        released: Mutex<bool>,
        release_signal: Condvar,
        cancelled: AtomicUsize,
        calls: AtomicUsize,
    }

    impl Scripted {
        fn new(behaviour: Behaviour) -> Self {
            Self {
                behaviour,
                started: Mutex::new(false),
                started_signal: Condvar::new(),
                released: Mutex::new(false),
                release_signal: Condvar::new(),
                cancelled: AtomicUsize::new(0),
                calls: AtomicUsize::new(0),
            }
        }

        fn wait_started(&self) {
            let mut started = self.started.lock().unwrap();
            while !*started {
                started = self.started_signal.wait(started).unwrap();
            }
        }

        fn release(&self) {
            *self.released.lock().unwrap() = true;
            self.release_signal.notify_all();
        }
    }

    impl OcrEngine for Scripted {
        fn recognize(&self, _image: &RgbImage) -> Result<Vec<WordBox>, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            match &self.behaviour {
                Behaviour::Words(words) => Ok(words.clone()),
                Behaviour::Fail => Err("Private OCR failure details".to_string()),
                Behaviour::Panic => panic!("Private engine path and data"),
                Behaviour::Stall => {
                    *self.started.lock().unwrap() = true;
                    self.started_signal.notify_all();
                    let mut released = self.released.lock().unwrap();
                    while !*released {
                        released = self.release_signal.wait(released).unwrap();
                    }
                    Ok(Vec::new())
                }
            }
        }

        fn cancel(&self) {
            self.cancelled.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn white_png() -> Vec<u8> {
        let image = RgbImage::from_pixel(32, 32, image::Rgb([255, 255, 255]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgb8(image).write_to(&mut Cursor::new(&mut out), ImageFormat::Png).unwrap();
        out
    }

    fn wait_until_idle() {
        for _ in 0..200 {
            if !ACTIVE.load(Ordering::Acquire) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the busy flag was never released");
    }

    #[test]
    fn terminates_stalled_recognition_and_bounds_concurrent_allocation() {
        let _serial = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let png = white_png();
        let engine = Arc::new(Scripted::new(Behaviour::Stall));
        let first = {
            let (engine, png) = (Arc::clone(&engine), png.clone());
            std::thread::spawn(move || extract_reference_labels_with_timeout(&png, engine, Duration::from_millis(300)))
        };
        engine.wait_started();
        let busy = extract_reference_labels(&png, engine.clone()).unwrap_err();
        assert_eq!(busy.code, "MAP_REFERENCE_OCR_BUSY");
        assert_eq!(busy.details["retryable"], true);
        let timeout = first.join().unwrap().unwrap_err();
        assert_eq!(timeout.code, "MAP_REFERENCE_OCR_TIMEOUT");
        assert_eq!(timeout.details["retryable"], true);
        assert_eq!(engine.cancelled.load(Ordering::SeqCst), 1);
        assert_eq!(engine.calls.load(Ordering::SeqCst), 1);
        // The abandoned recognition holds the flag until it ends; then a new one may start.
        engine.release();
        wait_until_idle();
        let after = extract_reference_labels(&png, Arc::new(Scripted::new(Behaviour::Words(Vec::new())))).unwrap();
        assert!(after.labels.is_empty());
    }

    #[test]
    fn refuses_failed_recognition_and_permits_a_later_successful_unreadable_image() {
        let _serial = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let png = white_png();
        let error = extract_reference_labels(&png, Arc::new(Scripted::new(Behaviour::Fail))).unwrap_err();
        assert_eq!(error.code, "MAP_REFERENCE_OCR_UNAVAILABLE");
        assert_eq!(error.details["retryable"], true);
        assert!(!error.message.contains("Private"));
        let unreadable = extract_reference_labels(&png, Arc::new(Scripted::new(Behaviour::Words(Vec::new())))).unwrap();
        assert!(unreadable.labels.is_empty());
        assert!(unreadable.warnings.contains(&"No reliable English labels were readable in the reference image.".to_string()));
    }

    #[test]
    fn refuses_engine_crashes_without_exposing_engine_details() {
        let _serial = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let error = extract_reference_labels(&white_png(), Arc::new(Scripted::new(Behaviour::Panic))).unwrap_err();
        assert_eq!(error.code, "MAP_REFERENCE_OCR_UNAVAILABLE");
        assert_eq!(error.details["retryable"], true);
        assert!(!error.message.contains("Private"));
        wait_until_idle();
    }

    #[test]
    fn turns_engine_words_into_labels_through_the_same_validation() {
        let _serial = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let box_of =
            |text: &str, left: f64, line: &str| WordBox { text: text.into(), confidence: 95.0, left, top: 10.0, width: 12.0, height: 6.0, line: line.into() };
        let words = vec![box_of("Brindle", 4.0, "1:1:1:1"), box_of("Bay", 20.0, "1:1:1:1"), box_of("<x>", 4.0, "1:1:1:2")];
        let result = extract_reference_labels(&white_png(), Arc::new(Scripted::new(Behaviour::Words(words)))).unwrap();
        assert_eq!(result.labels.len(), 1);
        assert_eq!(result.labels[0].text, "Brindle Bay");
        assert!(result.warnings[0].starts_with("1 uncertain or invalid"));
    }

    #[test]
    fn a_picture_the_decoder_cannot_read_is_unavailable_and_a_big_one_is_shrunk() {
        let _serial = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        // A PNG signature with nothing behind it cannot be decoded.
        let broken = [137u8, 80, 78, 71, 13, 10, 26, 10, 0, 0];
        let error = extract_reference_labels(&broken, Arc::new(Scripted::new(Behaviour::Words(Vec::new())))).unwrap_err();
        assert_eq!(error.code, "MAP_REFERENCE_OCR_UNAVAILABLE");
        wait_until_idle();
        let wide = RgbImage::from_pixel(5000, 100, image::Rgb([10, 20, 30]));
        let mut encoded = Vec::new();
        image::DynamicImage::ImageRgb8(wide).write_to(&mut Cursor::new(&mut encoded), ImageFormat::Png).unwrap();
        let prepared = prepare_image(&encoded).unwrap().unwrap();
        assert_eq!((prepared.width(), prepared.height()), (2560, 51));
    }
}
