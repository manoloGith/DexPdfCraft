//! Tablas: detección de tablas sin bordes dibujados, tablas que continúan en la página
//! siguiente y exportación de una tabla suelta (Excel, CSV, Word o Markdown).
//!
//! LiteParse ya reconoce muchas tablas (sobre todo con OCRia-nano), pero las que no tienen
//! líneas a menudo salen partidas o como párrafos sueltos, y con Tesseract casi siempre. Aquí
//! se buscan en las palabras de cada página: filas seguidas con huecos verticales comunes
//! («ríos» de espacio en blanco) que separan columnas.

use std::collections::HashSet;
use std::path::Path;

use liteparse::layout::{LayoutBlock, LayoutCell};
use liteparse::types::{ParsedPage, Rect, TextItem};

use crate::office;
use crate::raster::Bx;

fn rect_bx(r: &Rect) -> Bx {
    Bx::new(r.x, r.y, r.width, r.height)
}

fn bx_rect(b: &Bx) -> Rect {
    Rect { x: b.x, y: b.y, width: b.w, height: b.h }
}

fn item_bx(t: &TextItem) -> Bx {
    Bx::new(t.x, t.y, t.width, t.height)
}

/// Tamaño de letra de un fragmento: el del PDF o, con OCR, estimado por la altura de la caja.
fn item_size(t: &TextItem) -> f32 {
    match t.font_size {
        Some(s) if t.confidence.is_none() && s > 1.0 => s,
        _ => (t.height / 1.4).max(4.0),
    }
}

fn item_bold(t: &TextItem) -> bool {
    t.font_weight.is_some_and(|w| w >= 600) || t.font_name.as_deref().is_some_and(|n| n.to_ascii_lowercase().contains("bold"))
}

fn median(mut v: Vec<f32>) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v[v.len() / 2]
}

/// Parece una cifra (importe, porcentaje, fecha, cantidad).
fn numberish(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty()
        && t.chars().filter(|c| c.is_ascii_digit()).count() * 2 >= t.chars().filter(|c| !c.is_whitespace()).count()
}

// =====================================================================================
// Detección de tablas sin bordes
// =====================================================================================

/// Trozo de una línea separado del resto por un hueco ancho.
#[derive(Debug, Clone)]
struct Seg {
    bx: Bx,
    text: String,
    idx: Vec<usize>,
    bold: bool,
}

#[derive(Debug, Clone)]
struct Line {
    bx: Bx,
    size: f32,
    segs: Vec<Seg>,
}

/// Agrupa los fragmentos en líneas y cada línea en trozos separados por huecos anchos.
fn lines_of(page: &ParsedPage, skip: &HashSet<usize>) -> Vec<Line> {
    let mut items: Vec<(usize, &TextItem)> = page
        .text_items
        .iter()
        .enumerate()
        .filter(|(i, t)| !skip.contains(i) && !t.text.trim().is_empty() && t.width > 0.0 && t.height > 0.0)
        .collect();
    items.sort_by(|a, b| (a.1.y + a.1.height / 2.0).total_cmp(&(b.1.y + b.1.height / 2.0)));

    // Una línea acepta un fragmento que solapa en vertical la mitad de su altura. Se compara
    // con las últimas líneas abiertas: en un escaneo torcido una línea larga sube o baja.
    let mut groups: Vec<(Bx, Vec<(usize, &TextItem)>)> = Vec::new();
    for (i, t) in items {
        let b = item_bx(t);
        let found = groups.iter_mut().rev().take(4).find(|(lb, its)| {
            let ov = (lb.bottom().min(b.bottom()) - lb.y.max(b.y)).max(0.0);
            // que no se monte en horizontal con otro fragmento de la línea
            let clash = its.iter().any(|(_, o)| {
                let ob = item_bx(o);
                (ob.right().min(b.right()) - ob.x.max(b.x)) > ob.w.min(b.w) * 0.5
            });
            ov >= b.h.min(lb.h) * 0.5 && !clash
        });
        match found {
            Some((lb, its)) => {
                *lb = lb.union(&b);
                its.push((i, t));
            }
            None => groups.push((b, vec![(i, t)])),
        }
    }

    let mut lines: Vec<Line> = groups
        .into_iter()
        .map(|(bx, mut its)| {
            its.sort_by(|a, b| a.1.x.total_cmp(&b.1.x));
            let size = median(its.iter().map(|(_, t)| item_size(t)).collect());
            let gap_limit = size * 1.1;
            let mut segs: Vec<Seg> = Vec::new();
            for (i, t) in its {
                let b = item_bx(t);
                match segs.last_mut() {
                    Some(s) if b.x - s.bx.right() < gap_limit => {
                        s.bx = s.bx.union(&b);
                        s.text.push(' ');
                        s.text.push_str(t.text.trim());
                        s.idx.push(i);
                        s.bold &= item_bold(t);
                    }
                    _ => segs.push(Seg { bx: b, text: t.text.trim().to_string(), idx: vec![i], bold: item_bold(t) }),
                }
            }
            Line { bx, size, segs }
        })
        .collect();
    lines.sort_by(|a, b| a.bx.y.total_cmp(&b.bx.y));
    lines
}

/// Tabla encontrada en las palabras de una página.
#[derive(Debug, Clone)]
pub struct Found {
    pub block: LayoutBlock,
    pub items: HashSet<usize>,
    pub bx: Bx,
}

