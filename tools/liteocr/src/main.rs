//! LiteOCR: interfaz gráfica portable para hacer OCR a PDF e imágenes con LiteParse.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod docx_layout;
mod download;
mod fonts;
mod raster;
mod office;
mod paths;
mod pdf_ocr;
mod pipeline;

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Instant;

use eframe::egui;

use download::LANGUAGES;
use paths::DataDirs;
use pipeline::{Engine, Outputs, Settings};

fn main() -> eframe::Result {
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

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("LiteOCR")
            .with_inner_size([900.0, 680.0])
            .with_min_inner_size([640.0, 480.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native("LiteOCR", options, Box::new(|cc| Ok(Box::new(App::new(cc, dirs)))))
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

enum Msg {
    Log(String),
    DownloadProgress(String, u64, Option<u64>),
    DownloadDone(Result<String, String>),
    FileStarted(usize),
    FileDone(usize, Result<String, String>),
    JobDone,
}

#[derive(Clone, Copy, PartialEq)]
enum Status {
    Pending,
    Running,
    Done,
    Failed,
}

struct FileEntry {
    path: PathBuf,
    status: Status,
    detail: String,
}

struct App {
    dirs: DataDirs,
    runtime: tokio::runtime::Runtime,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,

    files: Vec<FileEntry>,
    engine: Engine,
    langs: Vec<bool>,
    custom_dpi: bool,
    dpi: f32,
    outputs: Outputs,
    out_dir: Option<PathBuf>,
    password: String,

    tess_ok: Vec<bool>,
    ocria_version: Option<String>,
    downloading: Option<(String, u64, Option<u64>)>,
    busy: bool,
    started: Option<Instant>,
    log: Vec<String>,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, dirs: DataDirs) -> Self {
        cc.egui_ctx.set_zoom_factor(1.1);
        let (tx, rx) = channel();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio");
        let mut app = App {
            runtime,
            tx,
            rx,
            files: Vec::new(),
            engine: Engine::Tesseract,
            langs: vec![true; LANGUAGES.len()],
            custom_dpi: false,
            dpi: 300.0,
            outputs: Outputs { pdf: true, docx_layout: false, docx: false, xlsx: false, markdown: false, text: false },
            out_dir: None,
            password: String::new(),
            tess_ok: Vec::new(),
            ocria_version: None,
            downloading: None,
            busy: false,
            started: None,
            log: vec![format!("Carpeta de datos: {}", dirs.root.display())],
            dirs,
        };
        app.refresh_status();
        // Archivos pasados al ejecutable (arrastrarlos sobre el .exe o «Abrir con»).
        app.add_paths(std::env::args_os().skip(1).map(PathBuf::from).filter(|p| p.exists()));
        if app.ocria_version.is_some() {
            app.engine = Engine::OcriaNano;
        }
        app
    }

    fn refresh_status(&mut self) {
        self.tess_ok = LANGUAGES.iter().map(|(c, _)| download::tessdata_installed(&self.dirs, c)).collect();
        self.ocria_version = download::ocria_installed();
    }

    fn all_installed(&self) -> bool {
        self.tess_ok.iter().all(|x| *x) && self.ocria_version.is_some()
    }

    /// Descarga lo que falte: idiomas de Tesseract y, si `ocria`, OCRia-nano.
    fn start_download(&mut self, ocria_from: Option<PathBuf>, ocria: bool) {
        if self.downloading.is_some() {
            return;
        }
        self.downloading = Some(("Preparando…".into(), 0, None));
        let tx = self.tx.clone();
        let missing: Vec<&'static str> = LANGUAGES
            .iter()
            .zip(&self.tess_ok)
            .filter(|(_, ok)| !**ok)
            .map(|((c, _), _)| *c)
            .collect();
        let need_ocria = ocria && (self.ocria_version.is_none() || ocria_from.is_some());
        let tessdata = self.dirs.tessdata.clone();
        let models = self.dirs.models.clone();
        let root = self.dirs.root.clone();
        let handle = self.runtime.handle().clone();
        std::thread::spawn(move || {
            let dirs = DataDirs { root, tessdata, models };
            let mut errors = Vec::new();
            for code in missing {
                let label = format!("Tesseract: {code}.traineddata");
                let _ = tx.send(Msg::Log(format!("Descargando {label}…")));
                let mut last = 0u64;
                let r = download::download_tessdata(&dirs, code, &mut |done, total| {
                    if done - last > 256 * 1024 || Some(done) == total {
                        last = done;
                        let _ = tx.send(Msg::DownloadProgress(label.clone(), done, total));
                    }
                });
                match r {
                    Ok(()) => {
                        let _ = tx.send(Msg::Log(format!("OK: {label}")));
                    }
                    Err(e) => errors.push(format!("{label}: {e}")),
                }
            }
            if need_ocria {
                let what = if ocria_from.is_some() { "Instalando OCRia-nano desde la carpeta…" } else { "Descargando OCRia-nano (modelos + ONNX Runtime, unos 70 MB)…" };
                let _ = tx.send(Msg::Log(what.into()));
                let _ = tx.send(Msg::DownloadProgress(what.into(), 0, None));
                match handle.block_on(download::pull_ocria(ocria_from)) {
                    Ok(dir) => {
                        let _ = tx.send(Msg::Log(format!("OK: OCRia-nano instalado en {}", dir.display())));
                    }
                    Err(e) => errors.push(format!("OCRia-nano: {e}")),
                }
            }
            let _ = tx.send(Msg::DownloadDone(if errors.is_empty() {
                Ok("Descargas completadas".into())
            } else {
                Err(errors.join("\n"))
            }));
        });
    }

    fn selected_langs(&self) -> Vec<String> {
        LANGUAGES
            .iter()
            .zip(&self.langs)
            .filter(|(_, on)| **on)
            .map(|((c, _), _)| c.to_string())
            .collect()
    }

    fn can_run(&self) -> Result<(), String> {
        if self.busy {
            return Err("Ya hay un trabajo en curso".into());
        }
        if self.downloading.is_some() {
            return Err("Espera a que terminen las descargas".into());
        }
        if !self.files.iter().any(|f| f.status != Status::Done) {
            return Err("Añade archivos PDF o imágenes".into());
        }
        if !self.outputs.any() {
            return Err("Elige al menos un formato de salida".into());
        }
        match self.engine {
            Engine::OcriaNano if self.ocria_version.is_none() => Err("Descarga antes OCRia-nano".into()),
            Engine::Tesseract => {
                let langs = self.selected_langs();
                if langs.is_empty() {
                    return Err("Elige al menos un idioma".into());
                }
                for (i, (c, name)) in LANGUAGES.iter().enumerate() {
                    if self.langs[i] && !self.tess_ok[i] {
                        return Err(format!("Descarga antes el idioma {name} ({c})"));
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn start_job(&mut self) {
        if self.can_run().is_err() {
            return;
        }
        let settings = Settings {
            engine: self.engine,
            languages: self.selected_langs(),
            tessdata: self.dirs.tessdata.clone(),
            dpi: self.custom_dpi.then_some(self.dpi),
            outputs: self.outputs,
            out_dir: self.out_dir.clone(),
            password: (!self.password.is_empty()).then(|| self.password.clone()),
        };
        let jobs: Vec<(usize, PathBuf)> = self
            .files
            .iter()
            .enumerate()
            .filter(|(_, f)| f.status != Status::Done)
            .map(|(i, f)| (i, f.path.clone()))
            .collect();
        for (i, _) in &jobs {
            self.files[*i].status = Status::Pending;
            self.files[*i].detail.clear();
        }
        self.busy = true;
        self.started = Some(Instant::now());
        let tx = self.tx.clone();
        let handle = self.runtime.handle().clone();
        std::thread::spawn(move || {
            for (i, path) in jobs {
                let _ = tx.send(Msg::FileStarted(i));
                let t0 = Instant::now();
                let r = handle.block_on(pipeline::process(&path, &settings));
                let r = r.map(|rep| {
                    let names: Vec<String> = rep
                        .written
                        .iter()
                        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                        .collect();
                    let _ = tx.send(Msg::Log(format!(
                        "OK: {}: {} pág., {} fragmentos reconocidos por OCR, {:.1} s -> {}",
                        path.display(),
                        rep.pages,
                        rep.ocr_items,
                        t0.elapsed().as_secs_f32(),
                        rep.written.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")
                    )));
                    names.join(", ")
                });
                if let Err(e) = &r {
                    let _ = tx.send(Msg::Log(format!("ERROR: {}: {e}", path.display())));
                }
                let _ = tx.send(Msg::FileDone(i, r));
            }
            let _ = tx.send(Msg::JobDone);
        });
    }

    fn add_paths(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        for p in paths {
            if p.is_dir() {
                if let Ok(rd) = std::fs::read_dir(&p) {
                    let mut inner: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
                    inner.sort();
                    self.add_paths(inner);
                }
                continue;
            }
            if !pipeline::is_supported(&p) {
                self.log.push(format!("Ignorado (formato no admitido): {}", p.display()));
                continue;
            }
            if !self.files.iter().any(|f| f.path == p) {
                self.files.push(FileEntry { path: p, status: Status::Pending, detail: String::new() });
            }
        }
    }

    fn poll(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Log(s) => self.log.push(s),
                Msg::DownloadProgress(label, done, total) => self.downloading = Some((label, done, total)),
                Msg::DownloadDone(r) => {
                    self.downloading = None;
                    match r {
                        Ok(s) => self.log.push(format!("OK: {s}")),
                        Err(e) => self.log.push(format!("ERROR: Error en la descarga:\n{e}")),
                    }
                    self.refresh_status();
                    if self.ocria_version.is_some() && self.engine == Engine::Tesseract && self.files.is_empty() {
                        self.engine = Engine::OcriaNano;
                    }
                }
                Msg::FileStarted(i) => {
                    if let Some(f) = self.files.get_mut(i) {
                        f.status = Status::Running;
                    }
                }
                Msg::FileDone(i, r) => {
                    if let Some(f) = self.files.get_mut(i) {
                        match r {
                            Ok(s) => {
                                f.status = Status::Done;
                                f.detail = s;
                            }
                            Err(e) => {
                                f.status = Status::Failed;
                                f.detail = e;
                            }
                        }
                    }
                }
                Msg::JobDone => {
                    self.busy = false;
                    if let Some(t) = self.started.take() {
                        self.log.push(format!("Terminado en {:.1} s", t.elapsed().as_secs_f32()));
                    }
                }
            }
        }
    }
}

fn mb(b: u64) -> String {
    format!("{:.1} MB", b as f64 / 1_048_576.0)
}

impl eframe::App for App {
    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = &root.ctx().clone();
        self.poll();

        // Arrastrar y soltar archivos o carpetas.
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()).collect());
        if !dropped.is_empty() && !self.busy {
            self.add_paths(dropped);
        }

        egui::Panel::top("models").show(root, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.heading("LiteOCR");
                ui.label(egui::RichText::new("OCR de PDF e imágenes con LiteParse").weak());
            });
            ui.add_space(4.0);
            egui::Grid::new("status").num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
                ui.label("OCRia-nano-1:");
                match &self.ocria_version {
                    Some(v) => ui.colored_label(egui::Color32::from_rgb(40, 160, 70), format!("instalado (v{v})")),
                    None => ui.colored_label(egui::Color32::from_rgb(200, 120, 0), "no descargado"),
                };
                ui.end_row();
                ui.label("Tesseract:");
                ui.horizontal(|ui| {
                    for (i, (code, name)) in LANGUAGES.iter().enumerate() {
                        if self.tess_ok.get(i).copied().unwrap_or(false) {
                            ui.colored_label(egui::Color32::from_rgb(40, 160, 70), format!("{name} ({code}): listo"));
                        } else {
                            ui.colored_label(egui::Color32::from_rgb(200, 120, 0), format!("{name} ({code}): falta"));
                        }
                    }
                });
                ui.end_row();
            });
            ui.horizontal(|ui| {
                let idle = self.downloading.is_none() && !self.busy;
                let label = if self.all_installed() { "Modelos descargados" } else { "Descargar modelos (OCRia-nano + Tesseract spa/eng)" };
                if ui.add_enabled(idle && !self.all_installed(), egui::Button::new(label)).clicked() {
                    self.start_download(None, true);
                }
                if ui
                    .add_enabled(idle, egui::Button::new("Instalar OCRia-nano desde carpeta…"))
                    .on_hover_text("Para equipos sin internet: una carpeta con los archivos del paquete ocria-nano")
                    .clicked()
                    && let Some(dir) = rfd::FileDialog::new().pick_folder()
                {
                    self.start_download(Some(dir), true);
                }
                if ui.add_enabled(idle, egui::Button::new("Abrir carpeta de datos")).clicked() {
                    open_path(&self.dirs.root);
                }
            });
            if let Some((label, done, total)) = &self.downloading {
                let frac = total.map(|t| *done as f32 / t.max(1) as f32);
                let text = match total {
                    Some(t) => format!("{label}  {} / {}", mb(*done), mb(*t)),
                    None if *done > 0 => format!("{label}  {}", mb(*done)),
                    None => label.clone(),
                };
                match frac {
                    Some(f) => ui.add(egui::ProgressBar::new(f).text(text)),
                    None => ui.add(egui::ProgressBar::new(0.0).animate(true).text(text)),
                };
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
            }
            ui.add_space(6.0);
        });

        egui::Panel::right("options").resizable(false).exact_size(290.0).show(root, |ui| {
            ui.add_space(6.0);
            ui.add_enabled_ui(!self.busy, |ui| {
                ui.strong("Motor de OCR");
                ui.radio_value(&mut self.engine, Engine::OcriaNano, "OCRia-nano-1 (más preciso, detecta el idioma)");
                ui.radio_value(&mut self.engine, Engine::Tesseract, "Tesseract");
                ui.add_enabled_ui(self.engine == Engine::Tesseract, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Idiomas:");
                        for (i, (_, name)) in LANGUAGES.iter().enumerate() {
                            ui.checkbox(&mut self.langs[i], *name);
                        }
                    });
                });
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.custom_dpi, "Resolución");
                    ui.add_enabled(self.custom_dpi, egui::DragValue::new(&mut self.dpi).range(72.0..=600.0).speed(5.0).suffix(" ppp"));
                });
                if !self.custom_dpi {
                    ui.label(egui::RichText::new("Automática: 250 ppp con OCRia-nano, 150 con Tesseract").small().weak());
                }

                ui.separator();
                ui.strong("Guardar como");
                ui.checkbox(&mut self.outputs.pdf, "PDF con texto buscable (_ocr.pdf)");
                ui.checkbox(&mut self.outputs.docx_layout, "Word con diseño (_diseño.docx)")
                    .on_hover_text("Reproduce la distribución de cada página: columnas, posiciones, tablas, logotipos y sellos. Editable.");
                if self.outputs.docx_layout && self.engine == Engine::Tesseract {
                    ui.label(egui::RichText::new("Para escaneos, OCRia-nano reconoce mucho mejor la maquetación.").small().color(egui::Color32::from_rgb(200, 120, 0)));
                }
                ui.checkbox(&mut self.outputs.docx, "Word solo texto y tablas (.docx)");
                ui.checkbox(&mut self.outputs.xlsx, "Hoja de Excel (.xlsx)");
                ui.checkbox(&mut self.outputs.markdown, "Markdown (.md)");
                ui.checkbox(&mut self.outputs.text, "Texto plano (.txt)");

                ui.separator();
                ui.strong("Carpeta de salida");
                match &self.out_dir {
                    Some(d) => ui.label(d.display().to_string()),
                    None => ui.label("La misma que cada archivo original"),
                };
                ui.horizontal(|ui| {
                    if ui.button("Elegir…").clicked()
                        && let Some(d) = rfd::FileDialog::new().pick_folder()
                    {
                        self.out_dir = Some(d);
                    }
                    if self.out_dir.is_some() && ui.button("Junto al original").clicked() {
                        self.out_dir = None;
                    }
                    if let Some(d) = &self.out_dir
                        && ui.button("Abrir").clicked()
                    {
                        open_path(d);
                    }
                });

                ui.separator();
                ui.horizontal(|ui| {
                    ui.label("Contraseña del PDF:");
                    ui.add(egui::TextEdit::singleline(&mut self.password).password(true).desired_width(110.0));
                });
            });

            ui.add_space(12.0);
            let ready = self.can_run();
            let run = ui.add_enabled(
                ready.is_ok(),
                egui::Button::new(egui::RichText::new("Procesar").size(18.0)).min_size(egui::vec2(260.0, 40.0)),
            );
            if run.clicked() {
                self.start_job();
            }
            if let Err(why) = ready
                && !self.busy
            {
                ui.label(egui::RichText::new(why).small().weak());
            }
            if self.busy {
                let total = self.files.len().max(1);
                let done = self.files.iter().filter(|f| matches!(f.status, Status::Done | Status::Failed)).count();
                ui.add(egui::ProgressBar::new(done as f32 / total as f32).animate(true).text(format!("{done} de {total}")));
                ctx.request_repaint_after(std::time::Duration::from_millis(200));
            }
        });

        egui::Panel::bottom("log").resizable(true).default_size(140.0).show(root, |ui| {
            ui.horizontal(|ui| {
                ui.strong("Registro");
                if ui.small_button("Limpiar").clicked() {
                    self.log.clear();
                }
            });
            egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink([false, false]).show(ui, |ui| {
                for line in &self.log {
                    ui.label(egui::RichText::new(line).monospace().small());
                }
            });
        });

        egui::CentralPanel::default().show(root, |ui| {
            ui.horizontal(|ui| {
                ui.add_enabled_ui(!self.busy, |ui| {
                    if ui.button("Añadir archivos…").clicked()
                        && let Some(files) = rfd::FileDialog::new()
                            .add_filter("PDF e imágenes", &["pdf", "png", "jpg", "jpeg", "tif", "tiff", "bmp", "gif", "webp"])
                            .pick_files()
                    {
                        self.add_paths(files);
                    }
                    if ui.button("Añadir carpeta…").clicked()
                        && let Some(dir) = rfd::FileDialog::new().pick_folder()
                    {
                        self.add_paths([dir]);
                    }
                    if ui.button("Quitar terminados").clicked() {
                        self.files.retain(|f| f.status != Status::Done);
                    }
                    if ui.button("Vaciar lista").clicked() {
                        self.files.clear();
                    }
                });
            });
            ui.separator();
            if self.files.is_empty() {
                ui.centered_and_justified(|ui| {
                    ui.label(egui::RichText::new("Arrastra aquí PDF o imágenes (PNG, JPG, TIFF…)\no usa «Añadir archivos»").size(16.0).weak());
                });
                return;
            }
            let mut remove = None;
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                for (i, f) in self.files.iter().enumerate() {
                    let (icon, color) = match f.status {
                        Status::Pending => ("En espera", ui.visuals().weak_text_color()),
                        Status::Running => ("Procesando", egui::Color32::from_rgb(60, 120, 220)),
                        Status::Done => ("Hecho", egui::Color32::from_rgb(40, 160, 70)),
                        Status::Failed => ("Error", egui::Color32::from_rgb(210, 60, 60)),
                    };
                    let name = f.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    ui.horizontal(|ui| {
                        ui.add_sized([80.0, 20.0], egui::Label::new(egui::RichText::new(icon).color(color)));
                        if f.status == Status::Running {
                            ui.spinner();
                        }
                        ui.label(egui::RichText::new(name).strong()).on_hover_text(f.path.display().to_string());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if !self.busy && ui.small_button("Quitar").on_hover_text("Quitar de la lista").clicked() {
                                remove = Some(i);
                            }
                            if f.status == Status::Done {
                                let dir = match &self.out_dir {
                                    Some(d) => d.clone(),
                                    None => f.path.parent().map(|p| p.to_path_buf()).unwrap_or_default(),
                                };
                                if ui.small_button("Abrir carpeta").clicked() {
                                    open_path(&dir);
                                }
                            }
                        });
                    });
                    if !f.detail.is_empty() {
                        ui.horizontal(|ui| {
                            ui.add_space(88.0);
                            ui.add(egui::Label::new(egui::RichText::new(&f.detail).small().color(color)).wrap());
                        });
                    }
                    ui.separator();
                }
            });
            if let Some(i) = remove {
                self.files.remove(i);
            }
        });
    }
}

/// Abre una carpeta en el explorador de archivos del sistema.
fn open_path(path: &std::path::Path) {
    #[cfg(windows)]
    let cmd = "explorer";
    #[cfg(target_os = "macos")]
    let cmd = "open";
    #[cfg(all(not(windows), not(target_os = "macos")))]
    let cmd = "xdg-open";
    let _ = std::process::Command::new(cmd).arg(path).spawn();
}
