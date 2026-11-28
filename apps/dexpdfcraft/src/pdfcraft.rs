//! Starting PdfCraft's interface the way the desktop app does (`upstream/apps/pdfcraft`), minus
//! what Android has no use for: the single-instance socket, the control channel, Apple events,
//! system printers (Android printing is still to come) and update checks (the store updates).

use pdfcraft_ui_egui::PdfCraftApp;

use crate::Launch;

/// DexPdfCraft as About presents it, with thanks to PdfCraft (PdfCraft's own details follow).
fn product() -> pdfcraft_ui_egui::product::Product {
    pdfcraft_ui_egui::product::Product {
        name: "DexPdfCraft",
        version: env!("CARGO_PKG_VERSION"),
        about: vec![
            (
                "en",
                vec![
                    "PdfCraft's desktop interface on Android: for Samsung DeX and desktop windows, and on phones and tablets too.".to_owned(),
                    "Thank you to PdfCraft and its authors, the ArtCraft Team and the PdfCraft contributors, for an open-source PDF application written in Rust that made this possible. DexPdfCraft uses their engine and interface; anything that goes wrong in the Android version is DexPdfCraft's to fix, not theirs.".to_owned(),
                    "MIT OR Apache-2.0, like PdfCraft.".to_owned(),
                ],
            ),
            (
                "es",
                vec![
                    "La interfaz de escritorio de PdfCraft en Android: para Samsung DeX y ventanas de escritorio, y también en móviles y tabletas.".to_owned(),
                    "Gracias a PdfCraft y a sus autores, el equipo de ArtCraft y los colaboradores de PdfCraft, por una aplicación de PDF de código abierto escrita en Rust que ha hecho esto posible. DexPdfCraft usa su motor y su interfaz; lo que falle en la versión para Android es cosa de DexPdfCraft, no suya.".to_owned(),
                    "MIT OR Apache-2.0, como PdfCraft.".to_owned(),
                ],
            ),
        ],
        links: vec![
            ("DexPdfCraft — github.com/manoloGith/DexPdfCraft".to_owned(), "https://github.com/manoloGith/DexPdfCraft".to_owned()),
            ("PdfCraft — github.com/storytold/pdfcraft".to_owned(), "https://github.com/storytold/pdfcraft".to_owned()),
        ],
        // DexPdfCraft has no Discord of its own: no Discord button in the title bar.
        discord_button: false,
    }
}

/// The app id the runtime knows the window by (the Android package).
const APP_ID: &str = "io.github.dexpdfcraft";

/// craft-libs' runtime under the interface, as the desktop app installs it (`install_runtime`
/// in `upstream/apps/pdfcraft`): system appearance, windows and the interface fonts. Android's
/// window has its frame drawn by the system (DeX's caption bar, or none on a phone), so the frame
/// is the system's, never the app's own caption buttons.
fn install_runtime(cc: &eframe::CreationContext<'_>) -> Result<(), String> {
    use craft::host::target::{Backend, ShellInfo};
    use craft::ui::InstallSpec;
    use craft::window::desktop::{Desktop, DesktopKind};
    use craft::window::policy::{Decision, Frame};
    use craft::window::system::SystemWindows;
    let ctx = cc.egui_ctx.clone();
    let system = craft::ui::runtime::env::SystemReader::start(move || ctx.request_repaint());
    let frame = Decision { frame: Frame::Native, overridden: Some(false), desktop: Desktop { kind: DesktopKind::Other, ssd: None, gtk_theme: None, icon_theme: None } };
    let spec = InstallSpec::new(ShellInfo::default().backend(Backend::from_env()), std::sync::Arc::new(SystemWindows))
        .system(system)
        .app_id(APP_ID)
        .frame(frame);
    // The interface language the fonts are for: the saved preference, else the system's.
    let lang = {
        use pdfcraft_ui_egui::i18n::{AUTO, Lang, normalize_pref};
        let saved = pdfcraft_ui_egui::settings::open().get().behavior.language.clone();
        Lang::from_pref(saved.as_deref().and_then(normalize_pref).unwrap_or(AUTO))
    };
    craft::ui::shell::embed::install(&cc.egui_ctx, spec, &pdfcraft_ui_egui::fonts::ui_fonts(lang))
        .map(drop)
        .map_err(|error| format!("the runtime could not be installed: {error}"))
}

/// PdfCraft's interface as the desktop app creates it (`app_creator` in `upstream/apps/pdfcraft`),
/// minus what Android has no use for: the single-instance socket, the control channel, Apple
/// events, system printers (Android's print dialog stands in) and update checks (the store
/// updates).
pub fn create(cc: &eframe::CreationContext<'_>, launch: &Launch) -> Result<PdfCraftApp, String> {
    pdfcraft_ui_egui::product::set(product());
    install_runtime(cc)?;
    let ctx = cc.egui_ctx.clone();
    let wake = craft::host::Wake::new(move || ctx.request_repaint());
    let (intake, sender) = craft::platform::open::FileIntake::new(wake);
    // "Open with", "Share" and drops from the activity arrive as the desktop's second launches do.
    #[cfg(target_os = "android")]
    {
        craft_android::android::events::set_context(cc.egui_ctx.clone());
        craft_android::android::events::on_open(move |paths| sender.open(paths.into_iter().map(std::path::PathBuf::from).collect()));
    }
    #[cfg(not(target_os = "android"))]
    drop(sender);
    let mut app = PdfCraftApp::with_intake(&cc.egui_ctx, intake);
    app.units = pdfcraft_ui_egui::units::Unit::system();
    let settings = pdfcraft_ui_egui::settings::open();
    app.apply_settings(settings.get());
    app.attach_settings(settings);
    app.set_startup_update_check(false);
    app.ocr_verify.dictionary_dir = pdfcraft_ui_egui::settings::dictionary_dir();
    match &cc.wgpu_render_state {
        Some(state) => {
            let adapter = state.adapter.get_info();
            let line = format!("renderer wgpu, {} ({:?}, {:?})", adapter.name, adapter.device_type, adapter.backend);
            log::info!("dexpdfcraft: {line}");
            #[cfg(target_os = "android")]
            craft_android::android::diag(&line);
        }
        None => {
            log::info!("dexpdfcraft: renderer OpenGL ES (glow)");
            #[cfg(target_os = "android")]
            craft_android::android::diag("renderer OpenGL ES (glow)");
        }
    }
    // Print jobs go to Android's print dialog; the spool files live in the cache.
    #[cfg(target_os = "android")]
    {
        let cache = std::env::var_os("XDG_CACHE_HOME").map_or_else(std::env::temp_dir, std::path::PathBuf::from);
        crate::android::print::install(&mut app, cache.join("print"));
    }
    app.reopen_last_files(&launch.files);
    for file in &launch.files {
        app.open_path(file);
    }
    let first_time = match &launch.sample_marker {
        None => true,
        Some(marker) if marker.exists() => false,
        Some(marker) => {
            // Only the first start shows the sample.
            if let Some(dir) = marker.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Err(e) = std::fs::write(marker, b"") {
                log::warn!("dexpdfcraft: {}: {e}", marker.display());
            }
            true
        }
    };
    if launch.sample
        && launch.files.is_empty()
        && first_time
        && let Err(e) = app.open_bytes(&cc.egui_ctx, "DexPdfCraft sample.pdf", None, crate::SAMPLE_PDF.to_vec())
    {
        log::warn!("dexpdfcraft: sample: {e}");
    }
    Ok(app)
}