/// Busca tablas sin bordes en una página.
pub fn find_borderless(page: &ParsedPage) -> Vec<Found> {
    // Lo que está dentro de figuras no cuenta (texto de un gráfico o de un logotipo).
    let figures: Vec<Bx> = page
        .blocks
        .iter()
        .flatten()
        .filter(|b| b.kind == "figure")
        .filter_map(|b| b.bbox.as_ref().map(rect_bx))
        .collect();
    let skip: HashSet<usize> = page
        .text_items
        .iter()
        .enumerate()
        .filter(|(_, t)| {
            let (cx, cy) = (t.x + t.width / 2.0, t.y + t.height / 2.0);
            figures.iter().any(|f| cx >= f.x && cx <= f.right() && cy >= f.y && cy <= f.bottom())
        })
        .map(|(i, _)| i)
        .collect();
    let lines = lines_of(page, &skip);

    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if lines[i].segs.len() < 2 {
            i += 1;
            continue;
        }
        // Tramo de líneas seguidas: las de varios trozos son filas; entre ellas se admiten
        // hasta cuatro líneas de un trozo (celdas con el texto partido en varias líneas).
        let mut run = vec![i];
        let mut pending: Vec<usize> = Vec::new();
        let mut gaps: Vec<f32> = Vec::new();
        let (mut span_l, mut span_r) = (lines[i].bx.x, lines[i].bx.right());
        let mut j = i + 1;
        while j < lines.len() {
            let prev = &lines[*pending.last().unwrap_or(run.last().unwrap())];
            let l = &lines[j];
            // Con la altura de las líneas: las cajas de Tesseract son ajustadas y las de OCRia
            // holgadas, así que el tamaño de letra estimado no sirve igual para los dos.
            let gap = l.bx.y - prev.bx.bottom();
            if gap > prev.bx.h.max(l.bx.h) * 2.5 {
                break;
            }
            // Un hueco mucho mayor que el que había entre las filas anteriores: fin de la tabla.
            // (Solo entre filas: las líneas de una celda partida van muy juntas.)
            let row_line = l.segs.len() >= 2;
            if row_line && gaps.len() >= 2 && gap > (median(gaps.clone()) * 2.2).max(prev.bx.h * 0.6) {
                break;
            }
            // Una línea de párrafo (un trozo que ocupa más de media tabla) corta la tabla.
            if l.segs.iter().any(|s| s.bx.w > (span_r - span_l) * 0.55) {
                break;
            }
            if row_line && pending.is_empty() {
                gaps.push(gap.max(0.0));
            }
            span_l = span_l.min(l.bx.x);
            span_r = span_r.max(l.bx.right());
            if l.segs.len() >= 2 {
                run.append(&mut pending);
                run.push(j);
            } else {
                pending.push(j);
                if pending.len() > 4 {
                    break;
                }
            }
            j += 1;
        }
        let next = run.last().copied().unwrap_or(i) + 1;
        if let Some(f) = build_table(&lines, &run, false) {
            out.push(f);
            i = next;
        } else {
            i += 1;
        }
    }
    out
}

/// Tabla dentro del recuadro que marca el usuario (en puntos de la página): se usan las
/// palabras cuyo centro cae dentro y se arma la tabla sin los filtros de la detección automática.
pub fn find_in_region(page: &ParsedPage, region: &Bx) -> Option<Found> {
    let skip: HashSet<usize> = page
        .text_items
        .iter()
        .enumerate()
        .filter(|(_, t)| {
            let (cx, cy) = (t.x + t.width / 2.0, t.y + t.height / 2.0);
            !(cx >= region.x && cx <= region.right() && cy >= region.y && cy <= region.bottom())
        })
        .map(|(i, _)| i)
        .collect();
    let lines = lines_of(page, &skip);
    if lines.is_empty() {
        return None;
    }
    let run: Vec<usize> = (0..lines.len()).collect();
    build_table(&lines, &run, true)
}

