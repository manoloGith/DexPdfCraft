//! «Word con diseño (editable)»: reconstruye cada página del PDF en un .docx que conserva la
//! distribución del original y sigue siendo editable:
//!
//! - una sección de Word por página, con su tamaño y orientación, y márgenes del documento;
//! - tramos a varias columnas como columnas reales de Word (secciones continuas);
//! - posición vertical de cada párrafo (espacio anterior + interlineado exacto medido);
//! - sangrías, primera línea, alineación (izquierda, centro, derecha, justificado);
//! - fuente, tamaño, negrita, cursiva y color (del PDF o, en escaneos, medidos en la imagen);
//! - títulos con estilos «Título 1..6» (panel de navegación, índice);
//! - listas con su marcador original;
//! - tablas reales con anchos de columna, alto de fila, celdas combinadas, bordes y sombreado;
//! - logotipos, sellos, firmas y fotos recortados de la página y colocados en su sitio;
//! - encabezado y pie de página, con el número de página como campo.

use std::collections::HashMap;
use std::io::Write;
use std::path::Path;

use image::RgbImage;
use liteparse::layout::{LayoutBlock, LayoutCell};
use liteparse::types::{ParsedPage, TextItem};
use pulldown_cmark::{Event, Parser, Tag, TagEnd};

use crate::fonts::{self, Family};
use crate::raster::{Bx, Raster};

/// Entrada: las páginas analizadas por LiteParse (con `extract_blocks`) y, por página, la imagen
/// renderizada en PNG (`extract_screenshots`).
pub fn write_layout_docx(pages: &[ParsedPage], screenshots: &[Option<Vec<u8>>], out: &Path) -> Result<(), String> {
    let rasters: Vec<Option<Raster>> = pages
        .iter()
        .enumerate()
        .map(|(i, p)| {
            screenshots
                .get(i)
                .and_then(|s| s.as_ref())
                .and_then(|png| image::load_from_memory(png).ok())
                .map(|img| Raster::new(img.to_rgb8(), p.page_width))
        })
        .collect();
    let doc = analyze(pages, &rasters);
    let pkg = render(&doc, pages, &rasters)?;
    pkg.write(out)
}

// =====================================================================================
// Análisis
// =====================================================================================

#[derive(Debug, Clone, Copy, PartialEq)]
enum Align {
    Left,
    Center,
    Right,
    Justify,
}

impl Align {
    fn xml(self) -> &'static str {
        match self {
            Align::Left => "left",
            Align::Center => "center",
            Align::Right => "right",
            Align::Justify => "both",
        }
    }
}

/// Estilo de texto de un bloque.
#[derive(Debug, Clone)]
struct Style {
    font: String,
    size: f32,
    bold: bool,
    italic: bool,
    color: Option<[u8; 3]>,
}

#[derive(Debug, Clone, Default)]
struct Run {
    text: String,
    bold: bool,
    italic: bool,
    strike: bool,
    underline: bool,
    sup: bool,
    sub: bool,
    link: Option<String>,
}

#[derive(Debug, Clone)]
struct ParaSpec {
    runs: Vec<Run>,
    heading: Option<u8>,
    style: Style,
    /// cajas de cada línea, en orden
    lines: Vec<Bx>,
    /// marcador de lista («1.», «a)», «•»)
    marker: Option<String>,
    mono: bool,
}

#[derive(Debug, Clone)]
struct CellSpec {
    row: usize,
    col: usize,
    rowspan: usize,
    colspan: usize,
    text: String,
    style: Style,
    align: Align,
    shade: Option<[u8; 3]>,
}

#[derive(Debug, Clone)]
struct TableSpec {
    /// límites de columna (x) y fila (y) en pt
    xs: Vec<f32>,
    ys: Vec<f32>,
    cells: Vec<CellSpec>,
    header_rows: usize,
    borders: bool,
}

#[derive(Debug, Clone)]
enum Kind {
    Para(ParaSpec),
    Table(TableSpec),
    Rule,
}

#[derive(Debug, Clone)]
struct Elem {
    bx: Bx,
    kind: Kind,
}

#[derive(Debug, Clone)]
struct Figure {
    bx: Bx,
}

struct PageLayout {
    width: f32,
    height: f32,
    body: Vec<Elem>,
    figures: Vec<Figure>,
    header: Vec<ParaSpec>,
    footer: Vec<ParaSpec>,
}

struct DocLayout {
    pages: Vec<PageLayout>,
    margins: Margins,
    base: Style,
    total_pages: usize,
}

#[derive(Debug, Clone, Copy)]
struct Margins {
    left: f32,
    right: f32,
    top: f32,
    bottom: f32,
    header: f32,
    footer: f32,
}

fn bx_of(r: &liteparse::types::Rect) -> Bx {
    Bx::new(r.x, r.y, r.width, r.height)
}

fn item_bx(t: &TextItem) -> Bx {
    Bx::new(t.x, t.y, t.width, t.height)
}

fn is_text_kind(k: &str) -> bool {
    matches!(k, "heading" | "paragraph" | "list_item" | "code" | "grid_fallback" | "page_header" | "page_footer")
}

fn is_table_kind(k: &str) -> bool {
    matches!(k, "table" | "merged_table")
}

/// Texto plano de un bloque (para comparar encabezados y pies entre páginas).
fn block_plain(b: &LayoutBlock) -> String {
    if let Some(t) = &b.text {
        return t.clone();
    }
    b.lines.as_ref().map(|l| l.join(" ")).unwrap_or_default()
}

fn norm_key(s: &str) -> String {
    let mut out = String::new();
    let mut last_hash = false;
    for c in s.to_lowercase().chars() {
        if c.is_ascii_digit() {
            if !last_hash {
                out.push('#');
            }
            last_hash = true;
        } else if c.is_alphanumeric() {
            out.push(c);
            last_hash = false;
        }
    }
    out
}

fn is_page_number_text(s: &str) -> bool {
    let k = norm_key(s);
    matches!(k.as_str(), "#" | "página#" | "pagina#" | "page#" | "pág#" | "pag#" | "#de#" | "#of#" | "página#de#" | "pagina#de#" | "page#of#" | "p#" | "pág#de#")
}

/// Datos del documento para estimar estilos de texto escaneado.
struct OcrCalib {
    body_family: Family,
    heading_family: Family,
    /// alto de la caja de OCR / tamaño de letra (para líneas cortas)
    h_ratio: f32,
}

/// Grosor medio del trazo del texto normal de cada página (para detectar negrita).
fn page_stroke(page: &ParsedPage, r: &Raster) -> Option<f32> {
    let mut v: Vec<(f32, f32)> = page
        .text_items
        .iter()
        .filter(|t| t.confidence.is_some() && t.text.chars().count() >= 12)
        .filter_map(|t| r.stroke_width(&item_bx(t)).map(|s| (s, t.text.chars().count() as f32)))
        .collect();
    weighted_median(&mut v)
}

fn weighted_median(v: &mut [(f32, f32)]) -> Option<f32> {
    weighted_quantile(v, 0.5)
}

/// Cuantil `q` (0–1) de valores con peso.
fn weighted_quantile(v: &mut [(f32, f32)], q: f32) -> Option<f32> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| a.0.total_cmp(&b.0));
    let total: f32 = v.iter().map(|x| x.1).sum();
    let mut acc = 0.0;
    for (val, w) in v.iter() {
        acc += w;
        if acc >= total * q {
            return Some(*val);
        }
    }
    v.last().map(|x| x.0)
}

fn median(v: &mut [f32]) -> Option<f32> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    Some(v[v.len() / 2])
}

/// Elige serif/sans por los remates: en Times la tinta se concentra en la línea base y en la
/// línea media (pies y cabezas de los trazos); en Arial, no. Con escaneos borrosos e inclinados
/// es más fiable que comparar la altura de las minúsculas.
fn calibrate_ocr(pages: &[ParsedPage], rasters: &[Option<Raster>]) -> OcrCalib {
    // (suma de puntuaciones × caracteres, caracteres) para el cuerpo y para los títulos.
    let (mut body, mut head) = ((0f32, 0f32), (0f32, 0f32));
    let mut ratios: Vec<f32> = Vec::new();
    for (p, r) in pages.iter().zip(rasters) {
        let heading_items: Vec<usize> = p
            .blocks
            .iter()
            .flatten()
            .filter(|b| b.kind == "heading")
            .flat_map(|b| b.text_item_indices.iter().copied())
            .collect();
        for (i, t) in p.text_items.iter().enumerate() {
            if t.confidence.is_none() {
                continue;
            }
            let n = t.text.trim().chars().count();
            if n < 6 {
                continue;
            }
            if n >= 25 {
                if let Some(ss) = fonts::size_from_width(&t.text, t.width, Family::Serif, false) {
                    ratios.push(t.height / ss);
                }
            }
            let Some(r) = r else { continue };
            let Some(score) = r.serif_score(&item_bx(t)) else { continue };
            if std::env::var_os("LITEOCR_DEBUG").is_some() {
                eprintln!("remates {score:5.2} | {}", t.text);
            }
            let acc = if heading_items.contains(&i) { &mut head } else { &mut body };
            acc.0 += score * n as f32;
            acc.1 += n as f32;
        }
    }
    let mean = |a: (f32, f32)| (a.1 >= 20.0).then(|| a.0 / a.1);
    let body_family = match mean(body) {
        Some(m) if m < 1.0 => Family::Sans,
        _ => Family::Serif,
    };
    // La negrita emborrona los remates: los títulos solo cambian de familia con indicios claros.
    let heading_family = match mean(head) {
        Some(m) if m < 0.88 => Family::Sans,
        Some(m) if m > 1.12 => Family::Serif,
        _ => body_family,
    };
    OcrCalib { body_family, heading_family, h_ratio: median(&mut ratios).unwrap_or(1.4).clamp(1.0, 2.5) }
}

fn color_from_argb(s: &str) -> Option<[u8; 3]> {
    let h = s.trim_start_matches('#');
    let h = if h.len() == 8 { &h[2..] } else { h };
    if h.len() != 6 {
        return None;
    }
    let p = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
    let c = [p(0)?, p(2)?, p(4)?];
    // negro o casi negro: sin color
    if c.iter().all(|&v| v < 40) { None } else { Some(c) }
}

