//! `symdesk pdf compress`: one pipeline, three presets (desktop#1408).
//!
//! The pipeline makes a PDF smaller without changing what it says. In order:
//!
//! 1. **Images** — an embedded raster image above the preset's target resolution
//!    is downsampled and re-encoded as JPEG at the preset quality. Only images
//!    that decode without ambiguity take part: 8-bit `DeviceRGB`/`DeviceGray`/
//!    3-channel `ICCBased` samples, filtered with `DCTDecode` and/or
//!    `FlateDecode`, no `/Decode` array and no `/DecodeParms`. Images carrying a
//!    soft mask (`/SMask`), an explicit `/Mask` or `/ImageMask` are never touched,
//!    and neither are the mask objects themselves: a mask must keep the
//!    dimensions and meaning of the image it belongs to. A lossless image stays
//!    lossless unless the preset allows lossy conversion (`strong`), so a scan is
//!    not silently repainted at `light` or `standard`. A re-encode is kept only
//!    when it is actually smaller.
//! 2. **Streams** — `FlateDecode` bodies are decoded and re-deflated at level 9,
//!    unfiltered content streams are deflated, and the smaller body wins.
//! 3. **Structure** — unreachable objects are pruned, resource entries no
//!    operation of the page uses are dropped (`XObject`, `Font`, `ExtGState`,
//!    `Shading`, `Properties`; pages with annotations or without their own
//!    resources are left alone), and `standard`/`strong` drop the XMP metadata
//!    stream and write object and cross-reference streams.
//!
//! Text, vector content, annotations (links), outlines and form fields are never
//! rewritten: content streams only change their compression, and every object the
//! trailer reaches stays. The result is always a new file; the input is only
//! read, and an existing output is refused unless the caller allows overwrite.
//!
//! A dry run runs the same pipeline in memory and reports the measured output
//! size without writing anything.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use image::{DynamicImage, ExtendedColorType, ImageFormat, RgbImage, imageops::FilterType};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream};
use serde::Serialize;

/// Largest decoded image the pipeline is willing to hold in memory (40 Mpx).
const MAX_DECODED_PIXELS: u32 = 40_000_000;
/// Longest decoded stream body accepted from an embedded filter (256 MiB).
const MAX_DECODED_STREAM: usize = 256 * 1024 * 1024;
/// Images smaller than this are not re-encoded without a resolution reason: the
/// gain cannot pay for a generation loss on an icon or a logo.
const SMALL_IMAGE_BYTES: usize = 32 * 1024;
/// A re-encode must save at least this much before it replaces the object.
const MIN_SAVING: usize = 64;
/// Streams smaller than this are not worth a deflate round trip.
const MIN_STREAM_BYTES: usize = 64;

/// The three compression presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    /// Preserve what can be preserved: only oversized photos are downsampled,
    /// lossless images stay lossless, metadata and the classic cross-reference
    /// table are kept.
    Light,
    /// The default: photos above 1600 px and large JPEGs are re-encoded at
    /// quality 75, streams and structure are compacted, XMP metadata is dropped.
    Standard,
    /// Smallest output: photos above 1200 px at quality 60, large lossless
    /// images become JPEG, structure and metadata are compacted as in `standard`.
    Strong,
}

impl Preset {
    /// Every preset, in increasing strength.
    pub const ALL: [Preset; 3] = [Preset::Light, Preset::Standard, Preset::Strong];

    /// The preset a CLI/MCP argument names.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "light" => Some(Self::Light),
            "standard" => Some(Self::Standard),
            "strong" => Some(Self::Strong),
            _ => None,
        }
    }

    /// The argument spelling, also used in reports.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Standard => "standard",
            Self::Strong => "strong",
        }
    }

    /// What this preset does to images and to the file structure.
    pub const fn policy(self) -> Policy {
        match self {
            Self::Light => Policy {
                max_edge: 2400,
                quality: 88,
                convert_lossless: false,
                reencode_existing: false,
                compact_structure: false,
            },
            Self::Standard => Policy {
                max_edge: 1600,
                quality: 75,
                convert_lossless: false,
                reencode_existing: true,
                compact_structure: true,
            },
            Self::Strong => Policy {
                max_edge: 1200,
                quality: 60,
                convert_lossless: true,
                reencode_existing: true,
                compact_structure: true,
            },
        }
    }
}