/// Columnas y filas de un tramo de líneas; `None` si no parece una tabla.
/// Con `forced` (recuadro que marca el usuario) no se aplican los filtros contra falsos
/// positivos: se hace la mejor tabla posible con lo que haya.
fn build_table(lines: &[Line], run: &[usize], forced: bool) -> Option<Found> {
    let mut multi: Vec<&Line> = run.iter().map(|&k| &lines[k]).filter(|l| l.segs.len() >= 2).collect();
    if forced && multi.is_empty() {
        multi = run.iter().map(|&k| &lines[k]).collect();
    }
    if multi.is_empty() || (!forced && multi.len() < 3) {
        return None;
    }
    let size = median(multi.iter().map(|l| l.size).collect());
    let x0 = multi.iter().flat_map(|l| &l.segs).map(|s| s.bx.x).fold(f32::MAX, f32::min);
    let x1 = multi.iter().flat_map(|l| &l.segs).map(|s| s.bx.right()).fold(f32::MIN, f32::max);
    let nb = ((x1 - x0).ceil() as usize).max(1);

    // Cobertura por columna de 1 pt: cuántas filas tienen texto ahí. Los trozos muy anchos
    // (un título o una nota que abarca varias columnas) no cuentan si son pocos.
    let wide = |s: &Seg| s.bx.w > (x1 - x0) * 0.45;
    let n_wide = multi.iter().filter(|l| l.segs.iter().any(wide)).count();
    let skip_wide = n_wide <= (multi.len() / 8).max(1) && multi.len() >= 4;
    let mut cover = vec![0usize; nb];
    for l in &multi {
        let mut row = vec![false; nb];
        for s in l.segs.iter().filter(|s| !(skip_wide && wide(s))) {
            let a = ((s.bx.x - x0).floor() as usize).min(nb - 1);
            let b = ((s.bx.right() - x0).ceil() as usize).min(nb);
            for v in &mut row[a..b] {
                *v = true;
            }
        }
        for (c, v) in cover.iter_mut().zip(row) {
            *c += v as usize;
        }
    }
    let allowed = 0;
    let min_gap = (size * 0.8).ceil() as usize;
    let mut seps: Vec<(f32, f32)> = Vec::new();
    let mut k = 0;
    while k < nb {
        if cover[k] <= allowed {
            let s = k;
            while k < nb && cover[k] <= allowed {
                k += 1;
            }
            if s > 0 && k < nb && k - s >= min_gap {
                seps.push((x0 + s as f32, x0 + k as f32));
            }
        } else {
            k += 1;
        }
    }
    if seps.is_empty() && !forced {
        return None;
    }
    // Límites de columna: los centros de los ríos.
    let mut bounds = vec![f32::MIN];
    bounds.extend(seps.iter().map(|(a, b)| (a + b) / 2.0));
    bounds.push(f32::MAX);
    let ncols = bounds.len() - 1;
    let col_of = |b: &Bx| -> usize {
        let c = b.x + b.w / 2.0;
        (0..ncols).find(|&k| c >= bounds[k] && c < bounds[k + 1]).unwrap_or(ncols - 1)
    };

    // Filas: cada línea de varios trozos abre una; las de un trozo continúan la anterior.
    struct Cell {
        text: String,
        bx: Option<Bx>,
        idx: Vec<usize>,
        bold: bool,
    }
    let mut rows: Vec<Vec<Cell>> = Vec::new();
    for &k in run {
        let l = &lines[k];
        // Sin columnas (recuadro de una sola columna), cada línea es una fila.
        if l.segs.len() >= 2 || rows.is_empty() || ncols == 1 {
            rows.push((0..ncols).map(|_| Cell { text: String::new(), bx: None, idx: Vec::new(), bold: true }).collect());
        }
        let Some(row) = rows.last_mut() else { continue };
        for s in &l.segs {
            let c = &mut row[col_of(&s.bx)];
            if !c.text.is_empty() {
                c.text.push(' ');
            }
            c.text.push_str(&s.text);
            c.bx = Some(c.bx.map_or(s.bx, |b| b.union(&s.bx)));
            c.idx.extend(&s.idx);
            c.bold &= s.bold;
        }
    }

    // Filtros contra falsos positivos.
    let used: Vec<usize> = (0..ncols).filter(|&c| rows.iter().any(|r| !r[c].text.is_empty())).collect();
    if forced {
        if used.is_empty() {
            return None;
        }
        return Some(finish(rows.into_iter().map(|r| r.into_iter().map(|c| (c.text, c.bx, c.idx, c.bold)).collect()).collect(), &used));
    }
    let full_rows = rows.iter().filter(|r| r.iter().filter(|c| !c.text.is_empty()).count() >= 2).count();
    if full_rows * 10 < rows.len() * 6 {
        return None;
    }
    // Texto a dos columnas: todas las «celdas» son frases largas. Una tabla tiene al menos una
    // columna de celdas cortas.
    let short_col = (0..ncols).any(|c| {
        let words: Vec<f32> = rows
            .iter()
            .filter(|r| !r[c].text.is_empty())
            .map(|r| r[c].text.split_whitespace().count() as f32)
            .collect();
        !words.is_empty() && median(words) <= 4.0
    });
    if !short_col {
        return None;
    }
    // Una columna solo de marcadores («1.», «2.», «•») es una lista junto a otra columna de
    // texto, no una tabla.
    let is_marker = |t: &str| {
        let t = t.trim();
        matches!(t, "•" | "·" | "-" | "–" | "▪" | "○")
            || ((t.ends_with('.') || t.ends_with(')')) && t.len() <= 4 && t[..t.len() - 1].chars().all(|c| c.is_ascii_alphanumeric()))
    };
    let marker_col = (0..ncols).any(|c| {
        let v: Vec<&str> = rows.iter().map(|r| r[c].text.as_str()).filter(|t| !t.is_empty()).collect();
        v.len() >= 2 && v.iter().all(|t| is_marker(t))
    });
    if marker_col {
        return None;
    }
    // Texto corrido (dos columnas de un artículo mal partidas): pocas cifras y muchas palabras
    // por celda.
    let filled: Vec<&Cell> = rows.iter().flatten().filter(|c| !c.text.is_empty()).collect();
    let numeric = filled.iter().filter(|c| numberish(&c.text)).count() as f32 / filled.len().max(1) as f32;
    let words = filled.iter().map(|c| c.text.split_whitespace().count()).sum::<usize>() as f32 / filled.len().max(1) as f32;
    if numeric < 0.15 && words > 3.5 {
        return None;
    }
    // Columnas vacías (un río doble): fuera.
    if used.len() < 2 {
        return None;
    }
    Some(finish(rows.into_iter().map(|r| r.into_iter().map(|c| (c.text, c.bx, c.idx, c.bold)).collect()).collect(), &used))
}

