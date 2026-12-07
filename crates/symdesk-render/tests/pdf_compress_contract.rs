//! `symdesk pdf compress` (desktop#1408): size reduction for images, and the
//! promise that text, links and form fields survive every preset.
//!
//! Every PDF here is generated in the test: no binary fixture is committed.
use std::{
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use image::{ExtendedColorType, RgbImage};
use lopdf::{Dictionary, Document, Object, Stream, dictionary};
use symdesk_render::compress::{Preset, compress};

struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "symdesk-pdf-compress-{name}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&root).expect("sandbox");
        Self { root }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// A pseudo-random but deterministic photo-like image, JPEG-encoded at high
/// quality: exactly the kind of embedded photo the pipeline exists for.
fn noisy_jpeg(width: u32, height: u32) -> Vec<u8> {
    let mut image = RgbImage::new(width, height);
    let mut state = 0x2545_F491_u32;
    for (x, y, pixel) in image.enumerate_pixels_mut() {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let noise = (state >> 24) as u8;
        let red = (x * 255 / width.max(1)) as u8;
        let green = (y * 255 / height.max(1)) as u8;
        *pixel = image::Rgb([
            red.wrapping_add(noise & 0x3f),
            green.wrapping_add(noise & 0x3f),
            noise.wrapping_add(((x + y) & 0x1f) as u8),
        ]);
    }
    let mut jpeg = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 96);
    encoder
        .encode(
            image.as_raw(),
            image.width(),
            image.height(),
            ExtendedColorType::Rgb8,
        )
        .expect("encode JPEG");
    jpeg
}

fn content_stream(content: Vec<u8>) -> Stream {
    Stream::new(dictionary! {}, content)
}

/// Build and write an image-heavy one-page PDF. Returns the path and the JPEG
/// bytes it embedded.
fn image_pdf(path: &Path, width: u32, height: u32) -> Vec<u8> {
    let jpeg = noisy_jpeg(width, height);
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let image_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => i64::from(width),
            "Height" => i64::from(height),
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
            "Filter" => "DCTDecode",
        },
        jpeg.clone(),
    ));
    let content = b"q 595 0 0 842 0 0 cm /Im0 Do Q".to_vec();
    let content_id = doc.add_object(content_stream(content));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
        "Resources" => dictionary! {
            "XObject" => dictionary! { "Im0" => image_id },
        },
        "Contents" => content_id,
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Count" => 1,
            "Kids" => vec![page_id.into()],
        }),
    );
    let catalog = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", Object::Reference(catalog));
    doc.save(path).expect("write the image PDF");
    jpeg
}

/// Build a text + vector page with a link annotation and one text form field.
fn text_pdf(path: &Path) {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let content =
        b"BT /F1 24 Tf 72 760 Td (Hello PDF) Tj ET\n0 0 1 RG 2 w 72 200 451 120 re S".to_vec();
    let content_id = doc.add_object(content_stream(content));
    let link = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Link",
        "Rect" => vec![72.into(), 760.into(), 260.into(), 792.into()],
        "Border" => vec![0.into(), 0.into(), 0.into()],
        "A" => dictionary! {
            "Type" => "Action",
            "S" => "URI",
            "URI" => Object::string_literal("https://example.com/symdesk"),
        },
    });
    let field = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Tx",
        "T" => Object::string_literal("customer_name"),
        "Rect" => vec![72.into(), 650.into(), 300.into(), 675.into()],
        "F" => 4,
        "DA" => Object::string_literal("/Helv 12 Tf 0 g"),
        "V" => Object::string_literal("Alice"),
    });
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
        "Contents" => content_id,
        "Annots" => vec![link.into(), field.into()],
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Count" => 1,
            "Kids" => vec![page_id.into()],
        }),
    );
    let outlines = doc.new_object_id();
    let item = doc.add_object(dictionary! {
        "Title" => Object::string_literal("Chapter one"),
        "Parent" => outlines,
        "Dest" => vec![page_id.into(), Object::Name(b"Fit".to_vec())],
    });
    doc.objects.insert(
        outlines,
        Object::Dictionary(dictionary! {
            "Type" => "Outlines",
            "First" => item,
            "Last" => item,
            "Count" => 1,
        }),
    );
    let catalog = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "AcroForm" => dictionary! { "Fields" => vec![field.into()] },
        "Outlines" => outlines,
        "PageMode" => "UseOutlines",
    });
    doc.trailer.set("Root", Object::Reference(catalog));
    doc.save(path).expect("write the text PDF");
}

fn load(path: &Path) -> Document {
    Document::load(path).expect("the output is a readable PDF")
}

/// The dictionary an object directly is, or the one a reference names.
fn dict_of<'a>(doc: &'a Document, value: &'a Object) -> Option<&'a Dictionary> {
    match value {
        Object::Dictionary(dict) => Some(dict),
        Object::Reference(id) => doc.get_object(*id).ok().and_then(|o| o.as_dict().ok()),
        _ => None,
    }
}

