//! Descarga de los idiomas de Tesseract y del paquete OCRia-nano.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use crate::paths::DataDirs;

/// Los mismos modelos que LiteParse descarga por su cuenta (`tessdata_best`).
const TESSDATA_BASE_URL: &str = "https://github.com/tesseract-ocr/tessdata_best/raw/main";

/// Idiomas de Tesseract que ofrece la app: (código, nombre).
pub const LANGUAGES: &[(&str, &str)] = &[("spa", "Español"), ("eng", "Inglés")];

pub fn tessdata_file(dirs: &DataDirs, code: &str) -> PathBuf {
    dirs.tessdata.join(format!("{code}.traineddata"))
}

pub fn tessdata_installed(dirs: &DataDirs, code: &str) -> bool {
    std::fs::metadata(tessdata_file(dirs, code)).is_ok_and(|m| m.len() > 1024)
}

/// Estado de OCRia-nano: `Some(versión)` si el paquete está completo.
pub fn ocria_installed() -> Option<String> {
    liteparse::models::list()
        .into_iter()
        .find(|p| p.complete)
        .map(|p| p.version.unwrap_or_else(|| "?".into()))
}

/// Descarga `<code>.traineddata`. `progress(bytes, total)` se llama durante la descarga.
pub fn download_tessdata(
    dirs: &DataDirs,
    code: &str,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<(), String> {
    std::fs::create_dir_all(&dirs.tessdata).map_err(|e| e.to_string())?;
    let url = format!("{TESSDATA_BASE_URL}/{code}.traineddata");
    let dest = tessdata_file(dirs, code);
    download(&url, &dest, progress)
}

fn download(
    url: &str,
    dest: &Path,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<(), String> {
    // Certificados del sistema: funciona también detrás de proxies corporativos o antivirus que
    // inspeccionan HTTPS con su propia autoridad.
    let tls = ureq::tls::TlsConfig::builder()
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    let agent: ureq::Agent = ureq::Agent::config_builder().tls_config(tls).build().into();
    let mut resp = agent
        .get(url)
        .call()
        .map_err(|e| format!("no se pudo descargar {url}: {e}"))?;
    let total = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    let tmp = dest.with_extension("descargando");
    let mut out = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
    let mut reader = resp.body_mut().with_config().limit(512 * 1024 * 1024).reader();
    let mut buf = vec![0u8; 64 * 1024];
    let mut done = 0u64;
    loop {
        let n = reader.read(&mut buf).map_err(|e| format!("descarga interrumpida: {e}"))?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        done += n as u64;
        progress(done, total);
    }
    out.flush().map_err(|e| e.to_string())?;
    drop(out);
    if let Some(t) = total
        && t != done
    {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("descarga incompleta ({done} de {t} bytes)"));
    }
    std::fs::rename(&tmp, dest).map_err(|e| e.to_string())
}

/// Instala OCRia-nano (modelos + ONNX Runtime, comprobados con sha256) desde internet o, con
/// `from`, desde una carpeta que ya tenga los archivos del paquete.
pub async fn pull_ocria(from: Option<PathBuf>) -> Result<PathBuf, String> {
    let opts = liteparse::models::PullOptions { from, quiet: true };
    liteparse::models::pull("ocria-nano", &opts)
        .await
        .map_err(|e| e.to_string())
}
