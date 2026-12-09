//! Ventana de LiteOCR (Slint): lista de documentos, visor con las tablas detectadas,
//! procesado en segundo plano, descargas y configuración.
//!
//! El estado vive en el hilo de la interfaz (`APP`); los hilos de trabajo le mandan cambios con
//! [`post`], que los ejecuta en el bucle de eventos.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::Instant;

use liteparse::config::LiteParseConfig;
use liteparse::parser::LiteParse;
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};

use crate::download::{self, LANGUAGES};
use crate::paths::DataDirs;
use crate::pipeline::{self, Analysis, Engine, Outputs, Settings};
use crate::raster::Bx;
use crate::tables;

slint::include_modules!();

#[derive(Clone, Copy, PartialEq)]
enum Status {
    Pending,
    Running,
    Done,
    Failed,
}

struct Entry {
    path: PathBuf,
    status: Status,
    detail: String,
    analysis: Option<Analysis>,
}

impl Entry {
    fn is_image(&self) -> bool {
        self.path.extension().is_some_and(|e| !e.eq_ignore_ascii_case("pdf"))
    }
}

/// Página que se ve en el visor.
#[derive(Default)]
struct View {
    file: Option<PathBuf>,
    page: usize,
    pages: usize,
    dpi: f32,
    /// para descartar renderizados que ya no hacen falta
    generation: u64,
}

struct App {
    ui: slint::Weak<AppWindow>,
    dirs: DataDirs,
    rt: &'static tokio::runtime::Runtime,
    files: Vec<Entry>,
    selected: Option<usize>,
    view: View,
    out_dir: Option<PathBuf>,
    busy: bool,
    analyzing: bool,
    downloading: bool,
    started: Option<Instant>,
    log: Vec<(String, bool)>,
    tess_ok: Vec<bool>,
    ocria: Option<String>,
    /// recuadro marcado antes de analizar: (archivo, página, fracciones x, y, ancho, alto)
    pending_region: Option<(PathBuf, usize, [f32; 4])>,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Ejecuta `f` con el estado (solo en el hilo de la interfaz).
fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut a| a.as_mut().map(f)))
}

/// Desde cualquier hilo: ejecuta `f` con el estado en el bucle de eventos.
fn post(f: impl FnOnce(&mut App) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        with_app(f);
    });
}

pub fn run(dirs: DataDirs, initial: Vec<PathBuf>) -> Result<(), slint::PlatformError> {
    let ui = AppWindow::new()?;
    let rt: &'static tokio::runtime::Runtime =
        Box::leak(Box::new(tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("tokio")));

    let mut app = App {
        ui: ui.as_weak(),
        dirs,
        rt,
        files: Vec::new(),
        selected: None,
        view: View::default(),
        out_dir: None,
        busy: false,
        analyzing: false,
        downloading: false,
        started: None,
        log: Vec::new(),
        tess_ok: Vec::new(),
        ocria: None,
        pending_region: None,
    };
    app.refresh_models();
    ui.set_data_dir(app.dirs.root.display().to_string().into());
    ui.set_engine(if app.ocria.is_some() { 0 } else { 1 });
    load_prefs(&app.dirs, &ui, &mut app.out_dir);
    app.log(format!("Carpeta de datos: {}", app.dirs.root.display()));
    APP.with(|a| *a.borrow_mut() = Some(app));
    with_app(|a| {
        a.add_paths(initial);
        a.refresh_out_dir();
    });

    wire_callbacks(&ui);
    wire_drop(&ui);

    ui.run()?;

    if let Some(u) = APP.with(|a| a.borrow().as_ref().map(|a| (a.dirs.root.clone(), a.out_dir.clone()))) {
        save_prefs(&u.0, &ui, u.1.as_deref());
    }
    Ok(())
}