/// The numeric policy of a [`Preset`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    /// Longest edge an image may keep, in pixels.
    pub max_edge: u32,
    /// JPEG quality of a re-encoded image (1–100).
    pub quality: u8,
    /// Whether a lossless image may be re-encoded as JPEG (`strong` only).
    pub convert_lossless: bool,
    /// Whether an existing JPEG may be re-encoded without resizing.
    pub reencode_existing: bool,
    /// Whether object/xref streams and metadata compaction are used.
    pub compact_structure: bool,
}

/// What one category of the pipeline changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Category {
    /// Objects the category changed or removed.
    pub changed: usize,
    /// Objects the category deliberately left alone.
    pub skipped: usize,
    /// Bytes saved inside the category (sum of the per-object savings).
    pub saved_bytes: u64,
}

/// The measured result of one run, for the CLI text output and the JSON answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    pub preset: &'static str,
    pub input: String,
    pub output: String,
    pub dry_run: bool,
    pub original_bytes: u64,
    pub output_bytes: u64,
    /// `output_bytes - original_bytes`; negative when the output grew.
    pub saved_bytes: i64,
    pub images: Category,
    pub streams: Category,
    pub objects_removed: usize,
    pub resources_removed: usize,
    pub metadata_removed: usize,
    /// Whether the pipeline saved nothing and the input bytes are the output.
    pub kept_original: bool,
    /// Conditions the caller should know about; never a failure.
    pub warnings: Vec<String>,
}

impl Report {
    /// `saved_bytes` as a share of the input, or 0 for an empty input.
    pub fn saved_percent(&self) -> f64 {
        if self.original_bytes == 0 {
            return 0.0;
        }
        #[allow(clippy::cast_precision_loss)]
        let percent = self.saved_bytes as f64 / self.original_bytes as f64 * 100.0;
        percent
    }

    /// Whether the pipeline produced a smaller file.
    pub fn is_smaller(&self) -> bool {
        self.saved_bytes > 0
    }
}

/// `<input stem>-compressed.pdf` next to the input: the output a run uses when
/// the caller names none.
pub fn default_output(input: &Path) -> PathBuf {
    let stem = input
        .file_stem()
        .map_or_else(String::new, |stem| stem.to_string_lossy().into_owned());
    input.with_file_name(format!("{stem}-compressed.pdf"))
}

