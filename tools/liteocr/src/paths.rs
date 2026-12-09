//! Carpetas de la versión portable.
//!
//! Todo lo que la app descarga (idiomas de Tesseract, OCRia-nano y su ONNX Runtime) se guarda en
//! `data/` junto al ejecutable, para que la carpeta se pueda copiar a un USB u otro equipo. Si esa
//! carpeta no se puede escribir (por ejemplo en `C:\Program Files`), se usa la carpeta de datos
//! del usuario.

use std::path::{Path, PathBuf};

pub struct DataDirs {
    pub root: PathBuf,
    pub tessdata: PathBuf,
    pub models: PathBuf,
}

impl DataDirs {
    pub fn resolve() -> Self {
        let root = portable_root()
            .filter(|d| writable(d))
            .unwrap_or_else(user_root);
        DataDirs {
            tessdata: root.join("tessdata"),
            models: root.join("models"),
            root,
        }
    }

    pub fn ensure(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.tessdata)?;
        std::fs::create_dir_all(&self.models)
    }
}

fn portable_root() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    // En macOS, dentro de un .app, la carpeta portable es la que contiene el .app.
    let dir = match dir.ancestors().find(|a| a.extension().is_some_and(|e| e == "app")) {
        Some(app) => app.parent()?.to_path_buf(),
        None => dir.to_path_buf(),
    };
    Some(dir.join("data"))
}

fn user_root() -> PathBuf {
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"));
    #[cfg(all(not(windows), not(target_os = "macos")))]
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    base.unwrap_or_else(std::env::temp_dir).join("LiteOCR")
}

fn writable(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(".escritura");
    let ok = std::fs::write(&probe, b"ok").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}
