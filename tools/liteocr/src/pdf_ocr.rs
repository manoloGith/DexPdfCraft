//! PDF con capa de texto: añade el texto que reconoció el OCR, invisible (modo de texto 3), sobre
//! cada página del PDF original. El aspecto del documento no cambia, pero se puede buscar,
//! seleccionar y copiar texto.

use std::path::Path;

use liteparse::types::ParsedPage;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream};

const FONT_NAME: &[u8] = b"LiteOcrF";

/// Escribe en `out` el PDF `pdf` con el texto OCR de `pages` superpuesto. Devuelve cuántas palabras
/// o líneas se añadieron.
pub fn write_searchable_pdf(pdf: &[u8], pages: &[ParsedPage], out: &Path) -> Result<usize, String> {
    let mut doc = Document::load_mem(pdf).map_err(|e| format!("no se pudo leer el PDF: {e}"))?;
    if doc.is_encrypted() {
        return Err("el PDF está protegido con contraseña; no se puede añadir la capa de texto".into());
    }
    let font_id = doc.add_object(font_dict());
    let page_ids = doc.get_pages();
    let mut added = 0;

    for page in pages {
        let Some(&page_id) = page_ids.get(&(page.page_number as u32)) else {
            continue;
        };
        let geo = PageGeometry::read(&doc, page_id, page.page_width, page.page_height);
        let content = text_layer(page, &geo);
        if content.runs == 0 {
            continue;
        }
        added += content.runs;
        add_font_resource(&mut doc, page_id, font_id)?;
        append_contents(&mut doc, page_id, content.bytes)?;
    }

    doc.compress();
    doc.save(out).map_err(|e| format!("no se pudo guardar {}: {e}", out.display()))?;
    Ok(added)
}

fn font_dict() -> Dictionary {
    let mut d = Dictionary::new();
    d.set("Type", Object::Name(b"Font".to_vec()));
    d.set("Subtype", Object::Name(b"Type1".to_vec()));
    d.set("BaseFont", Object::Name(b"Helvetica".to_vec()));
    d.set("Encoding", Object::Name(b"WinAnsiEncoding".to_vec()));
    d
}

/// Atributo de página, buscando también en los nodos padre (Resources, MediaBox, CropBox y
/// Rotate se heredan).
fn inherited(doc: &Document, page_id: ObjectId, key: &[u8]) -> Option<Object> {
    let mut id = page_id;
    for _ in 0..64 {
        let dict = doc.get_dictionary(id).ok()?;
        if let Ok(v) = dict.get(key) {
            return Some(v.clone());
        }
        id = dict.get(b"Parent").ok()?.as_reference().ok()?;
    }
    None
}

fn deref<'a>(doc: &'a Document, obj: &'a Object) -> &'a Object {
    match obj {
        Object::Reference(id) => doc.get_object(*id).unwrap_or(obj),
        o => o,
    }
}

fn number(o: &Object) -> Option<f32> {
    match o {
        Object::Integer(i) => Some(*i as f32),
        Object::Real(r) => Some(*r),
        _ => None,
    }
}

/// Cómo pasar de las coordenadas de LiteParse (puntos, origen arriba a la izquierda de la página
/// tal como se ve, con su rotación aplicada) al espacio de usuario del PDF.
struct PageGeometry {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    rotate: i64,
    /// puntos de usuario por punto de LiteParse
    scale: f32,
}

impl PageGeometry {
    fn read(doc: &Document, page_id: ObjectId, view_w: f32, view_h: f32) -> Self {
        let rect = |key: &[u8]| -> Option<[f32; 4]> {
            let obj = inherited(doc, page_id, key)?;
            let arr = deref(doc, &obj).as_array().ok()?;
            let v: Vec<f32> = arr.iter().filter_map(|o| number(deref(doc, o))).collect();
            (v.len() == 4).then(|| [v[0], v[1], v[2], v[3]])
        };
        let media = rect(b"MediaBox").unwrap_or([0.0, 0.0, 612.0, 792.0]);
        let crop = rect(b"CropBox").unwrap_or(media);
        let (x0, x1) = (crop[0].min(crop[2]), crop[0].max(crop[2]));
        let (y0, y1) = (crop[1].min(crop[3]), crop[1].max(crop[3]));
        let rotate = inherited(doc, page_id, b"Rotate")
            .and_then(|o| number(deref(doc, &o)))
            .map(|r| (r as i64).rem_euclid(360))
            .unwrap_or(0);
        let user_w = if rotate == 90 || rotate == 270 { y1 - y0 } else { x1 - x0 };
        let scale = if view_w > 0.0 && user_w > 0.0 { user_w / view_w } else { 1.0 };
        let _ = view_h;
        PageGeometry { x0, y0, x1, y1, rotate, scale }
    }

    /// Punto (u, v) de la vista → (x, y) de usuario.
    fn point(&self, u: f32, v: f32) -> (f32, f32) {
        let (u, v) = (u * self.scale, v * self.scale);
        match self.rotate {
            90 => (self.x0 + v, self.y0 + u),
            180 => (self.x1 - u, self.y0 + v),
            270 => (self.x1 - v, self.y1 - u),
            _ => (self.x0 + u, self.y1 - v),
        }
    }