/// Compress `input` into `output`.
///
/// `dry_run` runs the whole pipeline in memory and writes nothing. An existing
/// `output` is refused unless `force`; writing over `input` is always refused.
pub fn compress(
    input: &Path,
    output: &Path,
    preset: Preset,
    dry_run: bool,
    force: bool,
) -> Result<Report, String> {
    let policy = preset.policy();
    let original_bytes = fs::metadata(input)
        .map_err(|error| format!("{}: {error}", input.display()))?
        .len();
    if !is_pdf(input)? {
        return Err(format!("{}: not a PDF file", input.display()));
    }
    if same_file(input, output) {
        return Err(format!(
            "refusing to overwrite the input {}: choose a new output path",
            input.display()
        ));
    }
    let mut warnings = Vec::new();
    if output.exists() {
        if dry_run {
            if !force {
                warnings.push(format!(
                    "{} already exists: a real run without --force would refuse to overwrite it",
                    output.display()
                ));
            }
        } else if !force {
            return Err(format!(
                "{} already exists: pass --force to overwrite it",
                output.display()
            ));
        }
    }
    if output.is_dir() {
        return Err(format!("{}: is a directory", output.display()));
    }

    let mut doc = Document::load(input).map_err(|error| format!("{}: {error}", input.display()))?;
    if doc.is_encrypted() {
        return Err(format!(
            "{}: encrypted PDFs are not supported (decrypt first)",
            input.display()
        ));
    }

    let colorspaces = Colorspaces::collect(&doc);
    let masks = mask_objects(&doc);
    let mut images = Category::default();
    let ids: Vec<ObjectId> = doc.objects.keys().copied().collect();
    for id in ids {
        let Some(stream) = doc
            .objects
            .get_mut(&id)
            .and_then(|object| object.as_stream_mut().ok())
        else {
            continue;
        };
        match shrink_image(id, stream, &colorspaces, &masks, &policy) {
            Ok(Outcome::Changed { saved }) => {
                images.changed += 1;
                images.saved_bytes += saved;
            }
            Ok(Outcome::Skipped) => images.skipped += 1,
            Ok(Outcome::NotAnImage) => {}
            Err(reason) => {
                images.skipped += 1;
                warnings.push(format!("image {id:?}: {reason}"));
            }
        }
    }

    let mut streams = Category::default();
    let ids: Vec<ObjectId> = doc.objects.keys().copied().collect();
    for id in ids {
        let Some(stream) = doc
            .objects
            .get_mut(&id)
            .and_then(|object| object.as_stream_mut().ok())
        else {
            continue;
        };
        match shrink_stream(stream) {
            Ok(Some(saved)) => {
                streams.changed += 1;
                streams.saved_bytes += saved;
            }
            Ok(None) => {}
            Err(reason) => warnings.push(format!("stream {id:?}: {reason}")),
        }
    }

    let mut resources_removed = prune_unused_resources(&mut doc);
    let mut metadata_removed = if policy.compact_structure {
        drop_xmp_metadata(&mut doc)
    } else {
        0
    };
    let mut objects_removed = doc.prune_objects().len();

    let mut buffer = save_in_memory(&mut doc, policy.compact_structure)?;
    let mut kept_original = false;
    // A compressor must never hand back a bigger file: when the pipeline saved
    // nothing, the bytes of the input are the output (and the report says so).
    if buffer.len() as u64 >= original_bytes {
        warnings.push(
            "no size gain: the PDF is already compact, the input is written unchanged".to_owned(),
        );
        buffer = fs::read(input).map_err(|error| format!("{}: {error}", input.display()))?;
        images.changed = 0;
        images.saved_bytes = 0;
        streams.changed = 0;
        streams.saved_bytes = 0;
        objects_removed = 0;
        resources_removed = 0;
        metadata_removed = 0;
        kept_original = true;
    }
    let output_bytes = buffer.len() as u64;
    let report = Report {
        preset: preset.name(),
        input: input.display().to_string(),
        output: output.display().to_string(),
        dry_run,
        original_bytes,
        output_bytes,
        saved_bytes: i64::try_from(original_bytes).unwrap_or(i64::MAX)
            - i64::try_from(output_bytes).unwrap_or(i64::MAX),
        images,
        streams,
        objects_removed,
        resources_removed,
        metadata_removed,
        kept_original,
        warnings,
    };

    if dry_run {
        return Ok(report);
    }
    write_atomically(output, &buffer)?;
    Ok(report)
}

/// What [`shrink_image`] did with one stream.
enum Outcome {
    /// The object is not an image stream.
    NotAnImage,
    /// An image the policy left alone (already small, lossless, a mask, …).
    Skipped,
    /// The image was re-encoded; `saved` is the encoded-size difference.
    Changed { saved: u64 },
}