fn wire_callbacks(ui: &AppWindow) {
    ui.on_add_files(|| {
        let picked = rfd::FileDialog::new()
            .set_title("Añadir PDF o imágenes")
            .add_filter("PDF e imágenes", &["pdf", "png", "jpg", "jpeg", "tif", "tiff", "bmp", "gif", "webp"])
            .pick_files();
        if let Some(files) = picked {
            with_app(|a| a.add_paths(files));
        }
    });
    ui.on_add_folder(|| {
        if let Some(dir) = rfd::FileDialog::new().set_title("Añadir carpeta").pick_folder() {
            with_app(|a| a.add_paths([dir]));
        }
    });
    ui.on_remove_file(|i| {
        with_app(|a| a.remove(i as usize));
    });
    ui.on_clear_files(|| {
        with_app(|a| {
            a.files.clear();
            a.select(None);
            a.refresh_files();
        });
    });
    ui.on_select_file(|i| {
        with_app(|a| a.select(Some(i as usize)));
    });
    ui.on_goto_page(|p| {
        with_app(|a| {
            if p >= 1 && (p as usize) <= a.view.pages {
                a.view.page = p as usize - 1;
                a.render();
            }
        });
    });
    ui.on_zoom_changed(|z| {
        with_app(|a| a.zoom_changed(z));
    });
    ui.on_process(|| {
        with_app(|a| a.start_job());
    });
    ui.on_analyze(|| {
        with_app(|a| a.start_analysis());
    });
    ui.on_region_selected(|fx, fy, fw, fh| {
        with_app(|a| a.region_selected([fx, fy, fw, fh]));
    });
    ui.on_delete_table(|id| {
        with_app(|a| a.delete_table(id as usize));
    });
    ui.on_export_table(|id| {
        // El diálogo se abre fuera del estado: mientras está abierto llegan otros eventos.
        let Some((grid, name)) = with_app(|a| a.table_for_export(id as usize)).flatten() else { return };
        let target = rfd::FileDialog::new()
            .set_title("Exportar tabla")
            .set_file_name(format!("{name}.xlsx"))
            .add_filter("Excel", &["xlsx"])
            .add_filter("CSV (separado por punto y coma)", &["csv"])
            .add_filter("Word", &["docx"])
            .add_filter("Markdown", &["md"])
            .save_file();
        let Some(mut target) = target else { return };
        if target.extension().is_none() {
            target.set_extension("xlsx");
        }
        let r = tables::export(&grid, &target);
        with_app(|a| match r {
            Ok(()) => a.log(format!("Tabla exportada: {}", target.display())),
            Err(e) => a.log(format!("ERROR: no se pudo exportar la tabla: {e}")),
        });
    });
    ui.on_choose_out_dir(|| {
        if let Some(d) = rfd::FileDialog::new().set_title("Carpeta de salida").pick_folder() {
            with_app(|a| {
                a.out_dir = Some(d);
                a.refresh_out_dir();
            });
        }
    });
    ui.on_reset_out_dir(|| {
        with_app(|a| {
            a.out_dir = None;
            a.refresh_out_dir();
        });
    });
    ui.on_open_out_dir(|| {
        with_app(|a| {
            if let Some(d) = &a.out_dir {
                open_path(d);
            }
        });
    });
    ui.on_download_models(|| {
        with_app(|a| a.start_download(None));
    });
    ui.on_install_ocria_folder(|| {
        if let Some(dir) = rfd::FileDialog::new().set_title("Carpeta con los archivos de OCRia-nano").pick_folder() {
            with_app(|a| a.start_download(Some(dir)));
        }
    });
    ui.on_open_data_dir(|| {
        with_app(|a| open_path(&a.dirs.root));
    });
    ui.on_clear_log(|| {
        with_app(|a| {
            a.log.clear();
            a.refresh_log();
        });
    });
    ui.on_open_result(|| {});
}

/// Arrastrar y soltar archivos desde el explorador (eventos de la ventana de winit).
fn wire_drop(ui: &AppWindow) {
    use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};
    let weak = ui.as_weak();
    ui.window().on_winit_window_event(move |_, ev| {
        match ev {
            WindowEvent::HoveredFile(_) => {
                if let Some(u) = weak.upgrade() {
                    u.set_drop_hover(true);
                }
            }
            WindowEvent::HoveredFileCancelled => {
                if let Some(u) = weak.upgrade() {
                    u.set_drop_hover(false);
                }
            }
            WindowEvent::DroppedFile(p) => {
                if let Some(u) = weak.upgrade() {
                    u.set_drop_hover(false);
                }
                let p = p.clone();
                post(move |a| {
                    if !a.busy {
                        a.add_paths([p]);
                    }
                });
            }
            _ => {}
        }
        EventResult::Propagate
    });
}

impl App {
    fn ui(&self) -> Option<AppWindow> {
        self.ui.upgrade()
    }

    fn log(&mut self, s: String) {
        let err = s.starts_with("ERROR");
        if let Some(ui) = self.ui() {
            ui.set_status_text(s.lines().next().unwrap_or("").into());
        }
        for line in s.lines() {
            self.log.push((line.to_string(), err));
        }
        if self.log.len() > 2000 {
            self.log.drain(..self.log.len() - 2000);
        }
        self.refresh_log();
    }