    /// Dirección de escritura (+u) y dirección "arriba" del glifo (−v) en espacio de usuario.
    fn axes(&self) -> ((f32, f32), (f32, f32)) {
        match self.rotate {
            90 => ((0.0, 1.0), (-1.0, 0.0)),
            180 => ((-1.0, 0.0), (0.0, -1.0)),
            270 => ((0.0, -1.0), (1.0, 0.0)),
            _ => ((1.0, 0.0), (0.0, 1.0)),
        }
    }
}

struct Layer {
    bytes: Vec<u8>,
    runs: usize,
}

fn text_layer(page: &ParsedPage, geo: &PageGeometry) -> Layer {
    let mut ops = String::new();
    let mut runs = 0;
    let (dir, up) = geo.axes();

    // Solo el texto que viene del OCR: el texto nativo del PDF ya es seleccionable.
    let boxes = page
        .text_items
        .iter()
        .filter(|it| it.confidence.is_some())
        .flat_map(|it| {
            if it.words.is_empty() {
                vec![(it.text.clone(), it.x, it.y, it.width, it.height)]
            } else {
                it.words
                    .iter()
                    .map(|w| (w.text.clone(), w.x, w.y, w.width, w.height))
                    .collect()
            }
        });

    for (text, x, y, w, h) in boxes {
        let text = text.trim();
        if text.is_empty() || w <= 0.0 || h <= 0.0 {
            continue;
        }
        let encoded = win_ansi(text);
        let natural = text_width(text); // ancho con tamaño 1
        if natural <= 0.0 {
            continue;
        }
        let size = h * geo.scale;
        let hscale = (w * geo.scale) / natural;
        // Línea base aproximada: el 78 % de la caja (Helvetica tiene ~0,21 de descendente).
        let (ox, oy) = geo.point(x, y + h * 0.78);
        let (a, b) = (dir.0 * hscale, dir.1 * hscale);
        let (c, d) = (up.0 * size, up.1 * size);
        ops.push_str(&format!(
            "{} {} {} {} {} {} Tm (",
            f(a),
            f(b),
            f(c),
            f(d),
            f(ox),
            f(oy)
        ));
        escape_into(&encoded, &mut ops);
        ops.push_str(") Tj\n");
        runs += 1;
    }

    if runs == 0 {
        return Layer { bytes: Vec::new(), runs: 0 };
    }
    let mut out = Vec::new();
    out.extend_from_slice(b"BT\n3 Tr\n/");
    out.extend_from_slice(FONT_NAME);
    out.extend_from_slice(b" 1 Tf\n");
    out.extend_from_slice(ops.as_bytes());
    out.extend_from_slice(b"ET\n");
    Layer { bytes: out, runs }
}

fn f(v: f32) -> String {
    let s = format!("{v:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-" { "0".into() } else { s.to_string() }
}

/// Cadena literal de PDF en ASCII: `(`, `)` y `\` van escapados y los bytes altos de WinAnsi se
/// escriben en octal.
fn escape_into(encoded: &[u8], out: &mut String) {
    for &b in encoded {
        match b {
            b'(' | b')' | b'\\' => {
                out.push('\\');
                out.push(b as char);
            }
            0x20..=0x7e => out.push(b as char),
            _ => out.push_str(&format!("\\{b:03o}")),
        }
    }
}

/// Codifica en WinAnsi (Windows-1252), que cubre español, inglés y el resto de lenguas de Europa
/// occidental. Lo que no cabe se escribe como `?`.
fn win_ansi(s: &str) -> Vec<u8> {
    s.chars()
        .map(|c| match c as u32 {
            0x20..=0x7e => c as u8,
            0xa0..=0xff => c as u8,
            _ => match c {
                '€' => 0x80,
                '‚' => 0x82,
                'ƒ' => 0x83,
                '„' => 0x84,
                '…' => 0x85,
                '†' => 0x86,
                '‡' => 0x87,
                'ˆ' => 0x88,
                '‰' => 0x89,
                'Š' => 0x8a,
                '‹' => 0x8b,
                'Œ' => 0x8c,
                'Ž' => 0x8e,
                '‘' => 0x91,
                '’' => 0x92,
                '“' => 0x93,
                '”' => 0x94,
                '•' => 0x95,
                '–' => 0x96,
                '—' => 0x97,
                '˜' => 0x98,
                '™' => 0x99,
                'š' => 0x9a,
                '›' => 0x9b,
                'œ' => 0x9c,
                'ž' => 0x9e,
                'Ÿ' => 0x9f,
                '\t' => b' ',
                _ => b'?',
            },
        })
        .collect()
}

/// Anchos de Helvetica (1/1000 em) para ASCII 32..=126.
const HELVETICA: [u16; 95] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, // sp .. /
    556, 556, 556, 556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556, // 0 .. ?
    1015, 667, 667, 722, 722, 667, 611, 778, 722, 278, 500, 667, 556, 833, 722, 778, // @ .. O
    667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 278, 278, 278, 469, 556, // P .. _
    333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500, 222, 833, 556, 556, // ` .. o
    556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584, // p .. ~
];