fn image_streams(doc: &Document) -> Vec<&Stream> {
    doc.objects
        .values()
        .filter_map(|object| {
            let stream = object.as_stream().ok()?;
            (stream.dict.get(b"Subtype").and_then(Object::as_name).ok()
                == Some(b"Image".as_slice()))
            .then_some(stream)
        })
        .collect()
}

#[test]
fn standard_downsamples_and_shrinks_an_oversized_photo() {
    let sandbox = Sandbox::new("image-standard");
    let input = sandbox.path("photo.pdf");
    let output = sandbox.path("photo-small.pdf");
    image_pdf(&input, 2000, 1500);
    let original = fs::metadata(&input).expect("input").len();

    let report = compress(&input, &output, Preset::Standard, false, false).expect("compress");
    assert_eq!(report.original_bytes, original);
    assert_eq!(
        report.output_bytes,
        fs::metadata(&output).expect("output").len()
    );
    assert!(report.is_smaller(), "{report:?}");
    assert_eq!(report.images.changed, 1, "{report:?}");
    assert!(report.saved_bytes > 0);
    assert!(report.saved_percent() > 10.0, "{report:?}");

    let compressed = load(&output);
    let images = image_streams(&compressed);
    assert_eq!(images.len(), 1);
    assert_eq!(
        images[0].dict.get(b"Filter").and_then(Object::as_name).ok(),
        Some(b"DCTDecode".as_slice())
    );
    let width = images[0]
        .dict
        .get(b"Width")
        .and_then(Object::as_i64)
        .expect("width");
    assert!(width <= 1600, "2000 px was not downsampled: {width}");
}

#[test]
fn every_preset_reduces_the_same_photo_and_the_strong_one_most() {
    let sandbox = Sandbox::new("image-presets");
    let input = sandbox.path("photo.pdf");
    image_pdf(&input, 3000, 2000);
    let original = fs::metadata(&input).expect("input").len();
    let mut sizes = Vec::new();
    for preset in Preset::ALL {
        let output = sandbox.path(&format!("photo-{}.pdf", preset.name()));
        let report = compress(&input, &output, preset, false, false).expect("compress");
        assert_eq!(report.preset, preset.name());
        assert!(
            report.output_bytes < original,
            "{preset:?}: {} not smaller than {original}",
            report.output_bytes
        );
        sizes.push(report.output_bytes);
        println!(
            "{}: {} -> {} bytes ({:.1} % smaller)",
            preset.name(),
            report.original_bytes,
            report.output_bytes,
            100.0 - (report.output_bytes as f64 / report.original_bytes as f64 * 100.0)
        );
    }
    assert!(
        sizes[2] < sizes[1] && sizes[1] < sizes[0],
        "presets are not ordered: {sizes:?}"
    );
}

#[test]
fn light_keeps_the_embedded_jpeg_untouched() {
    let sandbox = Sandbox::new("image-light");
    let input = sandbox.path("photo.pdf");
    let output = sandbox.path("photo-light.pdf");
    let jpeg = image_pdf(&input, 900, 700);

    let report = compress(&input, &output, Preset::Light, false, false).expect("compress");
    assert_eq!(report.images.changed, 0, "{report:?}");
    let compressed = load(&output);
    let images = image_streams(&compressed);
    assert_eq!(images.len(), 1);
    assert_eq!(
        images[0].content, jpeg,
        "light must not re-encode an image that is already within its target"
    );
}

