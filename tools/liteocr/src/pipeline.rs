//! Procesa un archivo: OCR con LiteParse y escritura de los formatos elegidos.

use std::path::{Path, PathBuf};

use liteparse::config::{LiteParseConfig, OcrBackend, OutputFormat};
use liteparse::parser::LiteParse;
use liteparse::types::PdfInput;

use crate::{office, pdf_ocr};

pub const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "tif", "tiff", "bmp", "gif", "webp"];

pub fn is_supported(path: &Path) -> bool {
    let ext = extension(path);
    ext == "pdf" || IMAGE_EXTENSIONS.contains(&ext.as_str())
}

fn extension(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    OcriaNano,
    Tesseract,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outputs {
    pub pdf: bool,
    pub docx: bool,
    pub xlsx: bool,
    pub markdown: bool,
    pub text: bool,
}

impl Outputs {
    pub fn any(&self) -> bool {
        self.pdf || self.docx || self.xlsx || self.markdown || self.text
    }
}

#[derive(Debug, Clone)]
pub struct Settings {
    pub engine: Engine,
    /// Idiomas de Tesseract, p. ej. `["spa", "eng"]`.
    pub languages: Vec<String>,
    pub tessdata: PathBuf,
    /// `None`: la resolución que elige LiteParse (250 ppp con OCRia-nano, 150 con Tesseract).
    pub dpi: Option<f32>,
    pub outputs: Outputs,
    /// `None`: junto al archivo original.
    pub out_dir: Option<PathBuf>,
    pub password: Option<String>,
}

pub struct FileReport {
    pub written: Vec<PathBuf>,
    pub pages: usize,
    pub ocr_items: usize,
}

pub async fn process(input: &Path, s: &Settings) -> Result<FileReport, String> {
    let data = std::fs::read(input).map_err(|e| format!("no se pudo leer: {e}"))?;
    let pdf = if extension(input) == "pdf" {
        data
    } else {
        // La imagen se convierte en un PDF de una página a su tamaño físico; el OCR y la capa de
        // texto se hacen sobre ese PDF.
        liteparse::image_pdf::image_to_pdf(data, false).map_err(|e| format!("imagen no válida: {e}"))?
    };

    let config = LiteParseConfig {
        ocr_enabled: true,
        ocr_backend: Some(match s.engine {
            Engine::OcriaNano => OcrBackend::OcriaNano,
            Engine::Tesseract => OcrBackend::Tesseract,
        }),
        ocr_language: if s.languages.is_empty() { "spa+eng".into() } else { s.languages.join("+") },
        tessdata_path: Some(s.tessdata.to_string_lossy().into_owned()),
        dpi: s.dpi,
        output_format: OutputFormat::Markdown,
        password: s.password.clone(),
        quiet: true,
        ..Default::default()
    };
    let result = LiteParse::new(config)
        .parse_input(PdfInput::Bytes(pdf.clone()))
        .await
        .map_err(|e| e.to_string())?;

    let out_dir = match &s.out_dir {
        Some(d) => d.clone(),
        None => input.parent().map(Path::to_path_buf).unwrap_or_default(),
    };
    std::fs::create_dir_all(&out_dir).map_err(|e| format!("no se pudo crear {}: {e}", out_dir.display()))?;
    let stem = input
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "documento".into());
    let target = |ext: &str| out_dir.join(format!("{stem}_ocr.{ext}"));

    let pages_md: Vec<String> = result.pages.iter().map(|p| p.markdown.clone()).collect();
    let ocr_items = result
        .pages
        .iter()
        .flat_map(|p| &p.text_items)
        .filter(|i| i.confidence.is_some())
        .count();
    let mut written = Vec::new();

    if s.outputs.pdf {
        let p = target("pdf");
        pdf_ocr::write_searchable_pdf(&pdf, &result.pages, &p)?;
        written.push(p);
    }
    if s.outputs.docx {
        let p = target("docx");
        office::write_docx(&pages_md, &p)?;
        written.push(p);
    }
    if s.outputs.xlsx {
        let p = target("xlsx");
        office::write_xlsx(&pages_md, &p)?;
        written.push(p);
    }
    if s.outputs.markdown {
        let p = target("md");
        std::fs::write(&p, pages_md.join("\n\n---\n\n")).map_err(|e| e.to_string())?;
        written.push(p);
    }
    if s.outputs.text {
        let p = target("txt");
        let text: Vec<&str> = result.pages.iter().map(|p| p.text.as_str()).collect();
        std::fs::write(&p, text.join("\n\u{c}\n")).map_err(|e| e.to_string())?;
        written.push(p);
    }

    Ok(FileReport { written, pages: result.pages.len(), ocr_items })
}