/// Estilo de un conjunto de fragmentos de texto (un bloque, una celda).
fn style_of(
    items: &[&TextItem],
    fallback_text: &str,
    fallback_box: Option<Bx>,
    heading: bool,
    block_bold: bool,
    block_italic: bool,
    calib: &OcrCalib,
    raster: Option<&Raster>,
    stroke: Option<f32>,
    base_size: f32,
) -> Style {
    let native: Vec<&&TextItem> = items.iter().filter(|t| t.confidence.is_none() && t.font_name.is_some()).collect();
    if !native.is_empty() {
        let mut fams: HashMap<String, f32> = HashMap::new();
        let mut sizes: Vec<(f32, f32)> = Vec::new();
        let (mut bold_w, mut italic_w, mut tot) = (0.0, 0.0, 0.0);
        let mut colors: HashMap<[u8; 3], f32> = HashMap::new();
        for t in &native {
            let w = t.text.chars().count().max(1) as f32;
            let f = fonts::parse_pdf_font(t.font_name.as_deref().unwrap_or(""), t.font_flags);
            *fams.entry(f.family.clone()).or_default() += w;
            if f.bold || t.font_weight.is_some_and(|x| x >= 600) {
                bold_w += w;
            }
            if f.italic {
                italic_w += w;
            }
            tot += w;
            if let Some(s) = t.font_size.filter(|s| *s > 1.0) {
                sizes.push((s, w));
            }
            if let Some(c) = t.fill_color.as_deref().and_then(color_from_argb) {
                *colors.entry(c).or_default() += w;
            } else {
                *colors.entry([0, 0, 0]).or_default() += w;
            }
        }
        let font = fams.into_iter().max_by(|a, b| a.1.total_cmp(&b.1)).map(|x| x.0).unwrap_or_else(|| "Times New Roman".into());
        let color = colors.into_iter().max_by(|a, b| a.1.total_cmp(&b.1)).map(|x| x.0).filter(|c| *c != [0, 0, 0]);
        return Style {
            font,
            size: fonts::round_size(weighted_median(&mut sizes).unwrap_or(base_size)),
            bold: block_bold || bold_w > tot * 0.6,
            italic: block_italic || italic_w > tot * 0.6,
            color,
        };
    }

    // Texto escaneado.
    let family = if heading { calib.heading_family } else { calib.body_family };
    let boxes: Vec<Bx> = if items.is_empty() { fallback_box.into_iter().collect() } else { items.iter().map(|t| item_bx(t)).collect() };
    let union = boxes.iter().copied().reduce(|a, b| a.union(&b));
    let bold = block_bold
        || match (raster, stroke) {
            (Some(r), Some(base)) => {
                let mut v: Vec<(f32, f32)> = boxes.iter().filter_map(|b| r.stroke_width(b).map(|s| (s, b.w))).collect();
                weighted_median(&mut v).is_some_and(|s| s > base * 1.28)
            }
            _ => false,
        };
    let mut sizes: Vec<(f32, f32)> = Vec::new();
    if items.is_empty() {
        if let Some(b) = fallback_box {
            sizes.extend(size_for_box(fallback_text, &b, family, bold, calib, base_size).map(|s| (s, 1.0)));
        }
    } else {
        for t in items {
            let n = t.text.trim().chars().count();
            let s = if n >= 6 {
                fonts::size_from_width(&t.text, t.width, family, bold)
            } else {
                Some(t.height / calib.h_ratio)
            };
            if let Some(s) = s {
                sizes.push((s, n.max(1) as f32));
            }
        }
    }
    // En un párrafo justificado las líneas se estiran y su ancho exagera el tamaño: la última
    // (natural) es la más estrecha, así que se toma el cuartil inferior.
    let size = if sizes.len() >= 3 { weighted_quantile(&mut sizes, 0.25) } else { weighted_median(&mut sizes) };
    let mut size = size.unwrap_or(base_size).clamp(5.0, 72.0);
    // Cerca del tamaño del cuerpo: es el del cuerpo (base_size = 0 mientras se calcula).
    if !heading && base_size > 0.0 && (size - base_size).abs() / base_size < 0.1 {
        size = base_size;
    }
    let color = match (raster, union) {
        (Some(r), Some(u)) => r.text_color(&u),
        _ => None,
    };
    Style { font: family.word_name().into(), size: fonts::round_size(size), bold, italic: block_italic, color }
}

/// Tamaño para un texto que ocupa una caja de varias líneas (celdas de tabla de OCR).
fn size_for_box(text: &str, b: &Bx, family: Family, bold: bool, calib: &OcrCalib, base: f32) -> Option<f32> {
    let em = fonts::text_width_em(text.trim(), family, bold);
    if em < 1.0 {
        return Some((b.h / calib.h_ratio).clamp(5.0, base * 1.5));
    }
    let mut best: Option<(f32, f32)> = None;
    for k in 1..=6 {
        let s = b.w * k as f32 / em;
        let expected_h = s * calib.h_ratio + (k as f32 - 1.0) * s * 1.15;
        let err = (expected_h - b.h).abs() / b.h;
        if best.is_none_or(|(e, _)| err < e) {
            best = Some((err, s));
        }
    }
    let s = best?.1;
    // Las celdas suelen ir al tamaño del cuerpo: si está cerca, se usa ese.
    Some(if (s - base).abs() / base < 0.18 { base } else { s.clamp(5.0, base * 2.0) })
}

/// Agrupa fragmentos en líneas (por la coordenada vertical de su centro).
fn group_lines(items: &[&TextItem]) -> Vec<(Bx, String)> {
    let mut v: Vec<&TextItem> = items.to_vec();
    v.sort_by(|a, b| (a.y + a.height / 2.0).total_cmp(&(b.y + b.height / 2.0)));
    let mut lines: Vec<(Bx, Vec<&TextItem>)> = Vec::new();
    for t in v {
        let c = t.y + t.height / 2.0;
        match lines.last_mut() {
            Some((b, its)) if (c - (b.y + b.h / 2.0)).abs() < t.height.min(b.h) * 0.45 => {
                *b = b.union(&item_bx(t));
                its.push(t);
            }
            _ => lines.push((item_bx(t), vec![t])),
        }
    }
    lines
        .into_iter()
        .map(|(b, mut its)| {
            its.sort_by(|a, b| a.x.total_cmp(&b.x));
            (b, its.iter().map(|t| t.text.trim()).collect::<Vec<_>>().join(" "))
        })
        .collect()
}

/// Cifra: `1.234,5`, `-12 %`, `(3.100)`, `7,5 €`.
fn is_number(s: &str) -> bool {
    let t = s.trim();
    t.chars().any(|c| c.is_ascii_digit())
        && t.chars().all(|c| c.is_ascii_digit() || " .,%€$-+()−".contains(c))
}

/// Texto formado solo por marcadores de lista (`1. 2. 3.`, `• •`).
fn is_marker_only(s: &str) -> bool {
    let mut n = 0;
    for w in s.split_whitespace() {
        if list_marker(&format!("{w} x")).is_none_or(|(m, _)| m != w) {
            return false;
        }
        n += 1;
    }
    n > 0
}

/// `1.`, `2)`, `a)`, `iv.`, `•`, `-`, `–` al principio de una línea.
fn list_marker(s: &str) -> Option<(String, String)> {
    let s = s.trim_start();
    let mut chars = s.char_indices();
    let (_, first) = chars.next()?;
    if matches!(first, '•' | '·' | '-' | '–' | '—' | '*' | '▪' | '■' | '○' | '◦' | '➢' | '✓') {
        let rest = s[first.len_utf8()..].trim_start();
        return (!rest.is_empty()).then(|| (first.to_string(), rest.to_string()));
    }
    let end = s.find([' ', '\t'])?;
    let tok = &s[..end];
    let body = tok.strip_suffix('.').or_else(|| tok.strip_suffix(')'))?;
    let ok = (!body.is_empty() && body.len() <= 3 && body.chars().all(|c| c.is_ascii_digit()))
        || (body.len() == 1 && body.chars().all(|c| c.is_ascii_lowercase()))
        || (!body.is_empty() && body.len() <= 4 && body.chars().all(|c| matches!(c, 'i' | 'v' | 'x')));
    ok.then(|| (tok.to_string(), s[end..].trim_start().to_string()))
}

/// Texto Markdown en línea (negrita, cursiva, enlaces, tachado, `<u>`, `<sup>`) → tramos.
fn md_runs(text: &str) -> Vec<Run> {
    let mut t = text.replace('\n', " ");
    // Que el texto no se lea como bloque de Markdown (lista, título, cita, código sangrado).
    let trimmed = t.trim_start().to_string();
    t = trimmed;
    let needs_escape = t.starts_with(['#', '>', '-', '+', '*', '=', '|'])
        || t.split_once(' ').is_some_and(|(a, _)| {
            (a.ends_with('.') || a.ends_with(')')) && a[..a.len() - 1].chars().all(|c| c.is_ascii_digit()) && a.len() > 1
        });
    if needs_escape {
        if let Some(pos) = t.find(|c: char| matches!(c, '#' | '>' | '-' | '+' | '*' | '=' | '|' | '.' | ')')) {
            t.insert(pos, '\\');
        }
    }
    let mut runs: Vec<Run> = Vec::new();
    let (mut b, mut i, mut s, mut u, mut sup, mut sub) = (0, 0, 0, 0, 0, 0);
    let mut link: Option<String> = None;
    let push = |runs: &mut Vec<Run>, txt: &str, cur: &Run| {
        if txt.is_empty() {
            return;
        }
        match runs.last_mut() {
            Some(last)
                if last.bold == cur.bold
                    && last.italic == cur.italic
                    && last.strike == cur.strike
                    && last.underline == cur.underline
                    && last.sup == cur.sup
                    && last.sub == cur.sub
                    && last.link == cur.link =>
            {
                last.text.push_str(txt)
            }
            _ => runs.push(Run { text: txt.to_string(), ..cur.clone() }),
        }
    };
    for ev in Parser::new_ext(&t, pulldown_cmark::Options::ENABLE_STRIKETHROUGH) {
        match ev {
            Event::Start(Tag::Strong) => b += 1,
            Event::End(TagEnd::Strong) => b -= 1,
            Event::Start(Tag::Emphasis) => i += 1,
            Event::End(TagEnd::Emphasis) => i -= 1,
            Event::Start(Tag::Strikethrough) => s += 1,
            Event::End(TagEnd::Strikethrough) => s -= 1,
            Event::Start(Tag::Link { dest_url, .. }) => link = Some(dest_url.to_string()),
            Event::End(TagEnd::Link) => link = None,
            Event::InlineHtml(h) | Event::Html(h) => {
                let h = h.to_ascii_lowercase();
                match h.trim() {
                    "<u>" => u += 1,
                    "</u>" => u -= 1,
                    "<sup>" => sup += 1,
                    "</sup>" => sup -= 1,
                    "<sub>" => sub += 1,
                    "</sub>" => sub -= 1,
                    x if x.starts_with("<br") => {
                        let cur = Run { bold: b > 0, italic: i > 0, strike: s > 0, underline: u > 0, sup: sup > 0, sub: sub > 0, link: link.clone(), ..Default::default() };
                        push(&mut runs, "\n", &cur);
                    }
                    _ => {}
                }
            }
            Event::Text(x) | Event::Code(x) | Event::InlineMath(x) | Event::DisplayMath(x) => {
                let cur = Run { bold: b > 0, italic: i > 0, strike: s > 0, underline: u > 0, sup: sup > 0, sub: sub > 0, link: link.clone(), ..Default::default() };
                push(&mut runs, &x, &cur);
            }
            Event::SoftBreak | Event::HardBreak => {
                let cur = Run { bold: b > 0, italic: i > 0, link: link.clone(), ..Default::default() };
                push(&mut runs, " ", &cur);
            }
            _ => {}
        }
    }
    if runs.is_empty() && !text.trim().is_empty() {
        runs.push(Run { text: text.trim().to_string(), ..Default::default() });
    }
    runs
}

