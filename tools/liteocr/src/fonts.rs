//! Métricas de fuente (Helvetica/Arial y Times) y nombres de fuente de PDF → nombres de Word.

/// Anchos de Helvetica (= Arial) en 1/1000 em para ASCII 32..=126.
pub const HELVETICA: [u16; 95] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, // sp .. /
    556, 556, 556, 556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556, // 0 .. ?
    1015, 667, 667, 722, 722, 667, 611, 778, 722, 278, 500, 667, 556, 833, 722, 778, // @ .. O
    667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 278, 278, 278, 469, 556, // P .. _
    333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500, 222, 833, 556, 556, // ` .. o
    556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584, // p .. ~
];

/// Anchos de Times-Roman (= Times New Roman) en 1/1000 em para ASCII 32..=126.
pub const TIMES: [u16; 95] = [
    250, 333, 408, 500, 500, 833, 778, 180, 333, 333, 500, 564, 250, 333, 250, 278, // sp .. /
    500, 500, 500, 500, 500, 500, 500, 500, 500, 500, 278, 278, 564, 564, 564, 444, // 0 .. ?
    921, 722, 667, 667, 722, 611, 556, 722, 722, 333, 389, 722, 611, 889, 722, 722, // @ .. O
    556, 722, 667, 556, 611, 722, 722, 944, 722, 722, 611, 333, 278, 333, 469, 500, // P .. _
    333, 444, 500, 444, 500, 444, 333, 500, 500, 278, 278, 500, 278, 778, 500, 500, // ` .. o
    500, 500, 333, 389, 278, 500, 500, 722, 500, 500, 444, 480, 200, 480, 541, // p .. ~
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Sans,
    Serif,
}

impl Family {
    pub fn word_name(self) -> &'static str {
        match self {
            Family::Sans => "Arial",
            Family::Serif => "Times New Roman",
        }
    }
}

/// Letra base de un carácter acentuado, para buscar su ancho.
pub fn base_char(c: char) -> char {
    match c {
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
        '–' | '—' => '-',
        '€' => 'C',
        other => other,
    }
}

/// Ancho del texto en em (tamaño 1) con la familia dada; la negrita es ~7 % más ancha.
pub fn text_width_em(s: &str, family: Family, bold: bool) -> f32 {
    let table = match family {
        Family::Sans => &HELVETICA,
        Family::Serif => &TIMES,
    };
    let w: f32 = s
        .chars()
        .map(|c| {
            let b = base_char(c) as u32;
            if (32..=126).contains(&b) {
                table[(b - 32) as usize] as f32 / 1000.0
            } else {
                0.5
            }
        })
        .sum();
    if bold { w * 1.07 } else { w }
}

/// Tamaño de letra (pt) con el que `s` ocupa `width` puntos.
pub fn size_from_width(s: &str, width: f32, family: Family, bold: bool) -> Option<f32> {
    let em = text_width_em(s.trim(), family, bold);
    (em > 1.5 && width > 1.0).then(|| width / em)
}

/// Redondea a medio punto.
pub fn round_size(s: f32) -> f32 {
    (s * 2.0).round() / 2.0
}

/// Estilo de una fuente de PDF: nombre de familia para Word, negrita y cursiva.
pub struct PdfFont {
    pub family: String,
    pub bold: bool,
    pub italic: bool,
}

/// `ABCDEF+LiberationSerif-BoldItalic` → `Times New Roman`, negrita, cursiva.
pub fn parse_pdf_font(name: &str, flags: Option<i32>) -> PdfFont {
    let name = name.split_once('+').map(|(_, n)| n).unwrap_or(name);
    let lower = name.to_ascii_lowercase();
    let bold = ["bold", "black", "heavy", "semibold", "demi"].iter().any(|k| lower.contains(k));
    let italic = lower.contains("italic") || lower.contains("oblique") || flags.is_some_and(|f| f & 64 != 0);
    let base = name.split(['-', ',']).next().unwrap_or(name);
    let base = base
        .trim_end_matches("PSMT")
        .trim_end_matches("PS")
        .trim_end_matches("MT");
    let key = base.to_ascii_lowercase().replace([' ', '_'], "");
    let family = match key.as_str() {
        k if k.starts_with("times") || k == "liberationserif" || k == "tinos" || k == "nimbusromno9l" || k.starts_with("nimbusroman") => "Times New Roman".to_string(),
        k if k.starts_with("arial") || k.starts_with("helvetica") || k == "liberationsans" || k == "arimo" || k.starts_with("nimbussans") => "Arial".to_string(),
        k if k.starts_with("courier") || k == "liberationmono" || k == "cousine" || k.starts_with("nimbusmono") => "Courier New".to_string(),
        k if k.starts_with("symbol") => "Symbol".to_string(),
        _ => split_camel(base),
    };
    PdfFont { family, bold, italic }
}

/// `BookAntiqua` → `Book Antiqua`.
fn split_camel(s: &str) -> String {
    let mut out = String::new();
    let chars: Vec<char> = s.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if i > 0 && c.is_uppercase() && chars[i - 1].is_lowercase() {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

/// Familia (serif/sans) aproximada de una fuente de Word, para las métricas.
pub fn family_of(word_font: &str) -> Family {
    let l = word_font.to_ascii_lowercase();
    if ["times", "serif", "georgia", "garamond", "cambria", "book", "palatino", "century", "bodoni", "minion", "roman"]
        .iter()
        .any(|k| l.contains(k))
        && !l.contains("sans")
    {
        Family::Serif
    } else {
        Family::Sans
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pdf_font_names() {
        let f = parse_pdf_font("ABCDEF+LiberationSerif-BoldItalic", None);
        assert_eq!(f.family, "Times New Roman");
        assert!(f.bold && f.italic);
        assert_eq!(parse_pdf_font("ArialMT", None).family, "Arial");
        assert_eq!(parse_pdf_font("BookAntiqua-Bold", None).family, "Book Antiqua");
    }

    #[test]
    fn size_from_width_matches_times() {
        // Medido en el PDF de prueba: Liberation Serif 11 pt, línea sin justificar.
        let s = "Se proponen las siguientes medidas:";
        let size = size_from_width(s, 159.335, Family::Serif, false).unwrap();
        assert!((size - 11.0).abs() < 0.3, "{size}");
    }
}
