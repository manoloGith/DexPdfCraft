//! LiteOCR: interfaz gráfica portable para hacer OCR a PDF e imágenes con LiteParse.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod docx_layout;
mod download;
mod fonts;
mod gui;
mod office;
mod paths;
mod pdf_ocr;
mod pipeline;
mod raster;
mod tables;

use std::path::PathBuf;

use download::LANGUAGES;
use paths::DataDirs;
use pipeline::{Engine, Outputs, Settings};

fn main() {
    let dirs = DataDirs::resolve();
    let _ = dirs.ensure();
    // Antes de crear hilos: LiteParse lee estas variables para encontrar los modelos.
    // SAFETY: todavía no hay otros hilos.
    unsafe {
        std::env::set_var("LITEPARSE_MODEL_DIR", &dirs.models);
        std::env::set_var("TESSDATA_PREFIX", &dirs.tessdata);
    }

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--cli") {
        std::process::exit(cli(&dirs, &args[1..]));
    }

    // Archivos pasados al ejecutable (arrastrarlos sobre el .exe o «Abrir con»).
    let initial: Vec<PathBuf> = args.iter().map(PathBuf::from).filter(|p| p.exists()).collect();
    if let Err(e) = gui::run(dirs, initial) {
        eprintln!("No se pudo abrir la ventana: {e}");
        std::process::exit(1);
    }
}

/// Modo sin ventana: `liteocr --cli [--descargar] [--tesseract] [--formatos pdf,diseno,docx,xlsx,md,txt]
/// [--salida DIR] archivos...`
fn cli(dirs: &DataDirs, args: &[String]) -> i32 {
    let rt = tokio::runtime::Runtime::new().expect("tokio");
    let mut engine = if download::ocria_installed().is_some() { Engine::OcriaNano } else { Engine::Tesseract };
    let mut outputs = Outputs { pdf: true, docx_layout: true, docx: false, xlsx: true, markdown: false, text: false };
    let mut out_dir = None;
    let mut files = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--descargar" => {
                for (code, _) in LANGUAGES {
                    if !download::tessdata_installed(dirs, code) {
                        eprintln!("Descargando {code}.traineddata…");
                        if let Err(e) = download::download_tessdata(dirs, code, &mut |_, _| {}) {
                            eprintln!("ERROR: {e}");
                            return 2;
                        }
                    }
                }
                if download::ocria_installed().is_none() {
                    eprintln!("Descargando OCRia-nano…");
                    if let Err(e) = rt.block_on(download::pull_ocria(None)) {
                        eprintln!("ERROR: OCRia-nano: {e}");
                        return 2;
                    }
                    engine = Engine::OcriaNano;
                }
            }
            "--bloques" => {
                // Depuración: bloques de diseño de LiteParse en JSON.
                let f = it.next().cloned().unwrap_or_default();
                let tess = dirs.tessdata.to_string_lossy().into_owned();
                match rt.block_on(pipeline::debug_blocks(std::path::Path::new(&f), engine, &tess)) {
                    Ok(j) => println!("{j}"),
                    Err(e) => eprintln!("ERROR: {e}"),
                }
                return 0;
            }
            "--tablas" => {
                // Depuración: tablas detectadas (con las que siguen tras un salto de página).
                let f = PathBuf::from(it.next().cloned().unwrap_or_default());
                let s = Settings {
                    engine,
                    languages: LANGUAGES.iter().map(|(c, _)| c.to_string()).collect(),
                    tessdata: dirs.tessdata.clone(),
                    dpi: None,
                    outputs: Outputs { pdf: false, docx_layout: false, docx: false, xlsx: false, markdown: false, text: false },
                    out_dir: None,
                    password: None,
                };
                match rt.block_on(pipeline::process(&f, &s)) {
                    Ok(rep) => {
                        for (i, t) in rep.analysis.tables.iter().enumerate() {
                            let pages: Vec<String> = rep
                                .analysis
                                .pages
                                .iter()
                                .enumerate()
                                .filter(|(_, p)| p.boxes.iter().any(|(_, j)| *j == i))
                                .map(|(k, _)| (k + 1).to_string())
                                .collect();
                            println!("## Tabla {} (pág. {})\n\n{}\n", i + 1, pages.join(", "), t.markdown());
                        }
                    }
                    Err(e) => eprintln!("ERROR: {e}"),
                }
                return 0;
            }
            "--tesseract" => engine = Engine::Tesseract,
            "--ocria" => engine = Engine::OcriaNano,
            "--salida" => out_dir = it.next().map(PathBuf::from),
            "--formatos" => {
                let f = it.next().cloned().unwrap_or_default();
                let has = |x: &str| f.split(',').any(|p| p.trim().eq_ignore_ascii_case(x));
                outputs = Outputs { pdf: has("pdf"), docx_layout: has("diseno") || has("diseño"), docx: has("docx"), xlsx: has("xlsx"), markdown: has("md"), text: has("txt") };
            }
            other => files.push(PathBuf::from(other)),
        }
    }
    let settings = Settings {
        engine,
        languages: LANGUAGES.iter().map(|(c, _)| c.to_string()).collect(),
        tessdata: dirs.tessdata.clone(),
        dpi: None,
        outputs,
        out_dir,
        password: None,
    };
    let mut code = 0;
    for f in files {
        match rt.block_on(pipeline::process(&f, &settings)) {
            Ok(rep) => println!(
                "OK: {}: {} pág., {} fragmentos OCR -> {}",
                f.display(),
                rep.pages,
                rep.ocr_items,
                rep.written.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")
            ),
            Err(e) => {
                eprintln!("ERROR: {}: {e}", f.display());
                code = 1;
            }
        }
    }
    code
}