/// Separa en elementos de lista las líneas que empiezan con marcador (`1.`, `•`…); las
/// demás continúan el elemento anterior. `None` si no hay al menos dos elementos.
fn split_marked_lines(lines: &[(Bx, String)], style: &Style) -> Option<Vec<Elem>> {
    if lines.len() < 2 || list_marker(&lines[0].1).is_none() {
        return None;
    }
    let mut out: Vec<Elem> = Vec::new();
    for (lb, txt) in lines {
        match list_marker(txt) {
            Some((m, rest)) => out.push(Elem {
                bx: *lb,
                kind: Kind::Para(ParaSpec {
                    runs: plain_runs(&rest),
                    heading: None,
                    style: style.clone(),
                    lines: vec![*lb],
                    marker: Some(m),
                    mono: false,
                }),
            }),
            None => match out.last_mut() {
                // continuación del elemento anterior
                Some(Elem { bx, kind: Kind::Para(p) }) => {
                    *bx = bx.union(lb);
                    p.lines.push(*lb);
                    if let Some(r) = p.runs.last_mut() {
                        r.text.push(' ');
                        r.text.push_str(txt);
                    }
                }
                _ => return None,
            },
        }
    }
    (out.len() >= 2).then_some(out)
}

fn plain_runs(text: &str) -> Vec<Run> {
    vec![Run { text: text.to_string(), ..Default::default() }]
}

struct PageCtx<'a> {
    page: &'a ParsedPage,
    raster: Option<&'a Raster>,
    stroke: Option<f32>,
    calib: &'a OcrCalib,
    base_size: f32,
}

impl PageCtx<'_> {
    fn items(&self, idx: &[usize]) -> Vec<&TextItem> {
        idx.iter().filter_map(|&i| self.page.text_items.get(i)).collect()
    }

    /// Fragmentos de texto cuyo centro cae dentro de la caja.
    fn items_in(&self, b: &Bx) -> Vec<&TextItem> {
        let r = b.inflate(1.5);
        self.page
            .text_items
            .iter()
            .filter(|t| !t.text.trim().is_empty())
            .filter(|t| {
                let (cx, cy) = (t.x + t.width / 2.0, t.y + t.height / 2.0);
                cx >= r.x && cx <= r.right() && cy >= r.y && cy <= r.bottom()
            })
            .collect()
    }

    /// Lista partida en dos bloques: uno con los marcadores (`1. 2. 3.`) y otro con los textos.
    fn split_list(&self, markers: &LayoutBlock, body: &LayoutBlock) -> Vec<Elem> {
        let mut marks: Vec<(f32, String)> = self
            .items(&markers.text_item_indices)
            .iter()
            .flat_map(|t| t.text.split_whitespace().map(move |w| (t.y + t.height / 2.0, w.to_string())))
            .collect();
        if marks.is_empty() {
            return Vec::new();
        }
        marks.sort_by(|a, b| a.0.total_cmp(&b.0));
        let items = self.items(&body.text_item_indices);
        let style = self.style(&items, body.text.as_deref().unwrap_or(""), body.bbox.as_ref().map(bx_of), false, body.bold, body.italic);
        let mut out: Vec<(String, Vec<Bx>, String)> = Vec::new();
        for (lb, txt) in group_lines(&items) {
            let cy = lb.y + lb.h / 2.0;
            let k = marks.iter().rposition(|m| m.0 <= cy + lb.h * 0.5).unwrap_or(0);
            match out.iter_mut().find(|o| o.0 == format!("{k}")) {
                Some(o) => {
                    o.1.push(lb);
                    o.2.push(' ');
                    o.2.push_str(&txt);
                }
                None => out.push((format!("{k}"), vec![lb], txt)),
            }
        }
        out.into_iter()
            .map(|(k, lines, text)| {
                let m = marks[k.parse::<usize>().unwrap_or(0)].1.clone();
                let bx = lines.iter().copied().reduce(|a, b| a.union(&b)).unwrap_or(Bx::new(0.0, 0.0, 0.0, 0.0));
                Elem {
                    bx,
                    kind: Kind::Para(ParaSpec { runs: plain_runs(&text), heading: None, style: style.clone(), lines, marker: Some(m), mono: false }),
                }
            })
            .collect()
    }

    fn style(&self, items: &[&TextItem], text: &str, bx: Option<Bx>, heading: bool, bold: bool, italic: bool) -> Style {
        style_of(items, text, bx, heading, bold, italic, self.calib, self.raster, self.stroke, self.base_size)
    }

    /// Párrafos (uno o varios) de un bloque de texto.
    fn paragraphs(&self, b: &LayoutBlock) -> Vec<Elem> {
        let bb = b.bbox.as_ref().map(bx_of).unwrap_or(Bx::new(0.0, 0.0, 0.0, 0.0));
        let items = self.items(&b.text_item_indices);
        let heading = b.kind == "heading";
        let style = self.style(&items, b.text.as_deref().unwrap_or(""), Some(bb), heading, b.bold, b.italic);
        let lines = group_lines(&items);
        let line_boxes: Vec<Bx> = if lines.is_empty() { vec![bb] } else { lines.iter().map(|l| l.0).collect() };

        match b.kind.as_str() {
            "code" | "grid_fallback" => {
                let src = b.lines.clone().unwrap_or_default();
                let mut st = style.clone();
                if b.kind == "code" {
                    st.font = "Courier New".into();
                }
                let runs = vec![Run { text: src.join("\n"), ..Default::default() }];
                vec![Elem {
                    bx: bb,
                    kind: Kind::Para(ParaSpec { runs, heading: None, style: st, lines: line_boxes, marker: None, mono: true }),
                }]
            }
            "list_item" => {
                // Varios elementos de lista que el modelo ha juntado en un bloque.
                if let Some(v) = split_marked_lines(&lines, &style) {
                    return v;
                }
                let marker = b.marker.clone().filter(|m| !m.is_empty()).or_else(|| Some("•".into()));
                vec![Elem {
                    bx: bb,
                    kind: Kind::Para(ParaSpec {
                        runs: md_runs(b.text.as_deref().unwrap_or("")),
                        heading: None,
                        style,
                        lines: line_boxes,
                        marker,
                        mono: false,
                    }),
                }]
            }
            _ => {
                // Un párrafo de OCR cuyas líneas empiezan con marcadores es en realidad una lista.
                if !heading {
                    if let Some(v) = split_marked_lines(&lines, &style) {
                        return v;
                    }
                }
                let level = b.level.unwrap_or(2).clamp(1, 6);
                vec![Elem {
                    bx: bb,
                    kind: Kind::Para(ParaSpec {
                        runs: md_runs(b.text.as_deref().unwrap_or("")),
                        heading: heading.then_some(level),
                        style,
                        lines: line_boxes,
                        marker: None,
                        mono: false,
                    }),
                }]
            }
        }
    }

    fn table(&self, b: &LayoutBlock) -> Option<Elem> {
        let tb = bx_of(b.bbox.as_ref()?);
        let mut rows: Vec<Vec<LayoutCell>> = Vec::new();
        let mut header_rows = b.header_rows.unwrap_or(0);
        if let Some(h) = &b.header {
            rows.push(h.clone());
            header_rows = 1;
        }
        rows.extend(b.rows.clone().unwrap_or_default());
        if rows.is_empty() {
            return None;
        }

        // Rejilla: posición (fila, columna) de cada celda teniendo en cuenta las combinadas.
        let mut occupied: Vec<Vec<bool>> = vec![Vec::new(); rows.len()];
        let mut placed: Vec<(usize, usize, usize, usize, &LayoutCell)> = Vec::new();
        for (r, row) in rows.iter().enumerate() {
            let mut c = 0;
            for cell in row {
                while occupied[r].get(c).copied().unwrap_or(false) {
                    c += 1;
                }
                let cs = cell.colspan.unwrap_or(1).max(1) as usize;
                let rs = (cell.rowspan.unwrap_or(1).max(1) as usize).min(rows.len() - r);
                for rr in r..r + rs {
                    if occupied[rr].len() < c + cs {
                        occupied[rr].resize(c + cs, false);
                    }
                    for cc in c..c + cs {
                        occupied[rr][cc] = true;
                    }
                }
                placed.push((r, c, rs, cs, cell));
                c += cs;
            }
        }
        let ncols = occupied.iter().map(Vec::len).max().unwrap_or(0);
        let nrows = rows.len();
        if ncols == 0 {
            return None;
        }

        // Líneas de la tabla en la imagen (para bordes y para ajustar los límites).
        let (hr, vr) = self.raster.map(|r| r.rules(&tb.inflate(6.0))).unwrap_or_default();
        let borders = self.raster.is_none() || hr.len() >= 2 || vr.len() >= 2;

        // Límites de columna.
        let mut xs = vec![f32::NAN; ncols + 1];
        for c in 1..ncols {
            let right_prev = placed
                .iter()
                .filter(|p| p.1 + p.3 == c)
                .filter_map(|p| p.4.bbox.as_ref().map(|b| b.x + b.width))
                .fold(f32::NAN, f32::max);
            let left_next = placed
                .iter()
                .filter(|p| p.1 == c)
                .filter_map(|p| p.4.bbox.as_ref().map(|b| b.x))
                .fold(f32::NAN, f32::min);
            let in_gap = vr
                .iter()
                .copied()
                .filter(|v| !right_prev.is_nan() && !left_next.is_nan() && *v > right_prev - 1.0 && *v < left_next + 1.0)
                .min_by(|a, b| (a - (right_prev + left_next) / 2.0).abs().total_cmp(&(b - (right_prev + left_next) / 2.0).abs()));
            if let Some(v) = in_gap {
                xs[c] = v;
                continue;
            }
            xs[c] = match (right_prev.is_nan(), left_next.is_nan()) {
                (false, false) if right_prev < left_next => (right_prev + left_next) / 2.0,
                (false, false) => left_next - 1.0,
                (true, false) => left_next - 3.0,
                (false, true) => right_prev + 3.0,
                _ => f32::NAN,
            };
        }
        xs[0] = vr.first().copied().filter(|v| (v - tb.x).abs() < 12.0).unwrap_or(tb.x - 3.0);
        xs[ncols] = vr.last().copied().filter(|v| (v - tb.right()).abs() < 12.0).unwrap_or(tb.right() + 3.0);
        fill_nans(&mut xs);
        snap(&mut xs, &vr, 10.0);
        enforce_increasing(&mut xs, 8.0);

        let mut ys = vec![f32::NAN; nrows + 1];
        for r in 1..nrows {
            let bottom_prev = placed
                .iter()
                .filter(|p| p.0 + p.2 == r)
                .filter_map(|p| p.4.bbox.as_ref().map(|b| b.y + b.height))
                .fold(f32::NAN, f32::max);
            let top_next = placed
                .iter()
                .filter(|p| p.0 == r)
                .filter_map(|p| p.4.bbox.as_ref().map(|b| b.y))
                .fold(f32::NAN, f32::min);
            ys[r] = match (bottom_prev.is_nan(), top_next.is_nan()) {
                (false, false) => (bottom_prev + top_next) / 2.0,
                (true, false) => top_next - 2.0,
                (false, true) => bottom_prev + 2.0,
                _ => f32::NAN,
            };
        }
        ys[0] = hr.first().copied().filter(|v| (v - tb.y).abs() < 12.0).unwrap_or(tb.y - 2.0);
        ys[nrows] = hr.last().copied().filter(|v| (v - tb.bottom()).abs() < 12.0).unwrap_or(tb.bottom() + 2.0);
        fill_nans(&mut ys);
        snap(&mut ys, &hr, 6.0);
        enforce_increasing(&mut ys, 6.0);

        // Alineación por columna: bordes derechos alineados → derecha; centros → centro.
        let mut col_align: Vec<Option<Align>> = vec![None; ncols];
        for (c, slot) in col_align.iter_mut().enumerate() {
            let boxes: Vec<Bx> = placed
                .iter()
                .filter(|p| p.1 == c && p.3 == 1 && p.0 >= header_rows && !p.4.text.trim().is_empty())
                .filter_map(|p| p.4.bbox.as_ref().map(bx_of))
                .collect();
            if boxes.len() < 2 {
                continue;
            }
            let spread = |f: &dyn Fn(&Bx) -> f32| {
                let v: Vec<f32> = boxes.iter().map(f).collect();
                v.iter().copied().fold(f32::MIN, f32::max) - v.iter().copied().fold(f32::MAX, f32::min)
            };
            let (l, r, m) = (spread(&|b| b.x), spread(&|b| b.right()), spread(&|b| b.x + b.w / 2.0));
            let numeric = placed
                .iter()
                .filter(|p| p.1 == c && p.3 == 1 && p.0 >= header_rows && !p.4.text.trim().is_empty())
                .all(|p| is_number(&p.4.text));
            // Con texto escaneado los bordes bailan un poco: se exige una diferencia clara.
            *slot = if l <= 1.5 && r <= 1.5 {
                numeric.then_some(Align::Right)
            } else if l <= 1.5 && r > 3.0 {
                Some(Align::Left)
            } else if r <= 1.5 && l > 3.0 {
                Some(Align::Right)
            } else if m <= 1.5 && l > 3.0 && r > 3.0 {
                Some(Align::Center)
            } else {
                numeric.then_some(Align::Right)
            };
        }

        let mut cells: Vec<CellSpec> = Vec::new();
        let mut native = false;
        for (r, c, rs, cs, cell) in placed {
            let cb = cell.bbox.as_ref().map(bx_of);
            let mut items = self.items(&cell.text_item_indices);
            if items.is_empty() {
                if let Some(b) = cb {
                    items = self.items_in(&b);
                }
            }
            native |= items.iter().any(|t| t.confidence.is_none() && t.font_name.is_some());
            let mut style = self.style(&items, &cell.text, cb, false, false, false);
            if r < header_rows && items.is_empty() && self.stroke.is_none() {
                style.bold = true;
            }
            let (left, right) = (xs[c], xs[c + cs]);
            let text_box = items.iter().map(|t| item_bx(t)).reduce(|a, b| a.union(&b)).or(cb);
            let align = match text_box {
                _ if cs == 1 && r >= header_rows && col_align[c].is_some() => col_align[c].unwrap_or(Align::Left),
                Some(b) if !cell.text.trim().is_empty() => {
                    let lg = b.x - left;
                    let rg = right - b.right();
                    if lg > 6.0 && rg < lg * 0.45 {
                        Align::Right
                    } else if lg > 6.0 && (lg - rg).abs() < (lg + rg) * 0.3 {
                        Align::Center
                    } else {
                        Align::Left
                    }
                }
                _ => Align::Left,
            };
            let region = Bx::new(left, ys[r], right - left, ys[r + rs] - ys[r]).inflate(-2.5);
            let shade = self.raster.and_then(|ra| ra.background(&region));
            cells.push(CellSpec { row: r, col: c, rowspan: rs, colspan: cs, text: cell.text.clone(), style, align, shade });
        }
        if !native {
            // Tabla escaneada: el tamaño medido celda a celda es ruidoso (textos cortos), así
            // que se usa uno solo; la negrita se decide por filas enteras.
            let mut sizes: Vec<(f32, f32)> =
                cells.iter().filter(|c| !c.text.trim().is_empty()).map(|c| (c.style.size, c.text.chars().count() as f32)).collect();
            if let Some(sz) = weighted_median(&mut sizes) {
                let sz = if (sz - self.base_size).abs() / self.base_size < 0.2 { self.base_size } else { fonts::round_size(sz) };
                for c in &mut cells {
                    c.style.size = sz;
                }
            }
            for r in 0..nrows {
                let (mut bold, mut tot) = (0.0, 0.0);
                for c in cells.iter().filter(|c| c.row == r && !c.text.trim().is_empty()) {
                    let w = c.text.chars().count() as f32;
                    tot += w;
                    if c.style.bold {
                        bold += w;
                    }
                }
                let row_bold = tot > 0.0 && (bold / tot > 0.6 || (r < header_rows && self.stroke.is_none()));
                for c in cells.iter_mut().filter(|c| c.row == r) {
                    c.style.bold = row_bold;
                }
            }
        }
        Some(Elem {
            bx: Bx::new(xs[0], ys[0], xs[ncols] - xs[0], ys[nrows] - ys[0]),
            kind: Kind::Table(TableSpec { xs, ys, cells, header_rows, borders }),
        })
    }
}