#[test]
fn text_links_and_form_fields_survive_every_preset() {
    for preset in Preset::ALL {
        let sandbox = Sandbox::new(&format!("text-{}", preset.name()));
        let input = sandbox.path("text.pdf");
        let output = sandbox.path("text-small.pdf");
        text_pdf(&input);
        let before = load(&input);
        let expected_text = before.extract_text(&[1]).expect("text");

        compress(&input, &output, preset, false, false).expect("compress");
        let after = load(&output);

        assert_eq!(after.get_pages().len(), 1);
        assert_eq!(after.extract_text(&[1]).expect("text"), expected_text);
        assert!(
            expected_text.contains("Hello PDF"),
            "unexpected text: {expected_text:?}"
        );

        let links: Vec<&Dictionary> = after
            .objects
            .values()
            .filter_map(|object| object.as_dict().ok())
            .filter(|dict| {
                dict.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Link".as_slice())
            })
            .collect();
        assert_eq!(links.len(), 1, "{preset:?}: the link annotation is gone");
        let uri = links[0]
            .get(b"A")
            .and_then(Object::as_dict)
            .and_then(|action| action.get(b"URI"))
            .and_then(Object::as_str)
            .expect("link target");
        assert_eq!(uri, b"https://example.com/symdesk");

        let form = after
            .catalog()
            .and_then(|catalog| catalog.get(b"AcroForm"))
            .and_then(Object::as_dict)
            .expect("AcroForm");
        let fields = form
            .get(b"Fields")
            .and_then(Object::as_array)
            .expect("fields");
        assert_eq!(fields.len(), 1, "{preset:?}: the form field is gone");
        let field = after
            .get_object(fields[0].as_reference().expect("field reference"))
            .and_then(Object::as_dict)
            .expect("field");
        assert_eq!(
            field.get(b"T").and_then(Object::as_str).expect("name"),
            b"customer_name"
        );

        let page = after.get_pages().into_values().next().expect("page");
        let page = after
            .get_object(page)
            .and_then(Object::as_dict)
            .expect("page");
        assert_eq!(
            page.get(b"MediaBox")
                .and_then(Object::as_array)
                .expect("media box")
                .len(),
            4
        );

        // The outline tree and its destination survive too.
        let outlines = after
            .catalog()
            .ok()
            .and_then(|catalog| catalog.get(b"Outlines").ok())
            .and_then(|value| dict_of(&after, value))
            .expect("Outlines");
        let first = outlines
            .get(b"First")
            .ok()
            .and_then(|value| dict_of(&after, value))
            .expect("first outline item");
        assert_eq!(
            first.get(b"Title").and_then(Object::as_str).expect("title"),
            b"Chapter one"
        );
        assert_eq!(
            first
                .get(b"Dest")
                .and_then(Object::as_array)
                .expect("destination")
                .len(),
            2
        );
    }
}

#[test]
fn a_dry_run_reports_the_measured_size_and_writes_nothing() {
    let sandbox = Sandbox::new("dry-run");
    let input = sandbox.path("photo.pdf");
    let output = sandbox.path("never-written.pdf");
    image_pdf(&input, 2000, 1500);
    let original = fs::read(&input).expect("input bytes");

    let report = compress(&input, &output, Preset::Standard, true, false).expect("dry run");
    assert!(report.dry_run);
    assert!(report.is_smaller(), "{report:?}");
    assert!(!output.exists(), "a dry run created the output file");
    assert_eq!(fs::read(&input).expect("input bytes"), original);

    // The prediction is the size the real run produces.
    let written = compress(&input, &output, Preset::Standard, false, false).expect("compress");
    assert_eq!(written.output_bytes, report.output_bytes);
    assert_eq!(report.images.changed, written.images.changed);
}

#[test]
fn an_existing_output_is_refused_until_forced() {
    let sandbox = Sandbox::new("overwrite");
    let input = sandbox.path("photo.pdf");
    let output = sandbox.path("existing.pdf");
    image_pdf(&input, 1200, 900);
    fs::write(&output, b"do not touch").expect("sentinel");

    let error = compress(&input, &output, Preset::Standard, false, false)
        .expect_err("an existing output must be refused");
    assert!(error.contains("already exists"), "{error}");
    assert!(error.contains("--force"), "{error}");
    assert_eq!(fs::read(&output).expect("sentinel"), b"do not touch");

    let report = compress(&input, &output, Preset::Standard, false, true).expect("forced");
    assert!(report.output_bytes > 0);
    assert_ne!(fs::read(&output).expect("output"), b"do not touch");
    assert!(load(&output).get_pages().len() == 1);
}

#[test]
fn writing_over_the_input_is_always_refused() {
    let sandbox = Sandbox::new("in-place");
    let input = sandbox.path("photo.pdf");
    image_pdf(&input, 600, 400);
    let original = fs::read(&input).expect("input bytes");

    let error = compress(&input, &input, Preset::Standard, false, true)
        .expect_err("in-place compression must be refused");
    assert!(error.contains("refusing to overwrite the input"), "{error}");
    assert_eq!(fs::read(&input).expect("input bytes"), original);
}

#[test]
fn a_non_pdf_input_is_refused() {
    let sandbox = Sandbox::new("not-pdf");
    let input = sandbox.path("notes.txt");
    fs::write(&input, b"plain text").expect("input");
    let error = compress(
        &input,
        &sandbox.path("out.pdf"),
        Preset::Standard,
        false,
        false,
    )
    .expect_err("a non-PDF must be refused");
    assert!(error.contains("not a PDF"), "{error}");
}

#[test]
fn presets_parse_by_name_and_nothing_else() {
    assert_eq!(Preset::parse("light"), Some(Preset::Light));
    assert_eq!(Preset::parse("standard"), Some(Preset::Standard));
    assert_eq!(Preset::parse("strong"), Some(Preset::Strong));
    assert_eq!(Preset::parse("maximum"), None);
    for preset in Preset::ALL {
        assert_eq!(Preset::parse(preset.name()), Some(preset));
    }
}