/// Celda en construcción: texto, caja, fragmentos y si es negrita.
type RawCell = (String, Option<Bx>, Vec<usize>, bool);

/// Cabecera, celdas y caja de la tabla a partir de las filas y las columnas con contenido.
fn finish(rows: Vec<Vec<RawCell>>, used: &[usize]) -> Found {

    // Cabecera: primera fila en negrita (texto nativo) o sin cifras sobre columnas de cifras.
    let body_numeric = used.iter().any(|&c| {
        let body: Vec<&RawCell> = rows[1..].iter().map(|r| &r[c]).filter(|x| !x.0.is_empty()).collect();
        !body.is_empty() && body.iter().filter(|x| numberish(&x.0)).count() * 10 >= body.len() * 6
    });
    let first = &rows[0];
    let first_bold = first.iter().filter(|c| !c.0.is_empty()).all(|c| c.3)
        && rows[1..].iter().flatten().filter(|c| !c.0.is_empty()).any(|c| !c.3);
    let first_text = first.iter().filter(|c| !c.0.is_empty()).all(|c| !numberish(&c.0));
    let has_header = rows.len() >= 2 && (first_bold || (first_text && body_numeric));

    let mut items: HashSet<usize> = HashSet::new();
    let mut tb: Option<Bx> = None;
    let mut out_rows: Vec<Vec<LayoutCell>> = rows
        .into_iter()
        .map(|r| {
            used.iter()
                .map(|&c| {
                    let cell = &r[c];
                    items.extend(&cell.2);
                    if let Some(b) = cell.1 {
                        tb = Some(tb.map_or(b, |t| t.union(&b)));
                    }
                    LayoutCell {
                        text: cell.0.clone(),
                        bbox: cell.1.as_ref().map(bx_rect),
                        colspan: None,
                        rowspan: None,
                        text_item_indices: cell.2.clone(),
                    }
                })
                .collect()
        })
        .collect();
    let bx = tb.unwrap_or(Bx { x: 0.0, y: 0.0, w: 0.0, h: 0.0 });
    let header = has_header.then(|| out_rows.remove(0));
    let mut all: Vec<usize> = items.iter().copied().collect();
    all.sort_unstable();
    Found { block: table_block(bx, header, out_rows, all), items, bx }
}

fn table_block(bx: Bx, header: Option<Vec<LayoutCell>>, rows: Vec<Vec<LayoutCell>>, idx: Vec<usize>) -> LayoutBlock {
    LayoutBlock {
        kind: "table".into(),
        text: None,
        level: None,
        bold: false,
        italic: false,
        ordered: None,
        marker: None,
        lines: None,
        lang: None,
        header,
        rows: Some(rows),
        header_rows: None,
        id: None,
        format: None,
        bbox: Some(bx_rect(&bx)),
        text_item_indices: idx,
    }
}

fn text_block(kind: &str, text: String, bx: Bx, idx: Vec<usize>, level: Option<u8>) -> LayoutBlock {
    LayoutBlock {
        kind: kind.into(),
        text: Some(text),
        level,
        bold: false,
        italic: false,
        ordered: None,
        marker: None,
        lines: None,
        lang: None,
        header: None,
        rows: None,
        header_rows: None,
        id: None,
        format: None,
        bbox: Some(bx_rect(&bx)),
        text_item_indices: idx,
    }
}

pub fn is_table(b: &LayoutBlock) -> bool {
    matches!(b.kind.as_str(), "table" | "merged_table")
}