fn char_width(c: char) -> f32 {
    let base = match c {
        'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' => 'a',
        'é' | 'è' | 'ê' | 'ë' => 'e',
        'í' | 'ì' | 'î' | 'ï' => 'i',
        'ó' | 'ò' | 'ô' | 'ö' | 'õ' => 'o',
        'ú' | 'ù' | 'û' | 'ü' => 'u',
        'ñ' => 'n',
        'ç' => 'c',
        'Á' | 'À' | 'Â' | 'Ä' | 'Ã' | 'Å' => 'A',
        'É' | 'È' | 'Ê' | 'Ë' => 'E',
        'Í' | 'Ì' | 'Î' | 'Ï' => 'I',
        'Ó' | 'Ò' | 'Ô' | 'Ö' | 'Õ' => 'O',
        'Ú' | 'Ù' | 'Û' | 'Ü' => 'U',
        'Ñ' => 'N',
        'Ç' => 'C',
        '¿' => '?',
        '¡' => '!',
        '“' | '”' | '«' | '»' => '"',
        '‘' | '’' => '\'',
        '–' => '-',
        other => other,
    };
    match base as u32 {
        32..=126 => HELVETICA[(base as u32 - 32) as usize] as f32 / 1000.0,
        _ => 0.556,
    }
}

fn text_width(s: &str) -> f32 {
    s.chars().map(char_width).sum()
}

/// Añade la fuente al diccionario de recursos de la página. Los recursos efectivos (propios,
/// referenciados o heredados) se copian a la página para no tocar los de otras páginas.
fn add_font_resource(doc: &mut Document, page_id: ObjectId, font_id: ObjectId) -> Result<(), String> {
    let mut resources = match inherited(doc, page_id, b"Resources") {
        Some(obj) => deref(doc, &obj).as_dict().cloned().unwrap_or_default(),
        None => Dictionary::new(),
    };
    let mut fonts = match resources.get(b"Font") {
        Ok(obj) => deref(doc, obj).as_dict().cloned().unwrap_or_default(),
        Err(_) => Dictionary::new(),
    };
    fonts.set(FONT_NAME, Object::Reference(font_id));
    resources.set("Font", Object::Dictionary(fonts));
    let page = doc
        .get_object_mut(page_id)
        .and_then(Object::as_dict_mut)
        .map_err(|e| format!("página dañada: {e}"))?;
    page.set("Resources", Object::Dictionary(resources));
    Ok(())
}

/// Contenido nuevo = `q` + contenido original + `Q` + capa de texto, para que un estado gráfico
/// sin cerrar en el original no desplace el texto.
fn append_contents(doc: &mut Document, page_id: ObjectId, layer: Vec<u8>) -> Result<(), String> {
    let existing: Vec<Object> = match doc.get_dictionary(page_id).and_then(|d| d.get(b"Contents")) {
        Ok(Object::Array(a)) => a.clone(),
        Ok(Object::Reference(id)) => match doc.get_object(*id) {
            Ok(Object::Array(a)) => a.clone(),
            _ => vec![Object::Reference(*id)],
        },
        _ => Vec::new(),
    };
    let q = doc.add_object(Stream::new(Dictionary::new(), b"q\n".to_vec()));
    let big_q = doc.add_object(Stream::new(Dictionary::new(), b"\nQ\n".to_vec()));
    let text = doc.add_object(Stream::new(Dictionary::new(), layer));
    let mut contents = Vec::with_capacity(existing.len() + 3);
    contents.push(Object::Reference(q));
    contents.extend(existing);
    contents.push(Object::Reference(big_q));
    contents.push(Object::Reference(text));
    let page = doc
        .get_object_mut(page_id)
        .and_then(Object::as_dict_mut)
        .map_err(|e| format!("página dañada: {e}"))?;
    page.set("Contents", Object::Array(contents));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spanish_text_is_win_ansi() {
        assert_eq!(win_ansi("¿Año?"), vec![0xbf, b'A', 0xf1, b'o', b'?']);
        assert_eq!(win_ansi("€ “x”"), vec![0x80, b' ', 0x93, b'x', 0x94]);
    }

    #[test]
    fn escapes_parentheses_and_high_bytes() {
        let mut out = String::new();
        escape_into(&win_ansi("(ñ)\\"), &mut out);
        assert_eq!(out, "\\(\\361\\)\\\\");
    }

    #[test]
    fn rotation_maps_corners() {
        let g = PageGeometry { x0: 0.0, y0: 0.0, x1: 100.0, y1: 200.0, rotate: 90, scale: 1.0 };
        // Rotada 90°, la esquina superior izquierda visible es el origen del espacio de usuario.
        assert_eq!(g.point(0.0, 0.0), (0.0, 0.0));
        assert_eq!(g.point(200.0, 100.0), (100.0, 200.0));
        let g0 = PageGeometry { rotate: 0, ..g };
        assert_eq!(g0.point(0.0, 0.0), (0.0, 200.0));
    }
}
