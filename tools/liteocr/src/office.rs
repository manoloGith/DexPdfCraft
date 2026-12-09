//! Word y Excel a partir del Markdown que genera LiteParse (encabezados, párrafos, listas y
//! tablas, página a página).

use std::path::Path;

use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Span {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Heading(u8, Vec<Span>),
    Paragraph(Vec<Span>),
    /// Elemento de lista: nivel de anidamiento, número (listas numeradas) y texto.
    ListItem(usize, Option<u64>, Vec<Span>),
    /// Filas de celdas; la primera es la cabecera.
    Table(Vec<Vec<String>>),
}

pub fn plain(spans: &[Span]) -> String {
    spans.iter().map(|s| s.text.as_str()).collect::<String>().trim().to_string()
}

/// Bloques de una página de Markdown.
pub fn parse_markdown(md: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut spans: Vec<Span> = Vec::new();
    let (mut bold, mut italic) = (0u32, 0u32);
    let mut heading: Option<u8> = None;
    let mut lists: Vec<Option<u64>> = Vec::new();
    let mut item_number: Option<u64> = None;
    let mut in_item = false;
    let mut table: Option<Vec<Vec<String>>> = None;
    let mut row: Vec<String> = Vec::new();
    let mut cell = String::new();
    let mut in_cell = false;

    let push_text = |spans: &mut Vec<Span>, t: &str, bold: u32, italic: u32| {
        let (b, i) = (bold > 0, italic > 0);
        match spans.last_mut() {
            Some(last) if last.bold == b && last.italic == i => last.text.push_str(t),
            _ => spans.push(Span { text: t.to_string(), bold: b, italic: i }),
        }
    };
    let flush = |blocks: &mut Vec<Block>, spans: &mut Vec<Span>, heading: Option<u8>, item: Option<(usize, Option<u64>)>| {
        if plain(spans).is_empty() {
            spans.clear();
            return;
        }
        let s = std::mem::take(spans);
        blocks.push(match (heading, item) {
            (Some(l), _) => Block::Heading(l, s),
            (None, Some((lvl, n))) => Block::ListItem(lvl, n, s),
            _ => Block::Paragraph(s),
        });
    };

    for ev in Parser::new_ext(md, Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH) {
        match ev {
            Event::Start(Tag::Heading { level, .. }) => {
                heading = Some(match level {
                    HeadingLevel::H1 => 1,
                    HeadingLevel::H2 => 2,
                    HeadingLevel::H3 => 3,
                    HeadingLevel::H4 => 4,
                    HeadingLevel::H5 => 5,
                    HeadingLevel::H6 => 6,
                });
            }
            Event::End(TagEnd::Heading(_)) => {
                flush(&mut blocks, &mut spans, heading, None);
                heading = None;
            }
            Event::Start(Tag::List(start)) => {
                if in_item {
                    flush(&mut blocks, &mut spans, None, Some((lists.len() - 1, item_number)));
                }
                lists.push(start);
            }
            Event::End(TagEnd::List(_)) => {
                lists.pop();
            }
            Event::Start(Tag::Item) => {
                in_item = true;
                item_number = match lists.last_mut() {
                    Some(Some(n)) => {
                        let cur = *n;
                        *n += 1;
                        Some(cur)
                    }
                    _ => None,
                };
            }
            Event::End(TagEnd::Item) => {
                flush(&mut blocks, &mut spans, None, Some((lists.len().saturating_sub(1), item_number)));
                in_item = lists.len() > 1;
            }
            Event::End(TagEnd::Paragraph) => {
                if in_item {
                    spans.push(Span { text: " ".into(), ..Default::default() });
                } else if !in_cell {
                    flush(&mut blocks, &mut spans, None, None);
                }
            }
            Event::Start(Tag::Table(_)) => table = Some(Vec::new()),
            Event::End(TagEnd::Table) => {
                if let Some(t) = table.take()
                    && !t.is_empty()
                {
                    blocks.push(Block::Table(t));
                }
            }
            Event::Start(Tag::TableHead) | Event::Start(Tag::TableRow) => row.clear(),
            Event::End(TagEnd::TableHead) | Event::End(TagEnd::TableRow) => {
                if let Some(t) = table.as_mut() {
                    t.push(std::mem::take(&mut row));
                }
            }
            Event::Start(Tag::TableCell) => {
                in_cell = true;
                cell.clear();
            }
            Event::End(TagEnd::TableCell) => {
                in_cell = false;
                row.push(cell.trim().to_string());
            }
            Event::Start(Tag::Strong) => bold += 1,
            Event::End(TagEnd::Strong) => bold = bold.saturating_sub(1),
            Event::Start(Tag::Emphasis) => italic += 1,
            Event::End(TagEnd::Emphasis) => italic = italic.saturating_sub(1),
            Event::Text(t) | Event::Code(t) | Event::InlineMath(t) | Event::DisplayMath(t) => {
                if in_cell {
                    cell.push_str(&t);
                } else {
                    push_text(&mut spans, &t, bold, italic);
                }
            }
            Event::SoftBreak => {
                if in_cell {
                    cell.push(' ');
                } else {
                    push_text(&mut spans, " ", bold, italic);
                }
            }
            Event::HardBreak => {
                if in_cell {
                    cell.push(' ');
                } else {
                    push_text(&mut spans, "\n", bold, italic);
                }
            }
            Event::Html(h) | Event::InlineHtml(h) => {
                // <br> dentro de celdas; el resto de etiquetas (<u>, <sup>, ...) se ignora.
                if h.to_ascii_lowercase().starts_with("<br") {
                    if in_cell {
                        cell.push(' ');
                    } else {
                        push_text(&mut spans, "\n", bold, italic);
                    }
                }
            }
            _ => {}
        }
    }
    flush(&mut blocks, &mut spans, None, None);
    blocks
}