fn fill_nans(v: &mut [f32]) {
    let n = v.len();
    for i in 0..n {
        if v[i].is_nan() {
            let prev = (0..i).rev().find(|&j| !v[j].is_nan());
            let next = (i + 1..n).find(|&j| !v[j].is_nan());
            v[i] = match (prev, next) {
                (Some(p), Some(q)) => v[p] + (v[q] - v[p]) * (i - p) as f32 / (q - p) as f32,
                (Some(p), None) => v[p] + 20.0,
                (None, Some(q)) => v[q] - 20.0,
                _ => 0.0,
            };
        }
    }
}

fn snap(v: &mut [f32], rules: &[f32], tol: f32) {
    for x in v.iter_mut() {
        if let Some(r) = rules.iter().copied().filter(|r| (r - *x).abs() < tol).min_by(|a, b| (a - *x).abs().total_cmp(&(b - *x).abs())) {
            *x = r;
        }
    }
}

fn enforce_increasing(v: &mut [f32], min_gap: f32) {
    for i in 1..v.len() {
        if v[i] < v[i - 1] + min_gap {
            v[i] = v[i - 1] + min_gap;
        }
    }
}

fn analyze(pages: &[ParsedPage], rasters: &[Option<Raster>]) -> DocLayout {
    let calib = calibrate_ocr(pages, rasters);
    let n = pages.len();

    // Encabezados y pies: los que marca el modelo y los textos que se repiten arriba o abajo.
    let band = |p: &ParsedPage, b: &LayoutBlock| -> Option<bool> {
        let bb = b.bbox.as_ref()?;
        if bb.y + bb.height < p.page_height * 0.1 {
            Some(true)
        } else if bb.y > p.page_height * 0.9 {
            Some(false)
        } else {
            None
        }
    };
    let mut key_pages: HashMap<(bool, String), usize> = HashMap::new();
    for p in pages {
        let mut seen = std::collections::HashSet::new();
        for b in p.blocks.iter().flatten() {
            if let Some(top) = band(p, b) {
                let k = (top, norm_key(&block_plain(b)));
                if !k.1.is_empty() && seen.insert(k.clone()) {
                    *key_pages.entry(k).or_default() += 1;
                }
            }
        }
    }
    let is_chrome = |p: &ParsedPage, b: &LayoutBlock| -> Option<bool> {
        match b.kind.as_str() {
            "page_header" => return Some(true),
            "page_footer" => return Some(false),
            _ => {}
        }
        let top = band(p, b)?;
        if n < 2 {
            return None;
        }
        let text = block_plain(b);
        let count = key_pages.get(&(top, norm_key(&text))).copied().unwrap_or(0);
        (count >= 2 && count * 2 >= n || is_page_number_text(&text)).then_some(top)
    };

    // Tamaño de letra base: mediana de los párrafos.
    let mut base_size = 11.0;
    let mut pages_out = Vec::new();
    // Primera pasada para el tamaño base (texto nativo y OCR).
    {
        let mut sizes: Vec<(f32, f32)> = Vec::new();
        for (p, r) in pages.iter().zip(rasters) {
            let stroke = r.as_ref().and_then(|r| page_stroke(p, r));
            let ctx = PageCtx { page: p, raster: r.as_ref(), stroke, calib: &calib, base_size: 0.0 };
            for b in p.blocks.iter().flatten().filter(|b| b.kind == "paragraph") {
                let items = ctx.items(&b.text_item_indices);
                let st = ctx.style(&items, b.text.as_deref().unwrap_or(""), b.bbox.as_ref().map(bx_of), false, b.bold, b.italic);
                if st.size > 5.0 {
                    sizes.push((st.size, b.text.as_deref().unwrap_or("").len() as f32));
                }
            }
        }
        if let Some(s) = weighted_median(&mut sizes) {
            base_size = s;
        }
    }

    for (p, r) in pages.iter().zip(rasters) {
        let stroke = r.as_ref().and_then(|r| page_stroke(p, r));
        let ctx = PageCtx { page: p, raster: r.as_ref(), stroke, calib: &calib, base_size };
        let blocks: Vec<&LayoutBlock> = p.blocks.iter().flatten().collect();

        let mut header = Vec::new();
        let mut footer = Vec::new();
        let mut body_blocks: Vec<&LayoutBlock> = Vec::new();
        let mut figure_boxes: Vec<Bx> = Vec::new();
        for b in &blocks {
            if b.kind == "figure" {
                if let Some(bb) = &b.bbox {
                    figure_boxes.push(bx_of(bb));
                }
                continue;
            }
            match is_chrome(p, b) {
                Some(top) if is_text_kind(&b.kind) => {
                    let paras = ctx.paragraphs(b);
                    for e in paras {
                        if let Kind::Para(ps) = e.kind {
                            if top { header.push(ps) } else { footer.push(ps) }
                        }
                    }
                }
                _ => body_blocks.push(b),
            }
        }

        // Zonas gráficas en la imagen (fuera del texto y de las tablas).
        let mut drop_blocks: Vec<usize> = Vec::new();
        if let Some(r) = r.as_ref() {
            let exclude: Vec<Bx> = blocks
                .iter()
                .filter(|b| b.kind != "figure" && b.kind != "rule")
                .filter_map(|b| b.bbox.as_ref().map(|bb| bx_of(bb).inflate(if is_table_kind(&b.kind) { 5.0 } else { 1.5 })))
                .collect();
            for g in r.graphics(&exclude, p.page_width, p.page_height) {
                if figure_boxes.iter().any(|f| f.inflate(4.0).intersection_area(&g) > g.area() * 0.5) {
                    continue;
                }
                // Texto dentro o pegado a la zona: si es corto (el texto de un sello o de un
                // logotipo) forma parte de la imagen; si es largo, la zona es un marco: se ignora.
                let mut absorbed = Vec::new();
                let mut frame = false;
                let mut gb = g;
                for (i, b) in body_blocks.iter().enumerate() {
                    if !is_text_kind(&b.kind) {
                        if b.bbox.as_ref().is_some_and(|bb| bx_of(bb).intersection_area(&g) > 0.0) && is_table_kind(&b.kind) {
                            frame = true;
                        }
                        continue;
                    }
                    let Some(bb) = b.bbox.as_ref().map(bx_of) else { continue };
                    let text = block_plain(b);
                    let inside = g.inflate(3.0).intersection_area(&bb) > bb.area() * 0.8;
                    let words = text.split_whitespace().count();
                    let beside = {
                        let gap = if bb.x > g.right() { bb.x - g.right() } else { g.x - bb.right() };
                        let vov = (bb.bottom().min(g.bottom()) - bb.y.max(g.y)).max(0.0);
                        gap >= -1.0 && gap < 12.0 && vov > bb.h * 0.6 && words <= 2
                    };
                    if inside {
                        if text.chars().count() >= 40 {
                            frame = true;
                        } else {
                            absorbed.push(i);
                        }
                    } else if beside {
                        absorbed.push(i);
                        gb = gb.union(&bb);
                    }
                }
                if frame {
                    continue;
                }
                drop_blocks.extend(absorbed);
                figure_boxes.push(gb);
            }
        }
        drop_blocks.sort_unstable();
        drop_blocks.dedup();
        for i in drop_blocks.into_iter().rev() {
            body_blocks.remove(i);
        }

        let mut body = Vec::new();
        let table_boxes: Vec<Bx> = body_blocks.iter().filter(|b| is_table_kind(&b.kind)).filter_map(|b| b.bbox.as_ref().map(bx_of)).collect();
        let mut pairs: HashMap<usize, usize> = HashMap::new();
        for (i, b) in body_blocks.iter().enumerate() {
            if b.kind != "list_item" || !is_marker_only(&block_plain(b)) {
                continue;
            }
            let Some(mb) = b.bbox.as_ref().map(bx_of) else { continue };
            let partner = body_blocks.iter().enumerate().position(|(j, o)| {
                j != i
                    && is_text_kind(&o.kind)
                    && !is_marker_only(&block_plain(o))
                    && o.bbox.as_ref().map(bx_of).is_some_and(|ob| {
                        let gap = ob.x - mb.right();
                        let vov = (ob.bottom().min(mb.bottom()) - ob.y.max(mb.y)).max(0.0);
                        gap > -2.0 && gap < 40.0 && vov > mb.h.min(ob.h) * 0.5
                    })
            });
            if let Some(j) = partner {
                pairs.insert(i, j);
            }
        }
        let paired: Vec<usize> = pairs.values().copied().collect();
        for (i, b) in body_blocks.iter().enumerate() {
            if paired.contains(&i) {
                continue;
            }
            if let Some(&j) = pairs.get(&i) {
                let v = ctx.split_list(b, body_blocks[j]);
                if !v.is_empty() {
                    body.extend(v);
                    continue;
                }
                body.extend(ctx.paragraphs(body_blocks[j]));
                continue;
            }
            match b.kind.as_str() {
                k if is_text_kind(k) => body.extend(ctx.paragraphs(b)),
                k if is_table_kind(k) => body.extend(ctx.table(b)),
                "rule" => {
                    if let Some(bb) = b.bbox.as_ref().map(bx_of) {
                        // Las líneas pegadas a una tabla ya son su borde.
                        if !table_boxes.iter().any(|t| t.inflate(6.0).intersection_area(&bb.inflate(1.0)) > 0.0) {
                            body.push(Elem { bx: bb, kind: Kind::Rule });
                        }
                    }
                }
                _ => {}
            }
        }
        pages_out.push(PageLayout {
            width: p.page_width,
            height: p.page_height,
            body,
            figures: figure_boxes.into_iter().map(|bx| Figure { bx }).collect(),
            header,
            footer,
        });
    }

    // Márgenes del documento: el contenido más externo de todas las páginas.
    let mut l = f32::MAX;
    let mut rgt = f32::MAX;
    let mut t = f32::MAX;
    let mut btm = f32::MAX;
    let (mut hdr, mut ftr) = (f32::MAX, f32::MAX);
    for p in &pages_out {
        for e in &p.body {
            l = l.min(e.bx.x);
            rgt = rgt.min(p.width - e.bx.right());
            t = t.min(e.bx.y);
            btm = btm.min(p.height - e.bx.bottom());
        }
        for h in &p.header {
            if let Some(b) = h.lines.first() {
                hdr = hdr.min(b.y);
            }
        }
        for f in &p.footer {
            if let Some(b) = f.lines.last() {
                ftr = ftr.min(p.height - b.bottom());
            }
        }
    }
    let (pw, ph) = pages_out.first().map(|p| (p.width, p.height)).unwrap_or((595.0, 842.0));
    let fix = |v: f32, max: f32, default: f32| if v == f32::MAX { default } else { v.clamp(14.0, max) };
    let margins = Margins {
        left: fix(l, pw * 0.3, 70.0),
        right: fix(rgt, pw * 0.3, 70.0),
        // Arriba se deja 2 pt de holgura; el primer párrafo se coloca con su espacio anterior.
        top: (fix(t, ph * 0.4, 70.0) - 2.0).max(14.0),
        bottom: fix(btm, ph * 0.3, 56.0).min(56.0).max(14.0),
        header: fix(hdr, ph * 0.2, 35.0),
        footer: fix(ftr, ph * 0.2, 35.0),
    };

    let base_font = {
        let mut f: HashMap<String, usize> = HashMap::new();
        for p in &pages_out {
            for e in &p.body {
                if let Kind::Para(ps) = &e.kind
                    && ps.heading.is_none()
                {
                    *f.entry(ps.style.font.clone()).or_default() += ps.runs.iter().map(|r| r.text.len()).sum::<usize>();
                }
            }
        }
        f.into_iter().max_by_key(|x| x.1).map(|x| x.0).unwrap_or_else(|| "Times New Roman".into())
    };
    DocLayout {
        pages: pages_out,
        margins,
        base: Style { font: base_font, size: base_size, bold: false, italic: false, color: None },
        total_pages: n,
    }
}