    fn refresh_log(&self) {
        if let Some(ui) = self.ui() {
            let lines: Vec<LogLine> = self.log.iter().map(|(t, e)| LogLine { text: t.into(), error: *e }).collect();
            ui.set_log_lines(ModelRc::new(VecModel::from(lines)));
            ui.invoke_scroll_log_end();
        }
    }

    fn refresh_models(&mut self) {
        self.tess_ok = LANGUAGES.iter().map(|(c, _)| download::tessdata_installed(&self.dirs, c)).collect();
        self.ocria = download::ocria_installed();
        if let Some(ui) = self.ui() {
            ui.set_ocria_ok(self.ocria.is_some());
            ui.set_ocria_status(match &self.ocria {
                Some(v) => format!("Instalado (v{v})").into(),
                None => "No descargado".into(),
            });
            ui.set_spa_ok(self.tess_ok.first().copied().unwrap_or(false));
            ui.set_eng_ok(self.tess_ok.get(1).copied().unwrap_or(false));
        }
    }

    fn refresh_out_dir(&self) {
        if let Some(ui) = self.ui() {
            match &self.out_dir {
                Some(d) => {
                    ui.set_out_dir_text(d.display().to_string().into());
                    ui.set_out_dir_custom(true);
                }
                None => {
                    ui.set_out_dir_text("Junto a cada original".into());
                    ui.set_out_dir_custom(false);
                }
            }
        }
    }

    fn refresh_files(&self) {
        let Some(ui) = self.ui() else { return };
        let rows: Vec<FileRow> = self
            .files
            .iter()
            .map(|f| FileRow {
                name: f.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default().into(),
                detail: f.detail.clone().into(),
                status: match f.status {
                    Status::Pending => 0,
                    Status::Running => 1,
                    Status::Done => 2,
                    Status::Failed => 3,
                },
                is_image: f.is_image(),
            })
            .collect();
        ui.set_files(ModelRc::new(VecModel::from(rows)));
        ui.set_selected(self.selected.map_or(-1, |i| i as i32));
        ui.set_pending_count(self.files.iter().filter(|f| f.status != Status::Done).count() as i32);
        ui.set_busy(self.busy);
        if self.busy {
            let total = self.files.iter().filter(|f| f.status != Status::Done || f.detail.starts_with("Hecho")).count().max(1);
            let finished = self.files.iter().filter(|f| matches!(f.status, Status::Done | Status::Failed)).count();
            ui.set_job_progress(finished as f32 / total as f32);
        }
    }

    fn add_paths(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        let before = self.files.len();
        self.collect(paths);
        self.refresh_files();
        if self.selected.is_none() && self.files.len() > before {
            self.select(Some(before));
        }
    }

    fn collect(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        for p in paths {
            if p.is_dir() {
                if let Ok(rd) = std::fs::read_dir(&p) {
                    let mut inner: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
                    inner.sort();
                    self.collect(inner);
                }
                continue;
            }
            if !pipeline::is_supported(&p) {
                self.log(format!("Ignorado (formato no admitido): {}", p.display()));
                continue;
            }
            if !self.files.iter().any(|f| f.path == p) {
                self.files.push(Entry { path: p, status: Status::Pending, detail: "En espera".into(), analysis: None });
            }
        }
    }

    fn remove(&mut self, i: usize) {
        if self.busy || i >= self.files.len() {
            return;
        }
        self.files.remove(i);
        let sel = match self.selected {
            Some(s) if s == i => (!self.files.is_empty()).then(|| i.min(self.files.len() - 1)),
            Some(s) if s > i => Some(s - 1),
            s => s,
        };
        self.selected = None;
        self.select(sel);
        self.refresh_files();
    }

    fn select(&mut self, i: Option<usize>) {
        let path = i.and_then(|i| self.files.get(i)).map(|f| f.path.clone());
        if path.is_some() && path == self.view.file && self.selected == i {
            return;
        }
        self.selected = i.filter(|i| *i < self.files.len());
        self.view.file = path.clone();
        self.view.page = 0;
        self.view.pages = 0;
        if let Some(ui) = self.ui() {
            ui.set_selected(self.selected.map_or(-1, |i| i as i32));
            ui.set_tables(ModelRc::new(VecModel::from(Vec::<TableBox>::new())));
            if path.is_none() {
                ui.set_pages(0);
            }
        }
        if path.is_some() {
            self.render();
        }
    }