/// Texto de unos fragmentos, línea a línea.
fn text_of(page: &ParsedPage, idx: &[usize]) -> (String, Option<Bx>) {
    let set: HashSet<usize> = page.text_items.iter().enumerate().map(|(i, _)| i).filter(|i| !idx.contains(i)).collect();
    let lines = lines_of(page, &set);
    let text = lines
        .iter()
        .map(|l| l.segs.iter().map(|s| s.text.as_str()).collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join(" ");
    let bx = lines.iter().map(|l| l.bx).reduce(|a, b| a.union(&b));
    (text, bx)
}

/// Mejora las tablas de una página: añade las tablas sin bordes que LiteParse no vio (o vio
/// partidas) y saca de las tablas el título que a veces se cuela como primera fila.
/// Devuelve si cambió algo (entonces hay que regenerar el Markdown de la página).
pub fn improve_page(page: &mut ParsedPage) -> bool {
    let mut changed = split_title_rows(page);
    let Some(blocks) = page.blocks.clone() else { return changed };

    let mut blocks = blocks;
    for f in find_borderless(page) {
        // ¿LiteParse ya tiene esta tabla (o una mayor que la contiene)? Entonces se queda la
        // suya, que sabe de celdas combinadas y de cabeceras de varias filas. La nuestra solo
        // sustituye a tablas partidas o a párrafos.
        let same = blocks.iter().filter(|b| is_table(b)).any(|b| {
            if !b.text_item_indices.is_empty() {
                let e: HashSet<usize> = b.text_item_indices.iter().copied().collect();
                let common = e.intersection(&f.items).count() as f32;
                common >= f.items.len() as f32 * 0.85
            } else {
                b.bbox.as_ref().map(rect_bx).is_some_and(|bb| bb.inflate(3.0).intersection_area(&f.bx) >= f.bx.area() * 0.8)
            }
        });
        // Si pisa dos o más tablas de LiteParse con distinto número de columnas, son tablas
        // distintas y se respetan; con las mismas columnas es una tabla que LiteParse partió.
        let cols: Vec<usize> = blocks
            .iter()
            .filter(|b| is_table(b))
            .filter(|b| b.bbox.as_ref().map(rect_bx).is_some_and(|bb| bb.intersection_area(&f.bx) > bb.area() * 0.3))
            .map(|b| grid_of(b).ncols())
            .collect();
        let distinct = cols.len() >= 2 && cols.iter().any(|c| *c != cols[0]);
        if same || distinct {
            continue;
        }

        let mut out: Vec<LayoutBlock> = Vec::with_capacity(blocks.len() + 1);
        let mut inserted = false;
        for b in blocks.drain(..) {
            if b.kind == "figure" || b.kind == "page_header" || b.kind == "page_footer" {
                out.push(b);
                continue;
            }
            let inside = if !b.text_item_indices.is_empty() {
                let n = b.text_item_indices.iter().filter(|i| f.items.contains(i)).count();
                n as f32 / b.text_item_indices.len() as f32
            } else {
                b.bbox.as_ref().map(rect_bx).map_or(0.0, |bb| bb.intersection_area(&f.bx) / bb.area().max(1.0))
            };
            if inside >= 0.5 {
                // El bloque pasa a la tabla (los fragmentos que queden fuera se pierden solo si
                // no tenía índices).
                if !inserted {
                    out.push(f.block.clone());
                    inserted = true;
                }
                if !b.text_item_indices.is_empty() && !is_table(&b) {
                    let rest: Vec<usize> = b.text_item_indices.iter().copied().filter(|i| !f.items.contains(i)).collect();
                    if !rest.is_empty() {
                        let (text, bx) = text_of(page, &rest);
                        if let Some(bx) = bx {
                            out.push(text_block("paragraph", text, bx, rest, None));
                        }
                    }
                }
                continue;
            }
            if inside > 0.0 && !b.text_item_indices.is_empty() && !is_table(&b) {
                // Párrafo que se comió alguna fila: se queda con lo suyo.
                let rest: Vec<usize> = b.text_item_indices.iter().copied().filter(|i| !f.items.contains(i)).collect();
                let (text, bx) = text_of(page, &rest);
                let before = bx.is_some_and(|bx| bx.y < f.bx.y);
                if !before && !inserted {
                    out.push(f.block.clone());
                    inserted = true;
                }
                if let Some(bx) = bx {
                    out.push(LayoutBlock { text: Some(text), bbox: Some(bx_rect(&bx)), text_item_indices: rest, ..b });
                }
                continue;
            }
            if !inserted && b.bbox.as_ref().is_some_and(|bb| bb.y > f.bx.bottom()) {
                out.push(f.block.clone());
                inserted = true;
            }
            out.push(b);
        }
        if !inserted {
            out.push(f.block.clone());
        }
        blocks = out;
        changed = true;
    }
    if changed {
        page.markdown = page_markdown(&blocks);
        page.blocks = Some(blocks);
    }
    changed
}

/// OCRia-nano a veces mete el título que va justo encima de la tabla como primera fila con
/// una sola celda. Si esa fila tiene letra más grande que el resto, se saca como título.
fn split_title_rows(page: &mut ParsedPage) -> bool {
    let Some(blocks) = page.blocks.as_mut() else { return false };
    let items = &page.text_items;
    let mut changed = false;
    let mut i = 0;
    while i < blocks.len() {
        let b = &blocks[i];
        if !is_table(b) || b.header.is_some() {
            i += 1;
            continue;
        }
        let rows = b.rows.clone().unwrap_or_default();
        if rows.len() < 3 {
            i += 1;
            continue;
        }
        let first = &rows[0];
        let filled: Vec<&LayoutCell> = first.iter().filter(|c| !c.text.trim().is_empty()).collect();
        let max_cols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
        if filled.len() != 1 || max_cols < 2 {
            i += 1;
            continue;
        }
        let cell = filled[0];
        let cb = cell.bbox.as_ref().map(rect_bx);
        // Alto de la letra de la fila frente al del resto de la tabla (cajas de texto dentro).
        let h_of = |bx: &Bx| -> Vec<f32> {
            items
                .iter()
                .filter(|t| {
                    let (cx, cy) = (t.x + t.width / 2.0, t.y + t.height / 2.0);
                    cx >= bx.x && cx <= bx.right() && cy >= bx.y && cy <= bx.bottom()
                })
                .map(item_size)
                .collect()
        };
        let Some(cb) = cb else {
            i += 1;
            continue;
        };
        let title = median(h_of(&cb));
        let rest: Vec<f32> = rows[1..].iter().flatten().filter_map(|c| c.bbox.as_ref().map(rect_bx)).flat_map(|b| h_of(&b)).collect();
        let body = median(rest);
        if title <= 0.0 || body <= 0.0 || title < body * 1.15 {
            i += 1;
            continue;
        }
        let heading = text_block("heading", cell.text.trim().to_string(), cb, cell.text_item_indices.clone(), Some(2));
        let mut t = blocks[i].clone();
        let mut new_rows = rows[1..].to_vec();
        if t.kind == "merged_table" {
            t.header_rows = t.header_rows.map(|h| h.saturating_sub(1));
        }
        if let Some(bb) = new_rows.iter().flatten().filter_map(|c| c.bbox.as_ref().map(rect_bx)).reduce(|a, b| a.union(&b)) {
            t.bbox = Some(bx_rect(&bb));
        }
        t.rows = Some(std::mem::take(&mut new_rows));
        blocks[i] = t;
        blocks.insert(i, heading);
        changed = true;
        i += 2;
    }
    if changed {
        page.markdown = page_markdown(page.blocks.as_deref().unwrap_or_default());
    }
    changed
}

/// Markdown de una página a partir de sus bloques (en orden de lectura).
pub fn page_markdown(blocks: &[LayoutBlock]) -> String {
    let mut out: Vec<String> = Vec::new();
    for b in blocks {
        let text = b.text.clone().unwrap_or_default();
        match b.kind.as_str() {
            "heading" => out.push(format!("{} {}", "#".repeat(b.level.unwrap_or(2).clamp(1, 6) as usize), text.trim())),
            "paragraph" | "page_header" | "page_footer" => {
                if !text.trim().is_empty() {
                    out.push(text.trim().to_string())
                }
            }
            "list_item" => {
                let m = b.marker.clone().filter(|m| !m.is_empty()).unwrap_or_else(|| "-".into());
                let m = if m.ends_with('.') || m.ends_with(')') || m == "-" || m == "*" { m } else { "-".into() };
                out.push(format!("{m} {}", text.trim()));
            }
            "code" => out.push(format!("```\n{}\n```", b.lines.clone().unwrap_or_default().join("\n"))),
            "grid_fallback" => out.push(b.lines.clone().unwrap_or_default().join("\n")),
            "rule" => out.push("---".into()),
            "table" | "merged_table" => out.push(grid_of(b).markdown()),
            _ => {}
        }
    }
    out.join("\n\n")
}

// =====================================================================================
// Rejilla de una tabla y tablas que continúan en la página siguiente
// =====================================================================================

/// Tabla como rejilla rectangular, con las celdas combinadas aparte.
#[derive(Debug, Clone, Default)]
pub struct Grid {
    pub cells: Vec<Vec<String>>,
    /// (fila, columna, filas, columnas) de cada celda combinada
    pub merges: Vec<(usize, usize, usize, usize)>,
    pub header_rows: usize,
    /// borde izquierdo de cada columna en la página (para emparejar continuaciones)
    pub col_x: Vec<f32>,
}

impl Grid {
    pub fn ncols(&self) -> usize {
        self.cells.first().map_or(0, Vec::len)
    }

    pub fn markdown(&self) -> String {
        if self.cells.is_empty() {
            return String::new();
        }
        let esc = |s: &str| s.replace('|', "\\|").replace('\n', " ");
        let n = self.ncols();
        let mut s = String::new();
        for (r, row) in self.cells.iter().enumerate() {
            s.push_str("| ");
            s.push_str(&row.iter().map(|c| esc(c)).collect::<Vec<_>>().join(" | "));
            s.push_str(" |\n");
            if r == 0 {
                s.push_str(&format!("|{}\n", " --- |".repeat(n)));
            }
        }
        s.trim_end().to_string()
    }

    /// Añade debajo las filas de una continuación (sin repetir la cabecera).
    fn append(&mut self, other: &Grid) {
        // Cabecera repetida en la página siguiente: se quita.
        let h = self.header_rows;
        let skip = if h > 0 && other.cells.len() > h && other.cells[..h] == self.cells[..h] { h } else { 0 };
        let base = self.cells.len();
        let n = self.ncols();
        for row in other.cells.iter().skip(skip) {
            let mut row = row.clone();
            row.resize(n.max(row.len()), String::new());
            self.cells.push(row);
        }
        for &(r, c, rs, cs) in &other.merges {
            if r >= skip {
                self.merges.push((base + r - skip, c, rs, cs));
            }
        }
    }
}

/// Rejilla de un bloque de tabla de LiteParse (`table` o `merged_table`).
pub fn grid_of(b: &LayoutBlock) -> Grid {
    let mut rows: Vec<Vec<LayoutCell>> = Vec::new();
    let mut header_rows = b.header_rows.unwrap_or(0);
    if let Some(h) = &b.header {
        rows.push(h.clone());
        header_rows = 1;
    }
    rows.extend(b.rows.clone().unwrap_or_default());
    let nrows = rows.len();
    let mut occupied: Vec<Vec<bool>> = vec![Vec::new(); nrows];
    let mut placed: Vec<(usize, usize, usize, usize, &LayoutCell)> = Vec::new();
    for (r, row) in rows.iter().enumerate() {
        let mut c = 0;
        for cell in row {
            while occupied[r].get(c).copied().unwrap_or(false) {
                c += 1;
            }
            let cs = cell.colspan.unwrap_or(1).max(1) as usize;
            let rs = (cell.rowspan.unwrap_or(1).max(1) as usize).min(nrows - r);
            for occ in occupied.iter_mut().skip(r).take(rs) {
                if occ.len() < c + cs {
                    occ.resize(c + cs, false);
                }
                for v in &mut occ[c..c + cs] {
                    *v = true;
                }
            }
            placed.push((r, c, rs, cs, cell));
            c += cs;
        }
    }
    let ncols = occupied.iter().map(Vec::len).max().unwrap_or(0);
    let mut cells = vec![vec![String::new(); ncols]; nrows];
    let mut merges = Vec::new();
    let mut xs: Vec<Vec<f32>> = vec![Vec::new(); ncols];
    for (r, c, rs, cs, cell) in placed {
        cells[r][c] = cell.text.trim().to_string();
        if rs > 1 || cs > 1 {
            merges.push((r, c, rs, cs));
        }
        if cs == 1 {
            if let Some(bb) = &cell.bbox {
                xs[c].push(bb.x);
            }
        }
    }
    let col_x = xs.into_iter().map(median).collect();
    Grid { cells, merges, header_rows, col_x }
}

/// Una tabla lógica: uno o varios trozos (página, índice del bloque) que forman la misma
/// tabla porque continúa tras un salto de página.
#[derive(Debug, Clone)]
pub struct LogicalTable {
    pub parts: Vec<(usize, usize)>,
    pub grid: Grid,
}

/// Agrupa las tablas del documento: una tabla al final de una página y otra al principio de
/// la siguiente con las mismas columnas son la misma tabla.
pub fn logical_tables(pages: &[ParsedPage]) -> Vec<LogicalTable> {
    let mut out: Vec<LogicalTable> = Vec::new();
    // ¿La última tabla abierta puede continuar en la página siguiente?
    let mut open: Option<usize> = None;
    for (pi, p) in pages.iter().enumerate() {
        let blocks: Vec<&LayoutBlock> = p.blocks.iter().flatten().collect();
        // Bloques del cuerpo: sin encabezados/pies ni números de página sueltos.
        let body: Vec<usize> = (0..blocks.len())
            .filter(|&i| {
                let b = blocks[i];
                if matches!(b.kind.as_str(), "page_header" | "page_footer") {
                    return false;
                }
                let chrome_zone = b.bbox.as_ref().is_some_and(|bb| bb.y > p.page_height * 0.9 || bb.y + bb.height < p.page_height * 0.08);
                let short = b.text.as_deref().is_some_and(|t| t.chars().count() < 60);
                !(chrome_zone && short && !is_table(b))
            })
            .collect();
        let first_body = body.first().copied();
        let last_body = body.last().copied();
        let mut next_open = None;
        for (bi, b) in blocks.iter().enumerate() {
            if !is_table(b) {
                continue;
            }
            let g = grid_of(b);
            let continues = Some(bi) == first_body
                && open.is_some_and(|o| {
                    let prev = &out[o].grid;
                    same_columns(prev, &g)
                });
            if continues {
                let o = open.unwrap();
                out[o].grid.append(&g);
                out[o].parts.push((pi, bi));
                if Some(bi) == last_body {
                    next_open = Some(o);
                }
            } else {
                out.push(LogicalTable { parts: vec![(pi, bi)], grid: g });
                if Some(bi) == last_body {
                    next_open = Some(out.len() - 1);
                }
            }
        }
        open = next_open;
    }
    out
}

/// Mismas columnas: mismo número y bordes izquierdos parecidos (o la misma cabecera).
fn same_columns(a: &Grid, b: &Grid) -> bool {
    if a.ncols() != b.ncols() || a.ncols() == 0 {
        return false;
    }
    if a.header_rows > 0 && b.cells.len() > a.header_rows && b.cells[..a.header_rows] == a.cells[..a.header_rows] {
        return true;
    }
    a.col_x.iter().zip(&b.col_x).all(|(x, y)| x.is_nan() || y.is_nan() || (x - y).abs() < 18.0)
}

// =====================================================================================
// Exportar una tabla
// =====================================================================================

/// Guarda una tabla según la extensión: `.xlsx`, `.csv`, `.docx` o `.md`.
pub fn export(grid: &Grid, out: &Path) -> Result<(), String> {
    let ext = out.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "xlsx" => export_xlsx(grid, out),
        "csv" => export_csv(grid, out),
        "docx" => office::write_docx(&[grid.markdown()], out),
        "md" => std::fs::write(out, grid.markdown() + "\n").map_err(|e| e.to_string()),
        _ => Err(format!("formato no admitido: .{ext}")),
    }
}