/// Every object id referenced as a soft or explicit mask. Those images keep
/// their dimensions and samples: a mask is meaningless without them.
fn mask_objects(doc: &Document) -> BTreeSet<ObjectId> {
    let mut masks = BTreeSet::new();
    for object in doc.objects.values() {
        let dict = match object {
            Object::Dictionary(dict) => dict,
            Object::Stream(stream) => &stream.dict,
            _ => continue,
        };
        for key in [b"SMask".as_slice(), b"Mask".as_slice()] {
            let Ok(value) = dict.get(key) else {
                continue;
            };
            match value {
                Object::Reference(id) => {
                    masks.insert(*id);
                }
                Object::Array(items) => {
                    for item in items {
                        if let Object::Reference(id) = item {
                            masks.insert(*id);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    masks
}

/// Downsample and re-encode one image stream when the policy asks for it.
fn shrink_image(
    id: ObjectId,
    stream: &mut Stream,
    colorspaces: &Colorspaces,
    masks: &BTreeSet<ObjectId>,
    policy: &Policy,
) -> Result<Outcome, String> {
    let dict = &stream.dict;
    if dict.get(b"Subtype").and_then(Object::as_name).ok() != Some(b"Image".as_slice()) {
        return Ok(Outcome::NotAnImage);
    }
    // A mask or a masked image keeps its samples: dropping or resizing one side
    // would misplace every pixel of the other.
    if masks.contains(&id) || dict.has(b"SMask") || dict.has(b"Mask") || dict.has(b"ImageMask") {
        return Ok(Outcome::Skipped);
    }
    if dict.has(b"Decode") || dict.has(b"DecodeParms") {
        return Ok(Outcome::Skipped);
    }
    let width = dict.get(b"Width").and_then(Object::as_i64).unwrap_or(0);
    let height = dict.get(b"Height").and_then(Object::as_i64).unwrap_or(0);
    if width <= 0 || height <= 0 {
        return Ok(Outcome::Skipped);
    }
    let (Ok(width), Ok(height)) = (u32::try_from(width), u32::try_from(height)) else {
        return Ok(Outcome::Skipped);
    };
    if width.saturating_mul(height) > MAX_DECODED_PIXELS {
        return Ok(Outcome::Skipped);
    }
    if dict
        .get(b"BitsPerComponent")
        .and_then(Object::as_i64)
        .unwrap_or(8)
        != 8
    {
        return Ok(Outcome::Skipped);
    }
    let Some(gray) = colorspaces.channels(dict.get(b"ColorSpace").ok()) else {
        return Ok(Outcome::Skipped);
    };
    let Some(filters) = image_filters(dict) else {
        return Ok(Outcome::Skipped);
    };
    let jpeg = filters.iter().any(|name| name.as_slice() == b"DCTDecode");
    // A lossless image is not repainted unless the preset allows it.
    if !jpeg && !policy.convert_lossless {
        return Ok(Outcome::Skipped);
    }
    let longest = width.max(height);
    let resize = longest > policy.max_edge;
    let too_small = stream.content.len() < SMALL_IMAGE_BYTES;
    if !resize && (!jpeg || !policy.reencode_existing || too_small) {
        return Ok(Outcome::Skipped);
    }
    let old_len = stream.content.len();
    let decoded = decode_image(stream, &filters, width, height, gray)?;
    let (new_width, new_height) = if resize {
        #[allow(clippy::cast_precision_loss)]
        let scale = f64::from(policy.max_edge) / f64::from(longest);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let scaled = |value: u32| ((f64::from(value) * scale).round() as u32).max(1);
        (scaled(width), scaled(height))
    } else {
        (width, height)
    };
    let resized = resize_to(&decoded, new_width, new_height, gray);
    let encoded = encode_jpeg(&resized, gray, policy.quality)?;
    if encoded.len() + MIN_SAVING >= old_len {
        return Ok(Outcome::Skipped);
    }
    let saved = (old_len - encoded.len()) as u64;
    stream.dict.remove(b"DecodeParms");
    stream
        .dict
        .set("Filter", Object::Name(b"DCTDecode".to_vec()));
    stream.dict.set("Width", i64::from(new_width));
    stream.dict.set("Height", i64::from(new_height));
    stream.dict.set("BitsPerComponent", 8);
    stream.dict.set(
        "ColorSpace",
        Object::Name(if gray {
            b"DeviceGray".to_vec()
        } else {
            b"DeviceRGB".to_vec()
        }),
    );
    stream.set_content(encoded);
    Ok(Outcome::Changed { saved })
}

/// Resize without changing the color model.
fn resize_to(image: &DynamicImage, width: u32, height: u32, gray: bool) -> DynamicImage {
    if image.width() == width && image.height() == height {
        return image.clone();
    }
    if gray {
        DynamicImage::ImageLuma8(image::imageops::resize(
            &image.to_luma8(),
            width,
            height,
            FilterType::Lanczos3,
        ))
    } else {
        DynamicImage::ImageRgb8(image::imageops::resize(
            &image.to_rgb8(),
            width,
            height,
            FilterType::Lanczos3,
        ))
    }
}

/// The filter chain of an image stream the pipeline can decode (`None` when it
/// cannot): no filter, `FlateDecode`, `DCTDecode`, or `FlateDecode` wrapping
/// `DCTDecode`.
fn image_filters(dict: &Dictionary) -> Option<Vec<Vec<u8>>> {
    let names: Vec<Vec<u8>> = match dict.get(b"Filter") {
        Ok(Object::Name(name)) => vec![name.clone()],
        Ok(Object::Array(items)) => {
            let mut names = Vec::with_capacity(items.len());
            for item in items {
                names.push(item.as_name().ok()?.to_vec());
            }
            names
        }
        Ok(_) => return None,
        Err(_) => Vec::new(),
    };
    let decodable = names.len() <= 2
        && names
            .iter()
            .all(|name| matches!(name.as_slice(), b"DCTDecode" | b"FlateDecode"))
        && names
            .iter()
            .filter(|name| name.as_slice() == b"DCTDecode")
            .count()
            <= 1
        && names
            .iter()
            .filter(|name| name.as_slice() == b"FlateDecode")
            .count()
            <= 1;
    decodable.then_some(names)
}

/// Decode the samples of an accepted image stream into a `DynamicImage`.
fn decode_image(
    stream: &Stream,
    filters: &[Vec<u8>],
    width: u32,
    height: u32,
    gray: bool,
) -> Result<DynamicImage, String> {
    let jpeg = filters.iter().any(|name| name.as_slice() == b"DCTDecode");
    // The DCTDecode body is a JPEG stream; a Flate layer in front of it only
    // wraps those bytes.
    let bytes = if jpeg && filters.len() == 1 {
        stream.content.clone()
    } else {
        stream
            .decompressed_content_with_limit(MAX_DECODED_STREAM)
            .map_err(|error| format!("cannot decode: {error}"))?
    };
    if jpeg {
        return image::load_from_memory_with_format(&bytes, ImageFormat::Jpeg)
            .map_err(|error| format!("cannot decode JPEG: {error}"));
    }
    let channels: usize = if gray { 1 } else { 3 };
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(channels))
        .ok_or_else(|| "sample count overflows".to_owned())?;
    if bytes.len() < expected {
        return Err(format!(
            "sample data is {} bytes, expected {expected}",
            bytes.len()
        ));
    }
    let samples = bytes[..expected].to_vec();
    if gray {
        image::GrayImage::from_raw(width, height, samples)
            .map(DynamicImage::ImageLuma8)
            .ok_or_else(|| "cannot build the grayscale image".to_owned())
    } else {
        RgbImage::from_raw(width, height, samples)
            .map(DynamicImage::ImageRgb8)
            .ok_or_else(|| "cannot build the RGB image".to_owned())
    }
}

/// Encode an image as a baseline JPEG.
fn encode_jpeg(image: &DynamicImage, gray: bool, quality: u8) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality);
    let encoded = if gray {
        let luma = image.to_luma8();
        encoder.encode(
            luma.as_raw(),
            luma.width(),
            luma.height(),
            ExtendedColorType::L8,
        )
    } else {
        let rgb = image.to_rgb8();
        encoder.encode(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            ExtendedColorType::Rgb8,
        )
    };
    encoded.map_err(|error| format!("cannot encode JPEG: {error}"))?;
    Ok(out)
}

/// Recompress one stream: re-deflate `FlateDecode` bodies, deflate unfiltered
/// content streams. Returns the bytes saved when the object changed.
fn shrink_stream(stream: &mut Stream) -> Result<Option<u64>, String> {
    let dict = &stream.dict;
    if dict.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Image".as_slice()) {
        return Ok(None);
    }
    if dict.has(b"DecodeParms") || stream.content.len() < MIN_STREAM_BYTES {
        return Ok(None);
    }
    // Font programs and embedded files are already compressed data: a deflate
    // round trip there buys nothing and can corrupt the program.
    if dict.has(b"Length1") || dict.has(b"Length2") || dict.has(b"Length3") {
        return Ok(None);
    }
    if let Ok(subtype) = dict.get(b"Subtype").and_then(Object::as_name)
        && matches!(
            subtype,
            b"Type1C" | b"CIDFontType0C" | b"OpenType" | b"XML" | b"Form"
        )
    {
        return Ok(None);
    }
    let filters: Vec<Vec<u8>> = match dict.get(b"Filter") {
        Ok(Object::Name(name)) => vec![name.clone()],
        Ok(Object::Array(items)) => {
            let mut names = Vec::with_capacity(items.len());
            for item in items {
                match item.as_name() {
                    Ok(name) => names.push(name.to_vec()),
                    Err(_) => return Ok(None),
                }
            }
            names
        }
        Ok(_) => return Ok(None),
        Err(_) => Vec::new(),
    };
    if filters.len() > 1 || filters.iter().any(|name| name.as_slice() != b"FlateDecode") {
        return Ok(None);
    }
    let plain = if filters.is_empty() {
        stream.content.clone()
    } else {
        stream
            .decompressed_content_with_limit(MAX_DECODED_STREAM)
            .map_err(|error| format!("cannot decode: {error}"))?
    };
    if plain.len() < MIN_STREAM_BYTES {
        return Ok(None);
    }
    let old_len = stream.content.len();
    let deflated = zlib(&plain);
    if deflated.len() + MIN_SAVING >= old_len {
        return Ok(None);
    }
    let saved = (old_len - deflated.len()) as u64;
    stream
        .dict
        .set("Filter", Object::Name(b"FlateDecode".to_vec()));
    stream.set_content(deflated);
    Ok(Some(saved))
}

/// Deflate with the best compression level, in the zlib wrapper PDF expects.
fn zlib(data: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    // Writing into a `Vec` cannot fail for a working encoder.
    let _ = encoder.write_all(data);
    encoder.finish().unwrap_or_default()
}

/// Colorspace lookups for image dictionaries: `/DeviceRGB`, `/DeviceGray` and a
/// 3-channel `/ICCBased` are the only ones the pipeline re-encodes.
struct Colorspaces {
    /// ICC streams by object id: `Some(true)` for grayscale, `Some(false)` for
    /// RGB, `None` for a channel count the pipeline does not handle.
    icc: BTreeMap<ObjectId, Option<bool>>,
}

impl Colorspaces {
    fn collect(doc: &Document) -> Self {
        let mut icc = BTreeMap::new();
        for (id, object) in &doc.objects {
            let dict = match object {
                Object::Dictionary(dict) => dict,
                Object::Stream(stream) => &stream.dict,
                _ => continue,
            };
            let channels = dict.get(b"N").and_then(Object::as_i64).ok();
            let gray = dict
                .get(b"Alternate")
                .and_then(Object::as_name)
                .map(|name| name == b"DeviceGray")
                .unwrap_or(false);
            match channels {
                Some(3) => {
                    icc.insert(*id, Some(gray));
                }
                Some(_) => {
                    icc.insert(*id, None);
                }
                None => {}
            }
        }
        Self { icc }
    }

    /// `Some(true)` for grayscale, `Some(false)` for RGB, `None` for anything the
    /// pipeline must not repaint.
    fn channels(&self, colorspace: Option<&Object>) -> Option<bool> {
        match colorspace? {
            Object::Name(name) => match name.as_slice() {
                b"DeviceGray" => Some(true),
                b"DeviceRGB" => Some(false),
                _ => None,
            },
            Object::Reference(id) => self.icc.get(id).copied().flatten(),
            _ => None,
        }
    }
}

/// Drop resource entries no operation of the page refers to, for the categories
/// whose references can be read back from the content stream.
fn prune_unused_resources(doc: &mut Document) -> usize {
    let pages: Vec<ObjectId> = doc.get_pages().values().copied().collect();
    let mut removed = 0;
    for page_id in pages {
        // An annotation's appearance stream may fall back to the page resources.
        let has_annots = doc
            .get_object(page_id)
            .ok()
            .and_then(|object| object.as_dict().ok())
            .and_then(|page| page.get(b"Annots").ok())
            .is_some_and(|annots| !matches!(annots, Object::Array(items) if items.is_empty()));
        if has_annots {
            continue;
        }
        let Ok(content) = doc.get_and_decode_page_content(page_id) else {
            continue;
        };
        let mut used: BTreeSet<Vec<u8>> = BTreeSet::new();
        for operation in &content.operations {
            if !matches!(
                operation.operator.as_str(),
                "Do" | "Tf" | "gs" | "sh" | "BDC" | "DP"
            ) {
                continue;
            }
            if let Some(name) = operation.operands.first().and_then(|o| o.as_name().ok()) {
                used.insert(name.to_vec());
            }
        }
        let Some(resources) = doc
            .get_object_mut(page_id)
            .ok()
            .and_then(|object| object.as_dict_mut().ok())
            .and_then(|page| page.get_mut(b"Resources").ok())
            .and_then(|resources| resources.as_dict_mut().ok())
        else {
            continue;
        };
        for category in ["XObject", "Font", "ExtGState", "Shading", "Properties"] {
            let Some(entries) = resources
                .get_mut(category.as_bytes())
                .ok()
                .and_then(|value| value.as_dict_mut().ok())
            else {
                continue;
            };
            let unused: Vec<Vec<u8>> = entries
                .iter()
                .filter(|(name, _)| !used.contains(name.as_slice()))
                .map(|(name, _)| name.clone())
                .collect();
            for name in unused {
                entries.remove(name.as_slice());
                removed += 1;
            }
        }
    }
    removed
}

/// Remove the XMP metadata stream (`/Metadata`) from the catalog.
fn drop_xmp_metadata(doc: &mut Document) -> usize {
    let Ok(catalog) = doc.catalog_mut() else {
        return 0;
    };
    usize::from(catalog.remove(b"Metadata").is_some())
}

/// Serialize the document to memory: the exact bytes a run would write.
fn save_in_memory(doc: &mut Document, compact_structure: bool) -> Result<Vec<u8>, String> {
    let mut buffer = Vec::new();
    let options = lopdf::SaveOptions::builder()
        .use_object_streams(compact_structure)
        .use_xref_streams(compact_structure)
        .compression_level(9)
        .build();
    doc.save_with_options(&mut buffer, options)
        .map_err(|error| format!("cannot write the PDF: {error}"))?;
    Ok(buffer)
}

/// Write through a sibling temporary file so a failed run leaves no half PDF.
fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let name = path.file_name().map_or_else(
        || "output.pdf".into(),
        |name| name.to_string_lossy().into_owned(),
    );
    let temporary = path.with_file_name(format!(".{name}.symdesk-tmp-{}", std::process::id()));
    fs::write(&temporary, bytes).map_err(|error| format!("{}: {error}", temporary.display()))?;
    fs::rename(&temporary, path).map_err(|error| {
        let _ = fs::remove_file(&temporary);
        format!("{}: {error}", path.display())
    })
}

/// Whether `path` starts with the PDF signature.
fn is_pdf(path: &Path) -> Result<bool, String> {
    use std::io::Read;
    let mut header = [0_u8; 5];
    let mut file = fs::File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let read = file
        .read(&mut header)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(read == 5 && &header == b"%PDF-")
}

/// Whether two paths name the same file, whether or not the output exists yet.
fn same_file(input: &Path, output: &Path) -> bool {
    if let (Ok(left), Ok(right)) = (fs::canonicalize(input), fs::canonicalize(output)) {
        return left == right;
    }
    let absolute = |path: &Path| -> Option<PathBuf> {
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty());
        let parent = fs::canonicalize(parent.unwrap_or_else(|| Path::new("."))).ok()?;
        Some(parent.join(path.file_name()?))
    };
    match (absolute(input), absolute(output)) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}