    /// Tablas de la página visible para el visor.
    fn refresh_tables(&self) {
        let Some(ui) = self.ui() else { return };
        let analysis = self.selected.and_then(|i| self.files.get(i)).and_then(|f| f.analysis.as_ref());
        ui.set_analyzed(analysis.is_some());
        let Some(an) = analysis else {
            ui.set_tables(ModelRc::new(VecModel::from(Vec::<TableBox>::new())));
            return;
        };
        let boxes: Vec<TableBox> = an
            .pages
            .get(self.view.page)
            .map(|p| {
                p.boxes
                    .iter()
                    .map(|(b, id)| {
                        let pages: Vec<usize> =
                            an.pages.iter().enumerate().filter(|(_, pg)| pg.boxes.iter().any(|(_, j)| j == id)).map(|(k, _)| k + 1).collect();
                        let label = match (pages.first(), pages.last()) {
                            (Some(a), Some(z)) if a != z => format!("tabla {} (págs. {a}–{z})", id + 1),
                            _ => format!("tabla {}", id + 1),
                        };
                        TableBox {
                            fx: b.x / p.width.max(1.0),
                            fy: b.y / p.height.max(1.0),
                            fw: b.w / p.width.max(1.0),
                            fh: b.h / p.height.max(1.0),
                            id: *id as i32,
                            label: label.into(),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        ui.set_tables(ModelRc::new(VecModel::from(boxes)));
    }

    fn zoom_changed(&mut self, zoom: f32) {
        let Some(ui) = self.ui() else { return };
        let need = wanted_dpi(ui.window().scale_factor(), zoom);
        if self.view.pages > 0 && (need > self.view.dpi * 1.15 || need < self.view.dpi * 0.45) {
            self.render();
        }
    }

    /// Renderiza la página visible en un hilo aparte.
    fn render(&mut self) {
        let Some(path) = self.view.file.clone() else { return };
        let Some(ui) = self.ui() else { return };
        self.view.generation += 1;
        let generation = self.view.generation;
        let page = self.view.page;
        let dpi = wanted_dpi(ui.window().scale_factor(), ui.get_zoom().max(1.0));
        let password = Some(ui.get_password().to_string()).filter(|p| !p.is_empty());
        ui.set_rendering(true);
        ui.set_page(page as i32 + 1);
        self.refresh_tables();
        let rt = self.rt;
        std::thread::spawn(move || {
            let r = render_page(rt, &path, page, dpi, password.as_deref());
            post(move |a| {
                if a.view.generation != generation {
                    return;
                }
                let Some(ui) = a.ui() else { return };
                ui.set_rendering(false);
                match r {
                    Ok(rp) => {
                        let first = a.view.pages == 0;
                        a.view.pages = rp.pages;
                        a.view.dpi = dpi;
                        // Tamaño en puntos: el de la página analizada si lo hay (las imágenes
                        // se convierten a PDF con su tamaño físico); si no, el del render.
                        let (wpt, hpt) = a
                            .selected
                            .and_then(|i| a.files.get(i))
                            .and_then(|f| f.analysis.as_ref())
                            .and_then(|an| an.pages.get(page))
                            .map(|p| (p.width, p.height))
                            .unwrap_or((rp.width_pt, rp.height_pt));
                        let size_changed = (ui.get_page_w_pt() - wpt).abs() > 0.5 || (ui.get_page_h_pt() - hpt).abs() > 0.5;
                        ui.set_page_w_pt(wpt);
                        ui.set_page_h_pt(hpt);
                        ui.set_page_image(Image::from_rgba8(rp.buffer));
                        ui.set_pages(rp.pages as i32);
                        ui.set_page(page as i32 + 1);
                        if first || size_changed {
                            ui.invoke_refit();
                        }
                        a.refresh_tables();
                    }
                    Err(e) => {
                        a.view.pages = 0;
                        ui.set_pages(0);
                        a.log(format!("ERROR: no se pudo mostrar {}: {e}", path.display()));
                    }
                }
            });
        });
    }

    fn settings(&self, outputs: Outputs) -> Option<Settings> {
        let ui = self.ui()?;
        let mut languages = Vec::new();
        if ui.get_lang_spa() {
            languages.push("spa".to_string());
        }
        if ui.get_lang_eng() {
            languages.push("eng".to_string());
        }
        Some(Settings {
            engine: if ui.get_engine() == 0 { Engine::OcriaNano } else { Engine::Tesseract },
            languages,
            tessdata: self.dirs.tessdata.clone(),
            dpi: (!ui.get_dpi_auto()).then(|| ui.get_dpi() as f32),
            outputs,
            out_dir: self.out_dir.clone(),
            password: Some(ui.get_password().to_string()).filter(|p| !p.is_empty()),
        })
    }

    fn outputs(&self) -> Outputs {
        let Some(ui) = self.ui() else {
            return Outputs { pdf: false, docx_layout: false, docx: false, xlsx: false, markdown: false, text: false };
        };
        Outputs {
            pdf: ui.get_out_pdf(),
            docx_layout: ui.get_out_layout(),
            docx: ui.get_out_docx(),
            xlsx: ui.get_out_xlsx(),
            markdown: ui.get_out_md(),
            text: ui.get_out_txt(),
        }
    }

    fn start_job(&mut self) {
        if self.busy || self.downloading {
            return;
        }
        let outputs = self.outputs();
        let Some(settings) = self.settings(outputs) else { return };
        if !outputs.any() {
            return;
        }
        let jobs: Vec<(usize, PathBuf)> =
            self.files.iter().enumerate().filter(|(_, f)| f.status != Status::Done).map(|(i, f)| (i, f.path.clone())).collect();
        if jobs.is_empty() {
            return;
        }
        for (i, _) in &jobs {
            self.files[*i].status = Status::Pending;
            self.files[*i].detail = "En espera".into();
        }
        self.busy = true;
        self.started = Some(Instant::now());
        if let Some(ui) = self.ui() {
            ui.set_job_text(format!("0 de {}", jobs.len()).into());
            ui.set_job_progress(0.0);
        }
        self.refresh_files();
        let rt = self.rt;
        let total = jobs.len();
        std::thread::spawn(move || {
            for (n, (i, path)) in jobs.into_iter().enumerate() {
                post(move |a| {
                    if let Some(f) = a.files.get_mut(i) {
                        f.status = Status::Running;
                        f.detail = "Procesando…".into();
                    }
                    if let Some(ui) = a.ui() {
                        ui.set_job_text(format!("{} de {total}", n + 1).into());
                        ui.set_job_progress(n as f32 / total as f32);
                    }
                    a.refresh_files();
                });
                let t0 = Instant::now();
                let r = rt.block_on(pipeline::process(&path, &settings));
                let secs = t0.elapsed().as_secs_f32();
                post(move |a| {
                    match r {
                        Ok(rep) => {
                            let ntables = rep.analysis.tables.len();
                            a.log(format!(
                                "OK: {}: {} pág., {} tablas, {:.1} s -> {}",
                                path.display(),
                                rep.pages,
                                ntables,
                                secs,
                                rep.written.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")
                            ));
                            if let Some(f) = a.files.get_mut(i) {
                                f.status = Status::Done;
                                f.detail = summary(rep.pages, ntables);
                                f.analysis = Some(rep.analysis);
                            }
                            if a.selected == Some(i) {
                                a.refresh_tables();
                            }
                        }
                        Err(e) => {
                            a.log(format!("ERROR: {}: {e}", path.display()));
                            if let Some(f) = a.files.get_mut(i) {
                                f.status = Status::Failed;
                                f.detail = format!("Error: {e}");
                            }
                        }
                    }
                    if let Some(ui) = a.ui() {
                        ui.set_job_progress((n + 1) as f32 / total as f32);
                    }
                    a.refresh_files();
                });
            }
            post(|a| {
                a.busy = false;
                if let Some(t) = a.started.take() {
                    a.log(format!("Terminado en {:.1} s", t.elapsed().as_secs_f32()));
                }
                a.refresh_files();
            });
        });
    }

    /// Solo detectar tablas del documento visible (sin guardar nada).
    fn start_analysis(&mut self) {
        if self.busy || self.analyzing {
            return;
        }
        let Some(i) = self.selected else { return };
        let Some(path) = self.files.get(i).map(|f| f.path.clone()) else { return };
        let none = Outputs { pdf: false, docx_layout: false, docx: false, xlsx: false, markdown: false, text: false };
        let Some(settings) = self.settings(none) else { return };
        self.analyzing = true;
        if let Some(ui) = self.ui() {
            ui.set_analyzing(true);
        }
        self.log(format!("Buscando tablas en {}…", path.display()));
        let rt = self.rt;
        std::thread::spawn(move || {
            let r = rt.block_on(pipeline::process(&path, &settings));
            post(move |a| {
                a.analyzing = false;
                if let Some(ui) = a.ui() {
                    ui.set_analyzing(false);
                }
                match r {
                    Ok(rep) => {
                        let n = rep.analysis.tables.len();
                        a.log(match n {
                            0 => "No se han encontrado tablas".to_string(),
                            1 => "1 tabla encontrada: pulsa «Exportar» sobre ella para guardarla".to_string(),
                            n => format!("{n} tablas encontradas: pulsa «Exportar» sobre cada una para guardarla"),
                        });
                        if let Some(f) = a.files.iter_mut().find(|f| f.path == path) {
                            f.analysis = Some(rep.analysis);
                            if f.status != Status::Done {
                                f.detail = summary(rep.pages, n);
                            }
                        }
                        // Un recuadro marcado mientras no había análisis se busca ahora.
                        if let Some((p, page, r)) = a.pending_region.take() {
                            if p == path {
                                a.search_region(&path, page, r);
                            }
                        }
                        a.refresh_tables();
                        a.refresh_files();
                        // El tamaño de página del análisis puede afinar el del visor.
                        a.render();
                    }
                    Err(e) => {
                        a.pending_region = None;
                        a.log(format!("ERROR: {}: {e}", path.display()));
                    }
                }
            });
        });
    }

    /// El usuario ha marcado un recuadro en la página visible: se busca una tabla dentro.
    /// Sin análisis previo, primero se analiza el documento.
    fn region_selected(&mut self, r: [f32; 4]) {
        let Some(i) = self.selected else { return };
        let Some(path) = self.files.get(i).map(|f| f.path.clone()) else { return };
        let page = self.view.page;
        let has_pages = self.files[i].analysis.as_ref().is_some_and(|an| !an.parsed.is_empty());
        if has_pages {
            self.search_region(&path, page, r);
            self.refresh_tables();
        } else if self.analyzing {
            self.pending_region = Some((path, page, r));
            self.log("El recuadro se buscará al terminar el análisis".to_string());
        } else {
            self.pending_region = Some((path, page, r));
            self.start_analysis();
            if !self.analyzing {
                self.pending_region = None;
            }
        }
    }

    /// Busca una tabla en el recuadro `r` (fracciones de la página) y la añade al análisis.
    /// Las tablas detectadas que quedan casi enteras dentro del recuadro se sustituyen.
    fn search_region(&mut self, path: &Path, page: usize, r: [f32; 4]) {
        let Some(an) = self.files.iter_mut().find(|f| f.path == path).and_then(|f| f.analysis.as_mut()) else { return };
        let Some(pp) = an.parsed.get(page) else { return };
        let (w, h) = (pp.page_width, pp.page_height);
        let region = Bx::new(r[0] * w, r[1] * h, r[2] * w, r[3] * h);
        let Some(found) = tables::find_in_region(pp, &region) else {
            self.log("No hay texto dentro del recuadro".to_string());
            return;
        };
        let grid = tables::grid_of(&found.block);
        let (rows, cols) = (grid.cells.len(), grid.ncols());
        let id = an.tables.len();
        an.tables.push(grid);
        if let Some(pt) = an.pages.get_mut(page) {
            pt.boxes.retain(|(b, _)| b.intersection_area(&region) < b.area() * 0.6);
            pt.boxes.push((found.bx, id));
        }
        self.log(format!("Tabla {} creada en el recuadro: {rows} filas × {cols} columnas", id + 1));
        self.recount_tables();
        if let Some(ui) = self.ui() {
            ui.set_draw_mode(false);
        }
    }

    /// Quita una tabla del visor (todas sus partes, en todas las páginas).
    fn delete_table(&mut self, id: usize) {
        let Some(an) = self.selected.and_then(|i| self.files.get_mut(i)).and_then(|f| f.analysis.as_mut()) else { return };
        for p in &mut an.pages {
            p.boxes.retain(|(_, j)| *j != id);
        }
        self.log(format!("Tabla {} quitada", id + 1));
        self.recount_tables();
        self.refresh_tables();
    }

    /// Vuelve a contar las tablas visibles del documento seleccionado (para su resumen).
    fn recount_tables(&mut self) {
        let Some(f) = self.selected.and_then(|i| self.files.get_mut(i)) else { return };
        let Some(an) = f.analysis.as_ref() else { return };
        let ids: std::collections::HashSet<usize> = an.pages.iter().flat_map(|p| p.boxes.iter().map(|(_, j)| *j)).collect();
        f.detail = summary(an.pages.len(), ids.len());
        self.refresh_files();
    }

    fn table_for_export(&self, id: usize) -> Option<(tables::Grid, String)> {
        let f = self.files.get(self.selected?)?;
        let grid = f.analysis.as_ref()?.tables.get(id)?.clone();
        let stem = f.path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "documento".into());
        Some((grid, format!("{stem}_tabla{}", id + 1)))
    }

    fn start_download(&mut self, ocria_from: Option<PathBuf>) {
        if self.downloading {
            return;
        }
        self.downloading = true;
        if let Some(ui) = self.ui() {
            ui.set_downloading(true);
            ui.set_download_text("Preparando…".into());
            ui.set_download_progress(-1.0);
        }
        let missing: Vec<&'static str> =
            LANGUAGES.iter().zip(&self.tess_ok).filter(|(_, ok)| !**ok).map(|((c, _), _)| *c).collect();
        let need_ocria = self.ocria.is_none() || ocria_from.is_some();
        let dirs = DataDirs { root: self.dirs.root.clone(), tessdata: self.dirs.tessdata.clone(), models: self.dirs.models.clone() };
        let rt = self.rt;
        std::thread::spawn(move || {
            let progress = |text: String, frac: f32| {
                post(move |a| {
                    if let Some(ui) = a.ui() {
                        ui.set_download_text(text.into());
                        ui.set_download_progress(frac);
                    }
                });
            };
            let mut errors = Vec::new();
            for code in missing {
                let label = format!("Tesseract: {code}.traineddata");
                let mut last = 0u64;
                let r = download::download_tessdata(&dirs, code, &mut |done, total| {
                    if done - last > 256 * 1024 || Some(done) == total {
                        last = done;
                        let frac = total.map_or(-1.0, |t| done as f32 / t.max(1) as f32);
                        progress(format!("{label}  {}", mb(done)), frac);
                    }
                });
                match r {
                    Ok(()) => post(move |a| a.log(format!("OK: {label}"))),
                    Err(e) => errors.push(format!("{label}: {e}")),
                }
            }
            if need_ocria {
                let what = if ocria_from.is_some() {
                    "Instalando OCRia-nano desde la carpeta…"
                } else {
                    "Descargando OCRia-nano (modelos + ONNX Runtime, unos 70 MB)…"
                };
                progress(what.into(), -1.0);
                match rt.block_on(download::pull_ocria(ocria_from)) {
                    Ok(dir) => post(move |a| a.log(format!("OK: OCRia-nano instalado en {}", dir.display()))),
                    Err(e) => errors.push(format!("OCRia-nano: {e}")),
                }
            }
            post(move |a| {
                a.downloading = false;
                if let Some(ui) = a.ui() {
                    ui.set_downloading(false);
                }
                if errors.is_empty() {
                    a.log("OK: descargas completadas".into());
                } else {
                    a.log(format!("ERROR: error en la descarga:\n{}", errors.join("\n")));
                }
                a.refresh_models();
                if a.ocria.is_some() {
                    if let Some(ui) = a.ui() {
                        if ui.get_engine() == 1 && a.files.is_empty() {
                            ui.set_engine(0);
                        }
                    }
                }
            });
        });
    }
}

fn summary(pages: usize, tables: usize) -> String {
    let p = if pages == 1 { "1 página".to_string() } else { format!("{pages} páginas") };
    match tables {
        0 => format!("Hecho · {p}"),
        1 => format!("Hecho · {p} · 1 tabla"),
        n => format!("Hecho · {p} · {n} tablas"),
    }
}

fn mb(b: u64) -> String {
    format!("{:.1} MB", b as f64 / 1_048_576.0)
}

/// Resolución para que la página se vea nítida con el zoom y la escala de pantalla actuales.
fn wanted_dpi(scale: f32, zoom: f32) -> f32 {
    ((96.0 * scale * zoom / 24.0).ceil() * 24.0).clamp(72.0, 400.0)
}

struct Rendered {
    buffer: SharedPixelBuffer<Rgba8Pixel>,
    pages: usize,
    width_pt: f32,
    height_pt: f32,
}

fn render_page(rt: &tokio::runtime::Runtime, path: &Path, page: usize, dpi: f32, password: Option<&str>) -> Result<Rendered, String> {
    let is_pdf = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
    if !is_pdf {
        let img = image::open(path).map_err(|e| e.to_string())?.to_rgba8();
        let (w, h) = img.dimensions();
        let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(img.as_raw(), w, h);
        // Sin análisis: 1 píxel = 1 px de pantalla al 100 %.
        return Ok(Rendered { buffer, pages: 1, width_pt: w as f32 * 0.75, height_pt: h as f32 * 0.75 });
    }
    let pages = match password {
        Some(p) => lopdf::Document::load_metadata_with_password(path, p),
        None => lopdf::Document::load_metadata(path),
    }
    .map(|m| m.page_count as usize)
    .unwrap_or(1)
    .max(1);
    let config = LiteParseConfig { dpi: Some(dpi), password: password.map(str::to_string), quiet: true, ..Default::default() };
    let shots = rt
        .block_on(LiteParse::new(config).screenshot(&path.to_string_lossy(), Some(vec![page as u32 + 1])))
        .map_err(|e| e.to_string())?;
    let shot = shots.into_iter().next().ok_or("página vacía")?;
    let img = image::load_from_memory(&shot.image_bytes).map_err(|e| e.to_string())?.to_rgba8();
    let (w, h) = img.dimensions();
    let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(img.as_raw(), w, h);
    Ok(Rendered { buffer, pages, width_pt: w as f32 * 72.0 / dpi, height_pt: h as f32 * 72.0 / dpi })
}

// ------------------------------------------------------------------ preferencias

fn prefs_path(root: &Path) -> PathBuf {
    root.join("ajustes.json")
}

fn load_prefs(dirs: &DataDirs, ui: &AppWindow, out_dir: &mut Option<PathBuf>) {
    let Ok(text) = std::fs::read_to_string(prefs_path(&dirs.root)) else { return };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { return };
    let b = |k: &str| v.get(k).and_then(|x| x.as_bool());
    if let Some(e) = v.get("motor").and_then(|x| x.as_str()) {
        ui.set_engine(if e == "tesseract" { 1 } else { 0 });
    }
    if let Some(x) = b("espanol") {
        ui.set_lang_spa(x);
    }
    if let Some(x) = b("ingles") {
        ui.set_lang_eng(x);
    }
    if let Some(x) = b("ppp_auto") {
        ui.set_dpi_auto(x);
    }
    if let Some(x) = v.get("ppp").and_then(|x| x.as_i64()) {
        ui.set_dpi(x.clamp(72, 600) as i32);
    }
    if let Some(o) = v.get("salidas") {
        let g = |k: &str| o.get(k).and_then(|x| x.as_bool()).unwrap_or(false);
        ui.set_out_pdf(g("pdf"));
        ui.set_out_layout(g("diseno"));
        ui.set_out_docx(g("docx"));
        ui.set_out_xlsx(g("xlsx"));
        ui.set_out_md(g("md"));
        ui.set_out_txt(g("txt"));
    }
    if let Some(d) = v.get("carpeta_salida").and_then(|x| x.as_str()) {
        let p = PathBuf::from(d);
        if p.is_dir() {
            *out_dir = Some(p);
        }
    }
    if let Some(x) = b("registro") {
        ui.set_show_log(x);
    }
}

fn save_prefs(root: &Path, ui: &AppWindow, out_dir: Option<&Path>) {
    let v = serde_json::json!({
        "motor": if ui.get_engine() == 0 { "ocria" } else { "tesseract" },
        "espanol": ui.get_lang_spa(),
        "ingles": ui.get_lang_eng(),
        "ppp_auto": ui.get_dpi_auto(),
        "ppp": ui.get_dpi(),
        "salidas": {
            "pdf": ui.get_out_pdf(), "diseno": ui.get_out_layout(), "docx": ui.get_out_docx(),
            "xlsx": ui.get_out_xlsx(), "md": ui.get_out_md(), "txt": ui.get_out_txt(),
        },
        "carpeta_salida": out_dir.map(|d| d.display().to_string()),
        "registro": ui.get_show_log(),
    });
    let _ = std::fs::write(prefs_path(root), serde_json::to_string_pretty(&v).unwrap_or_default());
}

/// Abre una carpeta en el explorador de archivos del sistema.
pub fn open_path(path: &Path) {
    #[cfg(windows)]
    let cmd = "explorer";
    #[cfg(target_os = "macos")]
    let cmd = "open";
    #[cfg(all(not(windows), not(target_os = "macos")))]
    let cmd = "xdg-open";
    let _ = std::process::Command::new(cmd).arg(path).spawn();
}
