//! Procesa un archivo: OCR con LiteParse y escritura de los formatos elegidos.

use std::path::{Path, PathBuf};

use liteparse::config::{LiteParseConfig, OcrBackend, OutputFormat};
use liteparse::parser::LiteParse;
use liteparse::types::PdfInput;

use crate::raster::Bx;
use crate::tables::{self, Grid};
use crate::{docx_layout, office, pdf_ocr};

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
    /// Word que reproduce la distribución de cada página (columnas, posiciones, tablas, imágenes)
    pub docx_layout: bool,
    pub docx: bool,
    pub xlsx: bool,
    pub markdown: bool,
    pub text: bool,
}

impl Outputs {
    pub fn any(&self) -> bool {
        self.pdf || self.docx_layout || self.docx || self.xlsx || self.markdown || self.text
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
    pub analysis: Analysis,
}

/// Tablas encontradas, para el visor: dónde está cada trozo y la tabla completa a la que
/// pertenece (una tabla que sigue tras un salto de página es una sola).
#[derive(Debug, Clone, Default)]
pub struct Analysis {
    pub pages: Vec<PageTables>,
    pub tables: Vec<Grid>,
    /// páginas analizadas (palabras y bloques), para buscar tablas en un recuadro
    pub parsed: Vec<liteparse::types::ParsedPage>,
}

#[derive(Debug, Clone, Default)]
pub struct PageTables {
    pub width: f32,
    pub height: f32,
    /// caja del trozo en la página (pt) e índice en `Analysis::tables`
    pub boxes: Vec<(Bx, usize)>,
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
        // Bloques con su posición: para las tablas (visor y exportación) y para el Word con
        // diseño, que además usa los encabezados/pies y la imagen de cada página (para recortar
        // logotipos, sellos y fotos y medir el texto escaneado).
        extract_blocks: true,
        keep_headers_footers: s.outputs.docx_layout,
        extract_screenshots: s.outputs.docx_layout,
        ..Default::default()
    };
    let mut result = LiteParse::new(config)
        .parse_input(PdfInput::Bytes(pdf.clone()))
        .await
        .map_err(|e| e.to_string())?;

    // Tablas sin bordes y tablas que continúan en la página siguiente.
    for p in &mut result.pages {
        tables::improve_page(p);
    }
    let logical = tables::logical_tables(&result.pages);
    let mut analysis = Analysis {
        pages: result
            .pages
            .iter()
            .map(|p| PageTables { width: p.page_width, height: p.page_height, boxes: Vec::new() })
            .collect(),
        tables: logical.iter().map(|t| t.grid.clone()).collect(),
        parsed: Vec::new(),
    };
    for (ti, t) in logical.iter().enumerate() {
        for &(pi, bi) in &t.parts {
            let bb = result.pages[pi].blocks.as_ref().and_then(|b| b.get(bi)).and_then(|b| b.bbox.as_ref());
            if let Some(bb) = bb {
                analysis.pages[pi].boxes.push((Bx::new(bb.x, bb.y, bb.width, bb.height), ti));
            }
        }
    }
    let ocr_items = result
        .pages
        .iter()
        .flat_map(|p| &p.text_items)
        .filter(|i| i.confidence.is_some())
        .count();
    analysis.parsed = result.pages.clone();
    if !s.outputs.any() {
        // Solo análisis (para el visor).
        return Ok(FileReport { written: Vec::new(), pages: result.pages.len(), ocr_items, analysis });
    }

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
    let mut written = Vec::new();

    if s.outputs.pdf {
        let p = target("pdf");
        pdf_ocr::write_searchable_pdf(&pdf, &result.pages, &p)?;
        written.push(p);
    }
    if s.outputs.docx_layout {
        let p = out_dir.join(format!("{stem}_diseño.docx"));
        let shots: Vec<Option<Vec<u8>>> = result
            .pages
            .iter()
            .map(|pg| {
                result
                    .screenshots
                    .iter()
                    .find(|sh| sh.page_num as usize == pg.page_number)
                    .map(|sh| sh.image_bytes.clone())
            })
            .collect();
        docx_layout::write_layout_docx(&result.pages, &shots, &p)?;
        written.push(p);
    }
    if s.outputs.docx {
        let p = target("docx");
        office::write_docx(&pages_md, &p)?;
        written.push(p);
    }
    if s.outputs.xlsx {
        let p = target("xlsx");
        office::write_xlsx(&pages_md, Some(&analysis.tables), &p)?;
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

    Ok(FileReport { written, pages: result.pages.len(), ocr_items, analysis })
}

/// Depuración: los bloques de diseño de cada página, en JSON.
pub async fn debug_blocks(input: &Path, engine: Engine, tessdata: &str) -> Result<String, String> {
    let data = std::fs::read(input).map_err(|e| e.to_string())?;
    let config = LiteParseConfig {
        ocr_backend: Some(match engine {
            Engine::OcriaNano => OcrBackend::OcriaNano,
            Engine::Tesseract => OcrBackend::Tesseract,
        }),
        ocr_language: "spa+eng".into(),
        tessdata_path: Some(tessdata.into()),
        output_format: OutputFormat::Markdown,
        extract_blocks: true,
        keep_headers_footers: true,
        quiet: true,
        ..Default::default()
    };
    let mut r = LiteParse::new(config).parse_input(PdfInput::Bytes(data)).await.map_err(|e| e.to_string())?;
    if std::env::var_os("LITEOCR_SIN_TABLAS").is_none() {
        for p in &mut r.pages {
            tables::improve_page(p);
        }
    }
    let pages: Vec<serde_json::Value> = r
        .pages
        .iter()
        .map(|p| {
            serde_json::json!({
                "page": p.page_number, "w": p.page_width, "h": p.page_height,
                "blocks": p.blocks,
                "items": p.text_items.iter().map(|t| serde_json::json!({
                    "t": t.text, "x": t.x, "y": t.y, "w": t.width, "h": t.height,
                    "font": t.font_name, "size": t.font_size, "weight": t.font_weight,
                    "flags": t.font_flags, "color": t.fill_color, "conf": t.confidence,
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    serde_json::to_string_pretty(&pages).map_err(|e| e.to_string())
}