// =====================================================================================
// Columnas
// =====================================================================================

struct Band {
    /// columnas: (izquierda, derecha) en pt
    cols: Vec<(f32, f32)>,
    /// elementos de cada columna, en orden
    members: Vec<Vec<usize>>,
}

fn bands(elems: &[Elem], left: f32, right: f32) -> Vec<Band> {
    let mut order: Vec<usize> = (0..elems.len()).collect();
    order.sort_by(|&a, &b| elems[a].bx.y.total_cmp(&elems[b].bx.y));
    let width = right - left;
    let wide = |e: &Elem| e.bx.w > width * 0.62;

    // Tramos: secuencias de elementos estrechos separadas por elementos anchos.
    let mut segments: Vec<(bool, Vec<usize>)> = Vec::new();
    for i in order {
        let w = wide(&elems[i]);
        match segments.last_mut() {
            Some((sw, v)) if *sw == w => v.push(i),
            _ => segments.push((w, vec![i])),
        }
    }

    let mut out: Vec<Band> = Vec::new();
    let push_single = |out: &mut Vec<Band>, ids: Vec<usize>| match out.last_mut() {
        Some(b) if b.cols.len() == 1 => b.members[0].extend(ids),
        _ => out.push(Band { cols: vec![(left, right)], members: vec![ids] }),
    };
    for (is_wide, ids) in segments {
        if is_wide || ids.len() < 2 {
            push_single(&mut out, ids);
            continue;
        }
        // Grupos por solape horizontal.
        let mut xs: Vec<usize> = ids.clone();
        xs.sort_by(|&a, &b| elems[a].bx.x.total_cmp(&elems[b].bx.x));
        let mut clusters: Vec<(f32, f32, Vec<usize>)> = Vec::new();
        for i in xs {
            let b = &elems[i].bx;
            match clusters.last_mut() {
                Some((_, r, v)) if b.x < *r + 4.0 => {
                    *r = r.max(b.right());
                    v.push(i);
                }
                _ => clusters.push((b.x, b.right(), vec![i])),
            }
        }
        let overlaps_vertically = clusters.len() >= 2
            && clusters.windows(2).all(|w| {
                let (a0, a1) = span_y(elems, &w[0].2);
                let (b0, b1) = span_y(elems, &w[1].2);
                a1.min(b1) - a0.max(b0) > 10.0
            });
        if clusters.len() < 2 || clusters.len() > 4 || !overlaps_vertically {
            push_single(&mut out, ids);
            continue;
        }
        let mut cols: Vec<(f32, f32)> = clusters.iter().map(|c| (c.0, c.1)).collect();
        cols[0].0 = left;
        let last = cols.len() - 1;
        cols[last].1 = right;
        let members = clusters
            .into_iter()
            .map(|(_, _, mut v)| {
                v.sort_by(|&a, &b| elems[a].bx.y.total_cmp(&elems[b].bx.y));
                v
            })
            .collect();
        out.push(Band { cols, members });
    }
    out
}

fn span_y(elems: &[Elem], ids: &[usize]) -> (f32, f32) {
    let top = ids.iter().map(|&i| elems[i].bx.y).fold(f32::MAX, f32::min);
    let bottom = ids.iter().map(|&i| elems[i].bx.bottom()).fold(f32::MIN, f32::max);
    (top, bottom)
}

// =====================================================================================
// Escritura del .docx
// =====================================================================================

fn tw(pt: f32) -> i64 {
    (pt * 20.0).round() as i64
}

fn emu(pt: f32) -> i64 {
    (pt * 12700.0).round() as i64
}

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            c if (c as u32) < 0x20 && c != '\t' && c != '\n' => {}
            c => o.push(c),
        }
    }
    o
}

fn hex(c: [u8; 3]) -> String {
    format!("{:02X}{:02X}{:02X}", c[0], c[1], c[2])
}

struct Package {
    files: Vec<(String, Vec<u8>)>,
}

impl Package {
    fn write(&self, out: &Path) -> Result<(), String> {
        let f = std::fs::File::create(out).map_err(|e| format!("no se pudo crear {}: {e}", out.display()))?;
        let mut z = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in &self.files {
            z.start_file(name.as_str(), opts).map_err(|e| e.to_string())?;
            z.write_all(data).map_err(|e| e.to_string())?;
        }
        z.finish().map_err(|e| e.to_string())?;
        Ok(())
    }
}

struct Rels {
    items: Vec<(String, String, String, bool)>, // id, tipo, destino, externo
}