// ---------------------------------------------------------------- Word

pub fn write_docx(pages: &[String], out: &Path) -> Result<(), String> {
    use docx_rs::*;

    let mut docx = Docx::new();
    for (i, md) in pages.iter().enumerate() {
        if i > 0 {
            docx = docx.add_paragraph(Paragraph::new().add_run(Run::new().add_break(BreakType::Page)));
        }
        for block in parse_markdown(md) {
            match block {
                Block::Heading(level, spans) => {
                    // Tamaño en medios puntos: 16, 14, 13, 12 pt...
                    let size = match level {
                        1 => 32,
                        2 => 28,
                        3 => 26,
                        _ => 24,
                    };
                    let mut p = Paragraph::new();
                    for s in spans {
                        let mut r = Run::new().add_text(s.text).bold().size(size);
                        if s.italic {
                            r = r.italic();
                        }
                        p = p.add_run(r);
                    }
                    docx = docx.add_paragraph(p);
                }
                Block::Paragraph(spans) => docx = docx.add_paragraph(spans_paragraph(spans, None)),
                Block::ListItem(level, number, spans) => {
                    let marker = match number {
                        Some(n) => format!("{n}. "),
                        None => "• ".to_string(),
                    };
                    let indent = 360 * (level as i32 + 1);
                    docx = docx.add_paragraph(
                        spans_paragraph(spans, Some(marker)).indent(Some(indent), Some(SpecialIndentType::Hanging(360)), None, None),
                    );
                }
                Block::Table(rows) => {
                    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
                    let trs = rows
                        .iter()
                        .enumerate()
                        .map(|(ri, r)| {
                            let cells = (0..cols)
                                .map(|ci| {
                                    let text = r.get(ci).cloned().unwrap_or_default();
                                    let mut run = Run::new().add_text(text);
                                    if ri == 0 {
                                        run = run.bold();
                                    }
                                    TableCell::new().add_paragraph(Paragraph::new().add_run(run))
                                })
                                .collect();
                            TableRow::new(cells)
                        })
                        .collect();
                    docx = docx.add_table(Table::new(trs)).add_paragraph(Paragraph::new());
                }
            }
        }
    }
    let file = std::fs::File::create(out).map_err(|e| format!("no se pudo crear {}: {e}", out.display()))?;
    docx.build().pack(file).map_err(|e| format!("no se pudo escribir el Word: {e}"))?;
    Ok(())
}