pub fn export_xlsx(grid: &Grid, out: &Path) -> Result<(), String> {
    let mut wb = rust_xlsxwriter::Workbook::new();
    let ws = wb.add_worksheet().set_name("Tabla").map_err(|e| e.to_string())?;
    write_grid(ws, 0, grid).map_err(|e| e.to_string())?;
    ws.autofit();
    wb.save(out).map_err(|e| format!("no se pudo escribir el Excel: {e}"))
}

/// Escribe la rejilla en una hoja a partir de la fila `top` (cabecera en negrita, números
/// como números, celdas combinadas).
pub fn write_grid(ws: &mut rust_xlsxwriter::Worksheet, top: u32, g: &Grid) -> Result<(), rust_xlsxwriter::XlsxError> {
    use rust_xlsxwriter::{Format, FormatAlign, FormatBorder};
    let header = Format::new()
        .set_bold()
        .set_background_color(0xDDEBF7)
        .set_border(FormatBorder::Thin)
        .set_align(FormatAlign::VerticalCenter)
        .set_text_wrap();
    let cell = Format::new().set_border(FormatBorder::Thin).set_text_wrap().set_align(FormatAlign::Top);
    let hdr = g.header_rows.max(1);
    let fmt = |r: usize| if r < hdr { &header } else { &cell };
    for (r, row) in g.cells.iter().enumerate() {
        for (c, text) in row.iter().enumerate() {
            let (rr, cc) = (top + r as u32, c as u16);
            match office::parse_number(text) {
                Some(n) if r >= hdr => ws.write_number_with_format(rr, cc, n, fmt(r))?,
                _ => ws.write_string_with_format(rr, cc, text, fmt(r))?,
            };
        }
    }
    for &(r, c, rs, cs) in &g.merges {
        let text = g.cells.get(r).and_then(|row| row.get(c)).cloned().unwrap_or_default();
        let (r0, c0) = (top + r as u32, c as u16);
        let (r1, c1) = (r0 + rs as u32 - 1, c0 + cs as u16 - 1);
        ws.merge_range(r0, c0, r1, c1, &text, fmt(r))?;
    }
    Ok(())
}