impl Rels {
    fn add(&mut self, typ: &str, target: &str, external: bool) -> String {
        let id = format!("rId{}", self.items.len() + 1);
        self.items.push((id.clone(), typ.into(), target.into(), external));
        id
    }
    fn xml(&self) -> String {
        let mut s = String::from(r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#);
        for (id, t, target, ext) in &self.items {
            s.push_str(&format!(
                r#"<Relationship Id="{id}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/{t}" Target="{}"{}/>"#,
                esc(target),
                if *ext { r#" TargetMode="External""# } else { "" }
            ));
        }
        s.push_str("</Relationships>");
        s
    }
}

const NS: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture""#;

struct Writer<'a> {
    doc: &'a DocLayout,
    rels: Rels,
    media: Vec<(String, Vec<u8>)>,
    links: HashMap<String, String>,
    next_drawing: u32,
}

impl Writer<'_> {
    fn rpr(&mut self, st: &Style, run: &Run, mono: bool) -> String {
        let font = if mono && !st.font.to_lowercase().contains("courier") { "Courier New".to_string() } else { st.font.clone() };
        let mut s = String::from("<w:rPr>");
        if run.link.is_some() {
            s.push_str(r#"<w:rStyle w:val="Hyperlink"/>"#);
        }
        if font != self.doc.base.font {
            let f = esc(&font);
            s.push_str(&format!(r#"<w:rFonts w:ascii="{f}" w:hAnsi="{f}" w:cs="{f}"/>"#));
        }
        if st.bold || run.bold {
            s.push_str("<w:b/><w:bCs/>");
        }
        if st.italic || run.italic {
            s.push_str("<w:i/><w:iCs/>");
        }
        if run.strike {
            s.push_str("<w:strike/>");
        }
        if let Some(c) = st.color {
            s.push_str(&format!(r#"<w:color w:val="{}"/>"#, hex(c)));
        }
        let hp = (st.size * 2.0).round() as i64;
        s.push_str(&format!(r#"<w:sz w:val="{hp}"/><w:szCs w:val="{hp}"/>"#));
        if run.underline {
            s.push_str(r#"<w:u w:val="single"/>"#);
        }
        if run.sup {
            s.push_str(r#"<w:vertAlign w:val="superscript"/>"#);
        } else if run.sub {
            s.push_str(r#"<w:vertAlign w:val="subscript"/>"#);
        }
        s.push_str("</w:rPr>");
        s
    }

    fn runs_xml(&mut self, st: &Style, runs: &[Run], mono: bool) -> String {
        let mut s = String::new();
        for run in runs {
            let rpr = self.rpr(st, run, mono);
            let mut body = String::new();
            for (i, part) in run.text.split('\n').enumerate() {
                if i > 0 {
                    body.push_str("<w:br/>");
                }
                body.push_str(&format!(r#"<w:t xml:space="preserve">{}</w:t>"#, esc(part)));
            }
            let r = format!("<w:r>{rpr}{body}</w:r>");
            match &run.link {
                Some(url) if url.starts_with("http") || url.starts_with("mailto:") => {
                    let id = match self.links.get(url) {
                        Some(id) => id.clone(),
                        None => {
                            let id = self.rels.add("hyperlink", url, true);
                            self.links.insert(url.clone(), id.clone());
                            id
                        }
                    };
                    s.push_str(&format!(r#"<w:hyperlink r:id="{id}">{r}</w:hyperlink>"#));
                }
                _ => s.push_str(&r),
            }
        }
        s
    }

    /// Imagen flotante en la posición exacta de la página («delante del texto»).
    fn anchor(&mut self, img: &RgbImage, b: &Bx) -> String {
        let n = self.media.len() + 1;
        // Fotos grandes en JPEG; logotipos, sellos y firmas en PNG (bordes nítidos).
        let colorful = img.pixels().step_by(31).filter(|p| {
            let mx = p[0].max(p[1]).max(p[2]);
            let mn = p[0].min(p[1]).min(p[2]);
            mx - mn > 40 && mx < 235
        }).count() > (img.width() * img.height() / 31 / 5) as usize;
        let mut buf = std::io::Cursor::new(Vec::new());
        let ext = if colorful && img.width() * img.height() > 120_000 {
            let _ = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 88).encode_image(img);
            "jpeg"
        } else {
            let _ = img.write_to(&mut buf, image::ImageFormat::Png);
            "png"
        };
        let name = format!("image{n}.{ext}");
        self.media.push((format!("word/media/{name}"), buf.into_inner()));
        let rid = self.rels.add("image", &format!("media/{name}"), false);
        self.next_drawing += 1;
        let id = self.next_drawing;
        let (cx, cy) = (emu(b.w), emu(b.h));
        format!(
            r#"<w:r><w:drawing><wp:anchor distT="0" distB="0" distL="0" distR="0" simplePos="0" relativeHeight="{rh}" behindDoc="0" locked="0" layoutInCell="1" allowOverlap="1"><wp:simplePos x="0" y="0"/><wp:positionH relativeFrom="page"><wp:posOffset>{x}</wp:posOffset></wp:positionH><wp:positionV relativeFrom="page"><wp:posOffset>{y}</wp:posOffset></wp:positionV><wp:extent cx="{cx}" cy="{cy}"/><wp:effectExtent l="0" t="0" r="0" b="0"/><wp:wrapNone/><wp:docPr id="{id}" name="Imagen {id}"/><wp:cNvGraphicFramePr><a:graphicFrameLocks noChangeAspect="1"/></wp:cNvGraphicFramePr><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic><pic:nvPicPr><pic:cNvPr id="{id}" name="{name}"/><pic:cNvPicPr/></pic:nvPicPr><pic:blipFill><a:blip r:embed="{rid}"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill><pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr></pic:pic></a:graphicData></a:graphic></wp:anchor></w:drawing></w:r>"#,
            rh = 251658240 + id,
            x = emu(b.x),
            y = emu(b.y),
        )
    }

    /// Párrafo de texto. `cursor` es la posición vertical (pt) donde Word va a colocar el
    /// siguiente párrafo de la columna; se actualiza.
    fn para(&mut self, p: &ParaSpec, col: (f32, f32), cursor: &mut f32, prefix: &str) -> String {
        let (cl, cr) = col;
        let cw = (cr - cl).max(1.0);
        let lines = &p.lines;
        let n = lines.len().max(1);
        let size = p.style.size;
        let first = lines.first().copied().unwrap_or(Bx::new(cl, *cursor, cw, size));

        // Interlineado: distancia entre líneas medida; con una sola línea, 1,17 × tamaño.
        let pitch = if lines.len() >= 2 {
            let mut d: Vec<f32> = lines.windows(2).map(|w| w[1].y - w[0].y).filter(|d| *d > size * 0.6).collect();
            median(&mut d).unwrap_or(size * 1.17)
        } else {
            size * 1.17
        };
        let lh = pitch.clamp(size * 1.0, size * 3.0);
        // Línea base de la primera línea en el original; Word la pone a ~0,8 del alto de línea.
        let baseline = first.y + first.h * 0.78;
        let before = (baseline - lh * 0.8 - *cursor).max(0.0);
        let lines_in_word = if p.mono { p.runs.iter().map(|r| r.text.matches('\n').count() + 1).sum::<usize>().max(n) } else { n };
        *cursor += before + lh * lines_in_word as f32;

        // Alineación y sangrías.
        let lefts: Vec<f32> = lines.iter().map(|b| b.x).collect();
        let rights: Vec<f32> = lines.iter().map(|b| b.right()).collect();
        let maxr = rights.iter().copied().fold(f32::MIN, f32::max).max(first.right());
        let align = if p.mono || p.marker.is_some() {
            Align::Left
        } else if lines.len() >= 2 {
            let rr = &rights[..rights.len() - 1];
            let r_range = rr.iter().copied().fold(f32::MIN, f32::max) - rr.iter().copied().fold(f32::MAX, f32::min);
            let rest_l = &lefts[1..];
            let l_range = rest_l.iter().copied().fold(f32::MIN, f32::max) - rest_l.iter().copied().fold(f32::MAX, f32::min);
            let centers: Vec<f32> = lines.iter().map(|b| b.x + b.w / 2.0).collect();
            let c_range = centers.iter().copied().fold(f32::MIN, f32::max) - centers.iter().copied().fold(f32::MAX, f32::min);
            if l_range > 6.0 && c_range < 4.0 {
                Align::Center
            } else if l_range > 6.0 && r_range < 3.0 {
                Align::Right
            } else if r_range < 3.5 && (lines.len() >= 3 || (cr - maxr).abs() < 8.0) {
                Align::Justify
            } else {
                Align::Left
            }
        } else {
            let mid = first.x + first.w / 2.0;
            if (mid - (cl + cr) / 2.0).abs() < (cw * 0.03).max(5.0) && first.x - cl > cw * 0.08 {
                Align::Center
            } else if (cr - first.right()).abs() < 6.0 && first.x - cl > cw * 0.3 {
                Align::Right
            } else {
                Align::Left
            }
        };

        let mut ind_left = 0.0;
        let mut ind_right = 0.0;
        let mut first_line = 0.0;
        let mut hanging = 0.0;
        match align {
            Align::Left | Align::Justify => {
                let rest = if lines.len() >= 2 {
                    let mut v: Vec<f32> = lefts[1..].to_vec();
                    median(&mut v).unwrap_or(first.x)
                } else {
                    first.x
                };
                ind_left = (rest - cl).max(0.0);
                if lines.len() >= 2 && (first.x - rest).abs() > 2.0 {
                    first_line = first.x - rest;
                }
                let gap = cr - maxr;
                if align == Align::Justify && gap > 3.0 {
                    ind_right = gap;
                } else if gap > cw * 0.25 && lines.len() >= 2 {
                    ind_right = (gap - 6.0).max(0.0);
                }
            }
            Align::Center => {
                let c = lefts.iter().zip(&rights).map(|(l, r)| (l + r) / 2.0).sum::<f32>() / n as f32;
                let off = c - (cl + cr) / 2.0;
                if off > 3.0 {
                    ind_left = 2.0 * off;
                } else if off < -3.0 {
                    ind_right = -2.0 * off;
                }
            }
            Align::Right => ind_right = (cr - maxr).max(0.0),
        }
        let mut runs = p.runs.clone();
        if let Some(m) = &p.marker {
            let mw = fonts::text_width_em(m, fonts::family_of(&p.style.font), p.style.bold) * size;
            hanging = (mw + size * 0.6).max(size * 1.4);
            ind_left = (first.x - cl).max(0.0) + hanging;
            first_line = 0.0;
            runs.insert(0, Run { text: format!("{m}\t"), ..Default::default() });
        }

        let mut ppr = String::from("<w:pPr>");
        if let Some(l) = p.heading {
            ppr.push_str(&format!(r#"<w:pStyle w:val="Heading{l}"/>"#));
        }
        if p.marker.is_some() {
            ppr.push_str(&format!(r#"<w:tabs><w:tab w:val="left" w:pos="{}"/></w:tabs>"#, tw(ind_left)));
        }
        ppr.push_str(&format!(r#"<w:spacing w:before="{}" w:after="0" w:line="{}" w:lineRule="exact"/>"#, tw(before), tw(lh)));
        let mut ind = format!(r#"<w:ind w:left="{}" w:right="{}""#, tw(ind_left), tw(ind_right));
        if hanging > 0.0 {
            ind.push_str(&format!(r#" w:hanging="{}""#, tw(hanging)));
        } else if first_line > 0.0 {
            ind.push_str(&format!(r#" w:firstLine="{}""#, tw(first_line)));
        } else if first_line < 0.0 {
            ind.push_str(&format!(r#" w:hanging="{}""#, tw(-first_line)));
        }
        ind.push_str("/>");
        ppr.push_str(&ind);
        ppr.push_str(&format!(r#"<w:jc w:val="{}"/>"#, align.xml()));
        let mark = Run::default();
        let rpr = self.rpr(&p.style, &mark, p.mono);
        ppr.push_str(&rpr);
        ppr.push_str("</w:pPr>");
        let body = self.runs_xml(&p.style, &runs, p.mono);
        format!("<w:p>{ppr}{prefix}{body}</w:p>")
    }

    /// Párrafo vacío de alto exacto (separadores, portador de imágenes y saltos).
    fn spacer(&self, height: f32, content: &str, sect: &str) -> String {
        let h = height.max(1.0);
        format!(
            r#"<w:p><w:pPr><w:spacing w:before="0" w:after="0" w:line="{}" w:lineRule="exact"/><w:rPr><w:sz w:val="2"/><w:szCs w:val="2"/></w:rPr>{sect}</w:pPr>{content}</w:p>"#,
            tw(h)
        )
    }

    fn table(&mut self, t: &TableSpec, col: (f32, f32), cursor: &mut f32, out: &mut String) {
        let gap = t.ys[0] - *cursor;
        if gap > 1.0 {
            out.push_str(&self.spacer(gap, "", ""));
            *cursor += gap;
        }
        let ncols = t.xs.len() - 1;
        let nrows = t.ys.len() - 1;
        let indent = t.xs[0] - col.0;
        let border = if t.borders {
            r#"<w:tblBorders><w:top w:val="single" w:sz="4" w:space="0" w:color="auto"/><w:left w:val="single" w:sz="4" w:space="0" w:color="auto"/><w:bottom w:val="single" w:sz="4" w:space="0" w:color="auto"/><w:right w:val="single" w:sz="4" w:space="0" w:color="auto"/><w:insideH w:val="single" w:sz="4" w:space="0" w:color="auto"/><w:insideV w:val="single" w:sz="4" w:space="0" w:color="auto"/></w:tblBorders>"#
        } else {
            r#"<w:tblBorders><w:top w:val="nil"/><w:left w:val="nil"/><w:bottom w:val="nil"/><w:right w:val="nil"/><w:insideH w:val="nil"/><w:insideV w:val="nil"/></w:tblBorders>"#
        };
        out.push_str(&format!(
            r#"<w:tbl><w:tblPr><w:tblW w:w="{}" w:type="dxa"/><w:tblInd w:w="{}" w:type="dxa"/>{border}<w:tblLayout w:type="fixed"/><w:tblCellMar><w:top w:w="0" w:type="dxa"/><w:left w:w="40" w:type="dxa"/><w:bottom w:w="0" w:type="dxa"/><w:right w:w="40" w:type="dxa"/></w:tblCellMar><w:tblLook w:val="0000"/></w:tblPr><w:tblGrid>"#,
            tw(t.xs[ncols] - t.xs[0]),
            tw(indent)
        ));
        for c in 0..ncols {
            out.push_str(&format!(r#"<w:gridCol w:w="{}"/>"#, tw(t.xs[c + 1] - t.xs[c])));
        }
        out.push_str("</w:tblGrid>");
        for r in 0..nrows {
            out.push_str(&format!(
                r#"<w:tr><w:trPr><w:cantSplit/><w:trHeight w:val="{}" w:hRule="atLeast"/>{}</w:trPr>"#,
                tw(t.ys[r + 1] - t.ys[r]),
                if r < t.header_rows { "<w:tblHeader/>" } else { "" }
            ));
            let mut c = 0;
            while c < ncols {
                // Celda que empieza aquí o celda combinada verticalmente que viene de arriba.
                let starts = t.cells.iter().find(|x| x.row == r && x.col == c);
                let cont = t.cells.iter().find(|x| x.col == c && x.row < r && x.row + x.rowspan > r);
                let (span, vmerge, cell) = match (starts, cont) {
                    (Some(x), _) => (x.colspan, if x.rowspan > 1 { r#"<w:vMerge w:val="restart"/>"# } else { "" }, Some(x)),
                    (None, Some(x)) => (x.colspan, r#"<w:vMerge/>"#, None),
                    (None, None) => (1, "", None),
                };
                let span = span.clamp(1, ncols - c);
                let w = t.xs[c + span] - t.xs[c];
                let mut tcpr = format!(r#"<w:tcPr><w:tcW w:w="{}" w:type="dxa"/>"#, tw(w));
                if span > 1 {
                    tcpr.push_str(&format!(r#"<w:gridSpan w:val="{span}"/>"#));
                }
                tcpr.push_str(vmerge);
                let shade = cell.and_then(|x| x.shade).or_else(|| cont.and_then(|x| x.shade));
                if let Some(s) = shade {
                    tcpr.push_str(&format!(r#"<w:shd w:val="clear" w:color="auto" w:fill="{}"/>"#, hex(s)));
                }
                tcpr.push_str(r#"<w:vAlign w:val="center"/></w:tcPr>"#);
                let para = match cell {
                    Some(x) => {
                        let ppr = format!(
                            r#"<w:pPr><w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="auto"/><w:jc w:val="{}"/>{}</w:pPr>"#,
                            x.align.xml(),
                            self.rpr(&x.style, &Run::default(), false)
                        );
                        let runs = md_runs(&x.text);
                        format!("<w:p>{ppr}{}</w:p>", self.runs_xml(&x.style, &runs, false))
                    }
                    None => r#"<w:p><w:pPr><w:spacing w:before="0" w:after="0"/></w:pPr></w:p>"#.to_string(),
                };
                out.push_str(&format!("<w:tc>{tcpr}{para}</w:tc>"));
                c += span;
            }
            out.push_str("</w:tr>");
        }
        out.push_str("</w:tbl>");
        *cursor = t.ys[nrows];
    }

    fn sect_pr(&self, page: &PageLayout, cols: &[(f32, f32)], continuous: bool, hf: &(Option<String>, Option<String>)) -> String {
        let m = &self.doc.margins;
        let mut s = String::from("<w:sectPr>");
        if let Some(h) = &hf.0 {
            s.push_str(&format!(r#"<w:headerReference w:type="default" r:id="{h}"/>"#));
        }
        if let Some(f) = &hf.1 {
            s.push_str(&format!(r#"<w:footerReference w:type="default" r:id="{f}"/>"#));
        }
        s.push_str(&format!(r#"<w:type w:val="{}"/>"#, if continuous { "continuous" } else { "nextPage" }));
        s.push_str(&format!(
            r#"<w:pgSz w:w="{}" w:h="{}"{}/>"#,
            tw(page.width),
            tw(page.height),
            if page.width > page.height { r#" w:orient="landscape""# } else { "" }
        ));
        s.push_str(&format!(
            r#"<w:pgMar w:top="{}" w:right="{}" w:bottom="{}" w:left="{}" w:header="{}" w:footer="{}" w:gutter="0"/>"#,
            tw(m.top),
            tw(m.right),
            tw(m.bottom),
            tw(m.left),
            tw(m.header),
            tw(m.footer)
        ));
        if cols.len() > 1 {
            s.push_str(&format!(r#"<w:cols w:num="{}" w:equalWidth="0">"#, cols.len()));
            for (i, c) in cols.iter().enumerate() {
                let space = cols.get(i + 1).map(|n| (n.0 - c.1).max(6.0)).unwrap_or(0.0);
                s.push_str(&format!(r#"<w:col w:w="{}" w:space="{}"/>"#, tw(c.1 - c.0), tw(space)));
            }
            s.push_str("</w:cols>");
        } else {
            s.push_str(r#"<w:cols w:space="708"/>"#);
        }
        s.push_str("</w:sectPr>");
        s
    }

    /// Encabezado o pie: una línea por fila de bloques, con tabuladores si hay varios.
    fn header_footer(&mut self, paras: &[ParaSpec], page_w: f32, is_header: bool, page_index: usize) -> Option<String> {
        if paras.is_empty() {
            return None;
        }
        let m = self.doc.margins;
        let (l, r) = (m.left, page_w - m.right);
        let mut rows: Vec<Vec<&ParaSpec>> = Vec::new();
        let mut sorted: Vec<&ParaSpec> = paras.iter().collect();
        sorted.sort_by(|a, b| a.lines[0].y.total_cmp(&b.lines[0].y));
        for p in sorted {
            match rows.last_mut() {
                Some(row) if (row[0].lines[0].y - p.lines[0].y).abs() < p.style.size * 0.8 => row.push(p),
                _ => rows.push(vec![p]),
            }
        }
        let page_no = (page_index + 1).to_string();
        let total = self.doc.total_pages.to_string();
        let mut body = String::new();
        for mut row in rows {
            row.sort_by(|a, b| a.lines[0].x.total_cmp(&b.lines[0].x));
            let mut runs_xml = String::new();
            let mut tabs = String::new();
            let align = if row.len() == 1 {
                let b = row[0].lines.iter().copied().reduce(|a, b| a.union(&b)).unwrap_or(row[0].lines[0]);
                let mid = b.x + b.w / 2.0;
                if (mid - (l + r) / 2.0).abs() < 20.0 {
                    Align::Center
                } else if (r - b.right()).abs() < 20.0 || b.x > (l + r) / 2.0 {
                    Align::Right
                } else {
                    Align::Left
                }
            } else {
                Align::Left
            };
            for (i, p) in row.iter().enumerate() {
                if i > 0 {
                    let b = p.lines[0];
                    let (kind, pos) = if (b.right() - r).abs() < 15.0 {
                        ("right", r - l)
                    } else if ((b.x + b.w / 2.0) - (l + r) / 2.0).abs() < 15.0 {
                        ("center", (r - l) / 2.0)
                    } else {
                        ("left", b.x - l)
                    };
                    tabs.push_str(&format!(r#"<w:tab w:val="{kind}" w:pos="{}"/>"#, tw(pos)));
                    runs_xml.push_str(r#"<w:r><w:tab/></w:r>"#);
                }
                // El número de página como campo PAGE (y el total como NUMPAGES).
                let text: String = p.runs.iter().map(|r| r.text.as_str()).collect();
                let rpr = self.rpr(&p.style, &Run::default(), false);
                let mut rest = text.as_str();
                let field = |instr: &str, val: &str| {
                    format!(r#"<w:fldSimple w:instr=" {instr} "><w:r>{rpr}<w:t>{val}</w:t></w:r></w:fldSimple>"#)
                };
                let mut out = String::new();
                while !rest.is_empty() {
                    let pos = find_number(rest, &page_no).map(|i| (i, page_no.as_str(), "PAGE")).into_iter()
                        .chain(find_number(rest, &total).filter(|_| self.doc.total_pages > 1 && total != page_no).map(|i| (i, total.as_str(), "NUMPAGES")))
                        .min_by_key(|x| x.0);
                    match pos {
                        Some((i, num, instr)) => {
                            if i > 0 {
                                out.push_str(&format!(r#"<w:r>{rpr}<w:t xml:space="preserve">{}</w:t></w:r>"#, esc(&rest[..i])));
                            }
                            out.push_str(&field(instr, num));
                            rest = &rest[i + num.len()..];
                        }
                        None => {
                            out.push_str(&format!(r#"<w:r>{rpr}<w:t xml:space="preserve">{}</w:t></w:r>"#, esc(rest)));
                            rest = "";
                        }
                    }
                }
                runs_xml.push_str(&out);
            }
            let tabs = if tabs.is_empty() { String::new() } else { format!("<w:tabs>{tabs}</w:tabs>") };
            body.push_str(&format!(
                r#"<w:p><w:pPr>{tabs}<w:spacing w:before="0" w:after="0"/><w:jc w:val="{}"/></w:pPr>{runs_xml}</w:p>"#,
                align.xml()
            ));
        }
        let tag = if is_header { "hdr" } else { "ftr" };
        Some(format!(r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:{tag} {NS}>{body}</w:{tag}>"#))
    }
}

/// Posición de `num` en `s` como número suelto (no parte de otro número).
fn find_number(s: &str, num: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut from = 0;
    while let Some(i) = s[from..].find(num) {
        let at = from + i;
        let before_ok = at == 0 || !bytes[at - 1].is_ascii_digit();
        let after = at + num.len();
        let after_ok = after >= bytes.len() || !bytes[after].is_ascii_digit();
        if before_ok && after_ok {
            return Some(at);
        }
        from = at + num.len();
    }
    None
}

fn render(doc: &DocLayout, _pages: &[ParsedPage], rasters: &[Option<Raster>]) -> Result<Package, String> {
    let mut w = Writer { doc, rels: Rels { items: Vec::new() }, media: Vec::new(), links: HashMap::new(), next_drawing: 0 };
    w.rels.add("styles", "styles.xml", false);
    w.rels.add("settings", "settings.xml", false);
    let mut parts: Vec<(String, Vec<u8>)> = Vec::new();

    // Encabezado y pie: los de la primera página que los tenga.
    let mut hf: (Option<String>, Option<String>) = (None, None);
    if let Some((i, p)) = doc.pages.iter().enumerate().find(|(_, p)| !p.header.is_empty())
        && let Some(x) = w.header_footer(&p.header, p.width, true, i)
    {
        parts.push(("word/header1.xml".into(), x.into_bytes()));
        hf.0 = Some(w.rels.add("header", "header1.xml", false));
    }
    if let Some((i, p)) = doc.pages.iter().enumerate().find(|(_, p)| !p.footer.is_empty())
        && let Some(x) = w.header_footer(&p.footer, p.width, false, i)
    {
        parts.push(("word/footer1.xml".into(), x.into_bytes()));
        hf.1 = Some(w.rels.add("footer", "footer1.xml", false));
    }

    let m = doc.margins;
    let mut body = String::new();
    let mut pending_sect: Option<String> = None;
    for (pi, page) in doc.pages.iter().enumerate() {
        let (cl, cr) = (m.left, page.width - m.right);
        let page_bands = bands(&page.body, cl, cr);

        // Párrafo de inicio de página: lleva las imágenes flotantes de la página.
        let mut anchors = String::new();
        if let Some(r) = rasters.get(pi).and_then(|r| r.as_ref()) {
            for f in &page.figures {
                if let Some(img) = r.crop(&f.bx) {
                    anchors.push_str(&w.anchor(&img, &f.bx));
                }
            }
        }
        // El salto de sección pendiente (fin de la página anterior) va en un párrafo propio.
        if let Some(s) = pending_sect.take() {
            body.push_str(&w.spacer(1.0, "", &s));
        }
        body.push_str(&w.spacer(1.0, &anchors, ""));
        let mut cursor = m.top + 1.0;

        if page_bands.is_empty() {
            pending_sect = Some(w.sect_pr(page, &[(cl, cr)], false, &hf));
            continue;
        }
        for (bi, band) in page_bands.iter().enumerate() {
            let band_start = cursor;
            let mut col_end = band_start;
            for (ci, ids) in band.members.iter().enumerate() {
                let col = band.cols[ci];
                let mut c = band_start;
                for (k, &id) in ids.iter().enumerate() {
                    let e = &page.body[id];
                    // Salto de columna antes del primer elemento de las columnas 2, 3...
                    let brk = if ci > 0 && k == 0 { r#"<w:r><w:br w:type="column"/></w:r>"# } else { "" };
                    match &e.kind {
                        Kind::Para(p) => body.push_str(&w.para(p, col, &mut c, brk)),
                        Kind::Table(t) => {
                            if !brk.is_empty() {
                                body.push_str(&w.spacer(1.0, brk, ""));
                            }
                            w.table(t, col, &mut c, &mut body);
                        }
                        Kind::Rule => {
                            let before = (e.bx.y - c).max(0.0);
                            body.push_str(&format!(
                                r#"<w:p><w:pPr><w:pBdr><w:bottom w:val="single" w:sz="6" w:space="1" w:color="auto"/></w:pBdr><w:spacing w:before="{}" w:after="0" w:line="20" w:lineRule="exact"/><w:ind w:left="{}" w:right="{}"/><w:rPr><w:sz w:val="2"/></w:rPr></w:pPr>{brk}</w:p>"#,
                                tw(before),
                                tw((e.bx.x - col.0).max(0.0)),
                                tw((col.1 - e.bx.right()).max(0.0))
                            ));
                            c += before + 1.0;
                        }
                    }
                }
                col_end = col_end.max(c);
            }
            cursor = col_end;
            // Fin del tramo: salto de sección (continuo dentro de la página; la sección del primer
            // tramo de cada página empieza en página nueva).
            let sect = w.sect_pr(page, &band.cols, bi > 0, &hf);
            let last_band = bi + 1 == page_bands.len();
            if last_band {
                pending_sect = Some(sect);
            } else {
                body.push_str(&w.spacer(1.0, "", &sect));
                cursor += 1.0;
            }
        }
    }
    // La última sección va al final del cuerpo.
    let final_sect = pending_sect.unwrap_or_else(|| {
        let p = doc.pages.last();
        match p {
            Some(p) => w.sect_pr(p, &[(m.left, p.width - m.right)], false, &hf),
            None => String::new(),
        }
    });
    let document = format!(r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document {NS}><w:body>{body}{final_sect}</w:body></w:document>"#);

    parts.push(("word/document.xml".into(), document.into_bytes()));
    parts.push(("word/styles.xml".into(), styles_xml(&doc.base).into_bytes()));
    parts.push(("word/settings.xml".into(), SETTINGS.as_bytes().to_vec()));
    parts.push(("word/_rels/document.xml.rels".into(), w.rels.xml().into_bytes()));
    let has_png = w.media.iter().any(|m| m.0.ends_with(".png"));
    let has_jpeg = w.media.iter().any(|m| m.0.ends_with(".jpeg"));
    parts.extend(w.media.drain(..));

    let mut ct = String::from(r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/>"#);
    if has_png {
        ct.push_str(r#"<Default Extension="png" ContentType="image/png"/>"#);
    }
    if has_jpeg {
        ct.push_str(r#"<Default Extension="jpeg" ContentType="image/jpeg"/>"#);
    }
    ct.push_str(r#"<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/><Override PartName="/word/settings.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.settings+xml"/><Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/>"#);
    if hf.0.is_some() {
        ct.push_str(r#"<Override PartName="/word/header1.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.header+xml"/>"#);
    }
    if hf.1.is_some() {
        ct.push_str(r#"<Override PartName="/word/footer1.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.footer+xml"/>"#);
    }
    ct.push_str("</Types>");

    let mut files = vec![
        ("[Content_Types].xml".to_string(), ct.into_bytes()),
        (
            "_rels/.rels".to_string(),
            br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/></Relationships>"#.to_vec(),
        ),
        (
            "docProps/core.xml".to_string(),
            br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><dc:creator>LiteOCR</dc:creator></cp:coreProperties>"#.to_vec(),
        ),
    ];
    files.extend(parts);
    Ok(Package { files })
}

const SETTINGS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:defaultTabStop w:val="708"/><w:characterSpacingControl w:val="doNotCompress"/><w:compat><w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="15"/></w:compat></w:settings>"#;

fn styles_xml(base: &Style) -> String {
    let f = esc(&base.font);
    let hp = (base.size * 2.0).round() as i64;
    let mut s = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:ascii="{f}" w:hAnsi="{f}" w:eastAsia="{f}" w:cs="{f}"/><w:sz w:val="{hp}"/><w:szCs w:val="{hp}"/><w:lang w:val="es-ES" w:eastAsia="en-US" w:bidi="ar-SA"/></w:rPr></w:rPrDefault><w:pPrDefault><w:pPr><w:widowControl w:val="0"/><w:spacing w:after="0" w:line="240" w:lineRule="auto"/></w:pPr></w:pPrDefault></w:docDefaults><w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/><w:qFormat/></w:style><w:style w:type="character" w:default="1" w:styleId="DefaultParagraphFont"><w:name w:val="Default Paragraph Font"/><w:uiPriority w:val="1"/><w:semiHidden/></w:style><w:style w:type="table" w:default="1" w:styleId="TableNormal"><w:name w:val="Normal Table"/><w:semiHidden/><w:tblPr><w:tblInd w:w="0" w:type="dxa"/><w:tblCellMar><w:top w:w="0" w:type="dxa"/><w:left w:w="108" w:type="dxa"/><w:bottom w:w="0" w:type="dxa"/><w:right w:w="108" w:type="dxa"/></w:tblCellMar></w:tblPr></w:style><w:style w:type="character" w:styleId="Hyperlink"><w:name w:val="Hyperlink"/><w:rPr><w:color w:val="0563C1"/><w:u w:val="single"/></w:rPr></w:style>"#
    );
    for l in 1..=6 {
        s.push_str(&format!(
            r#"<w:style w:type="paragraph" w:styleId="Heading{l}"><w:name w:val="heading {l}"/><w:basedOn w:val="Normal"/><w:next w:val="Normal"/><w:uiPriority w:val="9"/><w:qFormat/><w:pPr><w:keepNext/><w:outlineLvl w:val="{}"/></w:pPr><w:rPr><w:b/></w:rPr></w:style>"#,
            l - 1
        ));
    }
    s.push_str("</w:styles>");
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_markers() {
        assert_eq!(list_marker("1. Revisar las tasas"), Some(("1.".into(), "Revisar las tasas".into())));
        assert_eq!(list_marker("a) uno"), Some(("a)".into(), "uno".into())));
        assert_eq!(list_marker("• punto"), Some(("•".into(), "punto".into())));
        assert_eq!(list_marker("2026 fue un año"), None);
        assert_eq!(list_marker("La casa"), None);
    }

    #[test]
    fn inline_markdown() {
        let r = md_runs("Hola **mundo** y <u>más</u>");
        assert_eq!(r.len(), 4);
        assert!(r[1].bold && r[1].text == "mundo");
        assert!(r[3].underline);
        // Un párrafo que empieza por «1.» no se convierte en lista.
        let r = md_runs("1. Revisar");
        assert_eq!(r.iter().map(|x| x.text.as_str()).collect::<String>(), "1. Revisar");
    }

    #[test]
    fn numbers_and_markers() {
        assert!(is_number("10.700"));
        assert!(is_number("-12,5 %"));
        assert!(!is_number("Total"));
        assert!(is_marker_only("1. 2. 3."));
        assert!(!is_marker_only("1. Revisar"));
    }

    #[test]
    fn page_numbers() {
        assert!(is_page_number_text("Página 3"));
        assert!(is_page_number_text("- 3 -"));
        assert!(is_page_number_text("3 de 10"));
        assert!(!is_page_number_text("Capítulo 3: ingresos"));
        // posición en bytes: «á» ocupa dos
        assert_eq!(find_number("Página 12 de 120", "12"), Some(8));
        assert_eq!(find_number("Página 120", "12"), None);
    }
}