fn spans_paragraph(spans: Vec<Span>, prefix: Option<String>) -> docx_rs::Paragraph {
    use docx_rs::*;
    let mut p = Paragraph::new();
    if let Some(m) = prefix {
        p = p.add_run(Run::new().add_text(m));
    }
    for s in spans {
        // Los saltos de línea dentro del párrafo se conservan.
        for (i, part) in s.text.split('\n').enumerate() {
            let mut r = Run::new();
            if i > 0 {
                r = r.add_break(BreakType::TextWrapping);
            }
            r = r.add_text(part);
            if s.bold {
                r = r.bold();
            }
            if s.italic {
                r = r.italic();
            }
            p = p.add_run(r);
        }
    }
    p
}

// ---------------------------------------------------------------- Excel

/// Hoja «Documento» con todo el contenido en orden (cada tabla en sus celdas) y una hoja más por
/// cada tabla encontrada. Con `tables`, las hojas de tablas salen de ahí (una tabla partida por
/// un salto de página va entera en una hoja); si no, de las tablas del Markdown.
pub fn write_xlsx(pages: &[String], tables_in: Option<&[crate::tables::Grid]>, out: &Path) -> Result<(), String> {
    use rust_xlsxwriter::{Format, FormatBorder, Workbook};

    let e = |err: rust_xlsxwriter::XlsxError| format!("no se pudo escribir el Excel: {err}");
    let mut wb = Workbook::new();
    let page_fmt = Format::new().set_bold().set_font_color(0x1F4E79).set_font_size(12);
    let heading_fmt = Format::new().set_bold();
    let header_fmt = Format::new().set_bold().set_background_color(0xDDEBF7).set_border(FormatBorder::Thin);
    let cell_fmt = Format::new().set_border(FormatBorder::Thin).set_text_wrap();

    let mut tables: Vec<(usize, Vec<Vec<String>>)> = Vec::new();
    {
        let ws = wb.add_worksheet().set_name("Documento").map_err(e)?;
        ws.set_column_width(0, 60).map_err(e)?;
        let mut r: u32 = 0;
        for (pi, md) in pages.iter().enumerate() {
            if pages.len() > 1 {
                ws.write_string_with_format(r, 0, format!("Página {}", pi + 1), &page_fmt).map_err(e)?;
                r += 1;
            }
            for block in parse_markdown(md) {
                match block {
                    Block::Heading(_, s) => {
                        ws.write_string_with_format(r, 0, plain(&s), &heading_fmt).map_err(e)?;
                        r += 1;
                    }
                    Block::Paragraph(s) => {
                        ws.write_string(r, 0, plain(&s)).map_err(e)?;
                        r += 1;
                    }
                    Block::ListItem(_, n, s) => {
                        let m = n.map(|n| format!("{n}. ")).unwrap_or_else(|| "• ".into());
                        ws.write_string(r, 0, format!("{m}{}", plain(&s))).map_err(e)?;
                        r += 1;
                    }
                    Block::Table(rows) => {
                        write_table(ws, r, &rows, &header_fmt, &cell_fmt).map_err(e)?;
                        r += rows.len() as u32 + 1;
                        tables.push((pi + 1, rows));
                    }
                }
            }
            r += 1;
        }
    }

    if let Some(grids) = tables_in {
        for (i, g) in grids.iter().enumerate() {
            let ws = wb.add_worksheet().set_name(format!("Tabla {}", i + 1)).map_err(e)?;
            crate::tables::write_grid(ws, 0, g).map_err(e)?;
            ws.autofit();
        }
        return wb.save(out).map_err(e);
    }
    for (i, (page, rows)) in tables.iter().enumerate() {
        let name = format!("Tabla {} (pág. {})", i + 1, page);
        let ws = wb.add_worksheet().set_name(name.chars().take(31).collect::<String>()).map_err(e)?;
        write_table(ws, 0, rows, &header_fmt, &cell_fmt).map_err(e)?;
        ws.autofit();
    }

    wb.save(out).map_err(e)
}