/// CSV con punto y coma (lo que espera Excel en español) y BOM para que lea bien las tildes.
pub fn export_csv(g: &Grid, out: &Path) -> Result<(), String> {
    let mut s = String::from("\u{feff}");
    for row in &g.cells {
        let line: Vec<String> = row
            .iter()
            .map(|c| if c.contains([';', '"', '\n']) { format!("\"{}\"", c.replace('"', "\"\"")) } else { c.clone() })
            .collect();
        s.push_str(&line.join(";"));
        s.push_str("\r\n");
    }
    std::fs::write(out, s).map_err(|e| format!("no se pudo escribir {}: {e}", out.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(text: &str, x: f32, y: f32, w: f32) -> TextItem {
        let mut t: TextItem = serde_json::from_value(serde_json::json!({
            "text": text, "x": x, "y": y, "width": w, "height": 10.0, "rotation": 0.0, "font_name": null, "font_size": 10.0,
        }))
        .expect("TextItem");
        t.font_size = Some(10.0);
        t
    }

    fn page(items: Vec<TextItem>) -> ParsedPage {
        let mut p: ParsedPage = serde_json::from_value(serde_json::json!({
            "page_number": 1, "page_width": 600.0, "page_height": 800.0, "text": "", "markdown": "",
            "text_items": [],
        }))
        .expect("ParsedPage");
        p.text_items = items;
        p.blocks = Some(Vec::new());
        p
    }

    #[test]
    fn region_forces_a_table() {
        // Solo dos filas y una columna de texto suelto: la detección automática no la acepta,
        // pero dentro de un recuadro marcado sí se arma.
        let mut v = Vec::new();
        for (i, (a, b)) in [("Nombre", "Ana"), ("Ciudad", "Sevilla")].iter().enumerate() {
            let y = 100.0 + i as f32 * 20.0;
            v.push(item(a, 50.0, y, 50.0));
            v.push(item(b, 200.0, y, 50.0));
        }
        v.push(item("Fuera del recuadro", 50.0, 400.0, 120.0));
        let p = page(v);
        assert!(find_borderless(&p).is_empty());
        let f = find_in_region(&p, &Bx::new(40.0, 90.0, 300.0, 60.0)).expect("tabla");
        let g = grid_of(&f.block);
        assert_eq!(g.ncols(), 2);
        assert_eq!(g.cells.len(), 2);
        assert_eq!(g.cells[1][1], "Sevilla");
        assert!(find_in_region(&p, &Bx::new(400.0, 600.0, 50.0, 50.0)).is_none());
    }

    #[test]
    fn finds_borderless_table() {
        let mut v = Vec::new();
        let rows = [("Artículo", "Unidades", "Precio"), ("Papel", "40", "3,95"), ("Tóner", "6", "64,20"), ("Grapadora", "8", "12,50")];
        for (i, (a, b, c)) in rows.iter().enumerate() {
            let y = 100.0 + i as f32 * 20.0;
            v.push(item(a, 50.0, y, 60.0));
            v.push(item(b, 250.0, y, 40.0));
            v.push(item(c, 400.0, y, 40.0));
        }
        let p = page(v);
        let f = find_borderless(&p);
        assert_eq!(f.len(), 1);
        let g = grid_of(&f[0].block);
        assert_eq!(g.ncols(), 3);
        assert_eq!(g.header_rows, 1);
        assert_eq!(g.cells[2][2], "64,20");
    }

    #[test]
    fn two_column_prose_is_not_a_table() {
        let mut v = Vec::new();
        for i in 0..6 {
            let y = 100.0 + i as f32 * 14.0;
            v.push(item("durante el ejercicio se han tramitado más expedientes", 50.0, y, 220.0));
            v.push(item("gracias a la incorporación de nuevas herramientas", 320.0, y, 220.0));
        }
        assert!(find_borderless(&page(v)).is_empty());
    }

    #[test]
    fn continued_table_keeps_one_header() {
        let mut a = Grid { cells: vec![vec!["A".into(), "B".into()], vec!["1".into(), "2".into()]], header_rows: 1, ..Default::default() };
        let b = Grid { cells: vec![vec!["A".into(), "B".into()], vec!["3".into(), "4".into()]], header_rows: 1, ..Default::default() };
        a.col_x = vec![10.0, 100.0];
        assert!(same_columns(&a, &b));
        a.append(&b);
        assert_eq!(a.cells.len(), 3);
        assert_eq!(a.cells[2][0], "3");
    }

    #[test]
    fn csv_quotes() {
        let g = Grid { cells: vec![vec!["a;b".into(), "c".into()]], ..Default::default() };
        let p = std::env::temp_dir().join("liteocr_test.csv");
        export_csv(&g, &p).unwrap();
        let s = std::fs::read_to_string(&p).unwrap();
        assert!(s.contains("\"a;b\";c"));
    }
}