fn write_table(
    ws: &mut rust_xlsxwriter::Worksheet,
    top: u32,
    rows: &[Vec<String>],
    header: &rust_xlsxwriter::Format,
    cell: &rust_xlsxwriter::Format,
) -> Result<(), rust_xlsxwriter::XlsxError> {
    for (ri, row) in rows.iter().enumerate() {
        for (ci, text) in row.iter().enumerate() {
            let (r, c) = (top + ri as u32, ci as u16);
            if ri == 0 {
                ws.write_string_with_format(r, c, text, header)?;
            } else if let Some(n) = parse_number(text) {
                ws.write_number_with_format(r, c, n, cell)?;
            } else {
                ws.write_string_with_format(r, c, text, cell)?;
            }
        }
    }
    Ok(())
}

/// Números sin ambigüedad: enteros (sin separador de miles) y decimales con coma o punto seguido
/// de una o dos cifras. «1.234» se queda como texto (¿mil doscientos o uno con dos?).
pub fn parse_number(s: &str) -> Option<f64> {
    let t = s.trim();
    let (neg, body) = match t.strip_prefix('-') {
        Some(b) => (true, b),
        None => (false, t),
    };
    if body.is_empty() || body.len() > 15 {
        return None;
    }
    let (int, frac) = match body.find([',', '.']) {
        Some(i) => (&body[..i], Some(&body[i + 1..])),
        None => (body, None),
    };
    if int.is_empty() || !int.bytes().all(|b| b.is_ascii_digit()) || (int.len() > 1 && int.starts_with('0')) {
        return None;
    }
    let value: f64 = match frac {
        None => int.parse().ok()?,
        Some(f) if (1..=2).contains(&f.len()) && f.bytes().all(|b| b.is_ascii_digit()) => {
            format!("{int}.{f}").parse().ok()?
        }
        _ => return None,
    };
    Some(if neg { -value } else { value })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_from_markdown() {
        let md = "# Título\n\nHola **mundo**.\n\n- uno\n- dos\n\n| A | B |\n|---|---|\n| 1 | 2,5 |\n";
        let b = parse_markdown(md);
        assert!(matches!(&b[0], Block::Heading(1, s) if plain(s) == "Título"));
        assert!(matches!(&b[1], Block::Paragraph(s) if plain(s) == "Hola mundo." && s[1].bold));
        assert!(matches!(&b[2], Block::ListItem(0, None, s) if plain(s) == "uno"));
        assert_eq!(b[4], Block::Table(vec![vec!["A".into(), "B".into()], vec!["1".into(), "2,5".into()]]));
    }

    #[test]
    fn numbers() {
        assert_eq!(parse_number("42"), Some(42.0));
        assert_eq!(parse_number("-3,50"), Some(-3.5));
        assert_eq!(parse_number("1.234"), None);
        assert_eq!(parse_number("007"), None);
        assert_eq!(parse_number("abc"), None);
    }

    #[test]
    fn writes_files() {
        let dir = std::env::temp_dir().join(format!("liteocr-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pages = vec!["# Hola\n\n| A | B |\n|---|---|\n| 1 | x |\n".to_string(), "Fin.".to_string()];
        write_docx(&pages, &dir.join("a.docx")).unwrap();
        write_xlsx(&pages, None, &dir.join("a.xlsx")).unwrap();
        assert!(std::fs::metadata(dir.join("a.docx")).unwrap().len() > 1000);
        assert!(std::fs::metadata(dir.join("a.xlsx")).unwrap().len() > 1000);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
