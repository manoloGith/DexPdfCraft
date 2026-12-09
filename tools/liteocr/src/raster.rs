//! Análisis de la imagen de cada página: color y grosor del texto escaneado, altura de las
//! minúsculas, líneas de tablas, fondos de celdas y zonas con tinta que no son texto
//! (logotipos, sellos, firmas, fotos), que se recortan como imágenes.

use image::RgbImage;

/// Caja en puntos, origen arriba a la izquierda.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bx {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Bx {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Bx { x, y, w, h }
    }
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn union(&self, o: &Bx) -> Bx {
        let x = self.x.min(o.x);
        let y = self.y.min(o.y);
        Bx::new(x, y, self.right().max(o.right()) - x, self.bottom().max(o.bottom()) - y)
    }
    pub fn inflate(&self, d: f32) -> Bx {
        Bx::new(self.x - d, self.y - d, self.w + 2.0 * d, self.h + 2.0 * d)
    }
    pub fn intersection_area(&self, o: &Bx) -> f32 {
        let w = self.right().min(o.right()) - self.x.max(o.x);
        let h = self.bottom().min(o.bottom()) - self.y.max(o.y);
        if w > 0.0 && h > 0.0 { w * h } else { 0.0 }
    }
    pub fn area(&self) -> f32 {
        self.w.max(0.0) * self.h.max(0.0)
    }
}

pub struct Raster {
    pub img: RgbImage,
    /// píxeles por punto
    pub scale: f32,
    /// luminancia del papel
    bg: f32,
}

fn lum(p: &image::Rgb<u8>) -> f32 {
    0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32
}

fn sat(p: &image::Rgb<u8>) -> f32 {
    let mx = p[0].max(p[1]).max(p[2]) as f32;
    let mn = p[0].min(p[1]).min(p[2]) as f32;
    mx - mn
}

impl Raster {
    pub fn new(img: RgbImage, page_width_pt: f32) -> Self {
        let scale = img.width() as f32 / page_width_pt.max(1.0);
        // Papel: percentil 90 de la luminancia de una muestra.
        let mut sample: Vec<f32> = img.pixels().step_by(97).map(lum).collect();
        sample.sort_by(|a, b| a.total_cmp(b));
        let bg = sample.get(sample.len() * 9 / 10).copied().unwrap_or(255.0).max(120.0);
        Raster { img, scale, bg }
    }

    fn is_ink(&self, p: &image::Rgb<u8>) -> bool {
        let l = lum(p);
        l < self.bg * 0.62 || (sat(p) > 70.0 && l < self.bg * 0.93)
    }

    /// Rectángulo en píxeles, recortado a la imagen.
    fn px(&self, b: &Bx) -> Option<(u32, u32, u32, u32)> {
        let (w, h) = (self.img.width() as f32, self.img.height() as f32);
        let x0 = (b.x * self.scale).floor().clamp(0.0, w);
        let y0 = (b.y * self.scale).floor().clamp(0.0, h);
        let x1 = (b.right() * self.scale).ceil().clamp(0.0, w);
        let y1 = (b.bottom() * self.scale).ceil().clamp(0.0, h);
        (x1 - x0 >= 1.0 && y1 - y0 >= 1.0).then_some((x0 as u32, y0 as u32, x1 as u32, y1 as u32))
    }

    pub fn crop(&self, b: &Bx) -> Option<RgbImage> {
        let (x0, y0, x1, y1) = self.px(b)?;
        Some(image::imageops::crop_imm(&self.img, x0, y0, x1 - x0, y1 - y0).to_image())
    }


    /// Grosor medio del trazo en puntos: tinta / longitud de los bordes de tinta (horizontal).
    /// Separa negrita de normal mejor que la densidad, que depende del espacio entre palabras.
    pub fn stroke_width(&self, b: &Bx) -> Option<f32> {
        let (x0, y0, x1, y1) = self.px(b)?;
        let mut ink = 0u32;
        let mut runs = 0u32;
        for y in y0..y1 {
            let mut prev = false;
            for x in x0..x1 {
                let i = self.is_ink(self.img.get_pixel(x, y));
                if i {
                    ink += 1;
                    if !prev {
                        runs += 1;
                    }
                }
                prev = i;
            }
        }
        (runs > 20).then(|| ink as f32 / runs as f32 / self.scale)
    }

    /// Color del texto si no es negro o gris oscuro.
    pub fn text_color(&self, b: &Bx) -> Option<[u8; 3]> {
        let (x0, y0, x1, y1) = self.px(b)?;
        let mut ink: Vec<[u8; 3]> = Vec::new();
        for y in y0..y1 {
            for x in x0..x1 {
                let p = self.img.get_pixel(x, y);
                if self.is_ink(p) {
                    ink.push([p[0], p[1], p[2]]);
                }
            }
        }
        if ink.len() < 20 {
            return None;
        }
        // Solo el cuarto más oscuro: el desenfoque y el antialias aclaran los bordes del trazo.
        ink.sort_by(|a, b| lum(&image::Rgb(*a)).total_cmp(&lum(&image::Rgb(*b))));
        let core = &ink[..ink.len().div_ceil(4)];
        let n = core.len() as u32;
        let avg = |k: usize| (core.iter().map(|p| p[k] as u32).sum::<u32>() / n) as u8;
        let c = image::Rgb([avg(0), avg(1), avg(2)]);
        // Un gris oscuro de hasta ~90 sigue siendo "negro".
        if sat(&c) > 45.0 || lum(&c) > 95.0 { Some([c[0], c[1], c[2]]) } else { None }
    }

    /// Fondo de una zona (celda) si no es blanco.
    pub fn background(&self, b: &Bx) -> Option<[u8; 3]> {
        let (x0, y0, x1, y1) = self.px(b)?;
        let mut px: Vec<[u8; 3]> = Vec::new();
        let step = ((x1 - x0) * (y1 - y0) / 4000).max(1) as usize;
        for (i, (x, y)) in (y0..y1).flat_map(|y| (x0..x1).map(move |x| (x, y))).enumerate() {
            if i % step == 0 {
                let p = self.img.get_pixel(x, y);
                if !self.is_ink(p) {
                    px.push([p[0], p[1], p[2]]);
                }
            }
        }
        if px.len() < 10 {
            return None;
        }
        let med = |k: usize| {
            let mut v: Vec<u8> = px.iter().map(|p| p[k]).collect();
            v.sort_unstable();
            v[v.len() / 2]
        };
        let c = image::Rgb([med(0), med(1), med(2)]);
        let l = lum(&c);
        (l < self.bg - 22.0 || (sat(&c) > 25.0 && l < self.bg - 8.0)).then_some([c[0], c[1], c[2]])
    }

    /// Altura de las minúsculas (pt) en una línea de texto: la franja horizontal más densa.
    /// Remates: tinta en las filas de la línea base y de la línea media frente a la del
    /// centro de la banda de minúsculas. Con remates (Times) es claramente mayor.
    pub fn serif_score(&self, b: &Bx) -> Option<f32> {
        let chunk = (b.h * 3.0).max(12.0);
        let n = ((b.w / chunk).floor() as usize).max(1);
        let mut v: Vec<f32> = (0..n)
            .filter_map(|k| {
                let w = b.w / n as f32;
                let (rows, top, bot, _) = self.band(&Bx::new(b.x + k as f32 * w, b.y, w, b.h))?;
                let h = bot + 1 - top;
                if h < 6 {
                    return None;
                }
                let mean = |a: usize, e: usize| rows[a..e].iter().sum::<f32>() / (e - a).max(1) as f32;
                let edge = h.div_ceil(6);
                let ends = (mean(top, top + edge) + mean(bot + 1 - edge, bot + 1)) / 2.0;
                let mid = mean(top + h * 3 / 10, top + h * 7 / 10);
                (mid > 0.0).then(|| ends / mid)
            })
            .collect();
        if v.is_empty() {
            return None;
        }
        v.sort_by(|a, b| a.total_cmp(b));
        Some(v[v.len() / 2])
    }

    /// Perfil de tinta por fila y banda de minúsculas: (perfil, fila superior, fila inferior, altura en pt).
    fn band(&self, b: &Bx) -> Option<(Vec<f32>, usize, usize, f32)> {
        let (x0, y0, x1, y1) = self.px(b)?;
        // Perfil de tinta por fila, ponderado por lo oscuro del píxel (con desenfoque, el
        // borde de la banda cae donde el perfil pasa por la mitad de la meseta).
        let rows: Vec<f32> = (y0..y1)
            .map(|y| {
                (x0..x1)
                    .map(|x| {
                        let l = lum(self.img.get_pixel(x, y));
                        ((self.bg - l) / self.bg.max(1.0)).clamp(0.0, 1.0)
                    })
                    .sum::<f32>()
            })
            .collect();
        let max = rows.iter().copied().fold(0.0, f32::max);
        if max < 3.0 {
            return None;
        }
        let thr = max * 0.42;
        let (mut best, mut cur) = ((0usize, 0usize), None::<usize>);
        for (i, r) in rows.iter().enumerate() {
            if *r >= thr {
                let s = *cur.get_or_insert(i);
                if i + 1 - s > best.1 - best.0 {
                    best = (s, i + 1);
                }
            } else {
                cur = None;
            }
        }
        let (s, e) = best;
        if e - s < 3 {
            return None;
        }
        let mut plateau: Vec<f32> = rows[s..e].to_vec();
        plateau.sort_by(|a, b| a.total_cmp(b));
        let half = plateau[plateau.len() / 2] * 0.5;
        // Bordes con interpolación lineal donde el perfil cruza `half`.
        let edge = |inside: usize, outside: Option<usize>| -> f32 {
            match outside {
                Some(o) => {
                    let (a, b) = (rows[inside], rows[o]);
                    if a > b && a >= half && b <= half { (half - b) / (a - b) } else { 0.5 }
                }
                None => 0.5,
            }
        };
        let mut top = s;
        while top > 0 && rows[top - 1] > half {
            top -= 1;
        }
        let mut bot = e - 1;
        while bot + 1 < rows.len() && rows[bot + 1] > half {
            bot += 1;
        }
        let h = (bot + 1 - top) as f32 - 1.0 + edge(top, top.checked_sub(1)) + edge(bot, (bot + 1 < rows.len()).then_some(bot + 1));
        Some((rows, top, bot, h / self.scale))
    }

    /// Líneas horizontales y verticales dentro de una zona (bordes de tabla), en pt.
    pub fn rules(&self, b: &Bx) -> (Vec<f32>, Vec<f32>) {
        let Some((x0, y0, x1, y1)) = self.px(b) else { return (Vec::new(), Vec::new()) };
        let h = self.line_hits(x1 - x0, y1 - y0, |a, c| self.is_ink(self.img.get_pixel(x0 + a, y0 + c)));
        let v = self.line_hits(y1 - y0, x1 - x0, |a, c| self.is_ink(self.img.get_pixel(x0 + c, y0 + a)));
        (
            h.into_iter().map(|c| (c + y0 as f32) / self.scale).collect(),
            v.into_iter().map(|c| (c + x0 as f32) / self.scale).collect(),
        )
    }

    /// Líneas rectas a lo largo del eje `a` (longitud `len`), posición en el eje `c` (en píxeles).
    /// Se busca por tramos cortos para tolerar la inclinación de un escaneo: una línea es una
    /// cadena de tramos casi llenos de tinta cuya posición cambia poco de un tramo al siguiente.
    fn line_hits(&self, len: u32, cross: u32, ink: impl Fn(u32, u32) -> bool) -> Vec<f32> {
        if len < 4 || cross == 0 {
            return Vec::new();
        }
        let seg = ((40.0 * self.scale) as u32).clamp(8, len);
        let nseg = len.div_ceil(seg);
        // Posiciones con tinta en ≥ 70 % de cada tramo.
        let hits: Vec<Vec<u32>> = (0..nseg)
            .map(|k| {
                let (a0, a1) = (k * seg, ((k + 1) * seg).min(len));
                (0..cross)
                    .filter(|&c| (a0..a1).filter(|&a| ink(a, c)).count() as f32 >= (a1 - a0) as f32 * 0.7)
                    .collect()
            })
            .collect();
        let drift = ((seg as f32 * 0.03).ceil() as u32).max(2);
        let mut lines: Vec<f32> = Vec::new();
        let mut used: Vec<Vec<bool>> = hits.iter().map(|v| vec![false; v.len()]).collect();
        for start in 0..nseg as usize {
            for si in 0..hits[start].len() {
                if used[start][si] {
                    continue;
                }
                let mut pos = hits[start][si];
                let (mut sum, mut cnt) = (pos as f32, 1u32);
                used[start][si] = true;
                for k in start + 1..nseg as usize {
                    // Todas las filas contiguas del tramo siguiente (una línea gruesa ocupa varias).
                    let near: Vec<usize> = (0..hits[k].len()).filter(|&j| hits[k][j].abs_diff(pos) <= drift).collect();
                    if near.is_empty() {
                        break;
                    }
                    let mid = near.iter().map(|&j| hits[k][j]).sum::<u32>() / near.len() as u32;
                    for &j in &near {
                        used[k][j] = true;
                    }
                    pos = mid;
                    sum += mid as f32;
                    cnt += 1;
                }
                // Filas contiguas del mismo tramo inicial: misma línea.
                for sj in si + 1..hits[start].len() {
                    if hits[start][sj].abs_diff(hits[start][si]) <= 2 {
                        used[start][sj] = true;
                    }
                }
                if cnt as f32 >= nseg as f32 * 0.7 {
                    let c = sum / cnt as f32;
                    if lines.last().is_none_or(|l| (c - l).abs() > 2.0) {
                        lines.push(c);
                    }
                }
            }
        }
        lines.sort_by(|a, b| a.total_cmp(b));
        lines.dedup_by(|a, b| (*a - *b).abs() <= 2.0);
        lines
    }

    /// Zonas con tinta fuera de `exclude` (texto y tablas): logotipos, sellos, firmas, fotos.
    pub fn graphics(&self, exclude: &[Bx], page_w: f32, page_h: f32) -> Vec<Bx> {
        const CELL: f32 = 2.0; // pt
        let gw = (page_w / CELL).ceil() as usize;
        let gh = (page_h / CELL).ceil() as usize;
        let mut grid = vec![false; gw * gh];
        let cell_px = (CELL * self.scale).max(1.0);
        for gy in 0..gh {
            for gx in 0..gw {
                let b = Bx::new(gx as f32 * CELL, gy as f32 * CELL, CELL, CELL);
                let center = (b.x + 1.0, b.y + 1.0);
                if exclude.iter().any(|e| center.0 >= e.x && center.0 <= e.right() && center.1 >= e.y && center.1 <= e.bottom()) {
                    continue;
                }
                let x0 = (b.x * self.scale) as u32;
                let y0 = (b.y * self.scale) as u32;
                let n = cell_px as u32;
                let mut ink = 0;
                let mut tot = 0;
                for y in y0..(y0 + n).min(self.img.height()) {
                    for x in x0..(x0 + n).min(self.img.width()) {
                        tot += 1;
                        if self.is_ink(self.img.get_pixel(x, y)) {
                            ink += 1;
                        }
                    }
                }
                grid[gy * gw + gx] = tot > 0 && ink * 12 >= tot;
            }
        }
        // Componentes conexos, uniendo huecos de hasta 3 celdas (6 pt).
        const GAP: isize = 3;
        let mut seen = vec![false; grid.len()];
        let mut boxes: Vec<Bx> = Vec::new();
        for start in 0..grid.len() {
            if !grid[start] || seen[start] {
                continue;
            }
            let (mut minx, mut miny, mut maxx, mut maxy) = (usize::MAX, usize::MAX, 0, 0);
            let mut cells = 0usize;
            let mut stack = vec![start];
            seen[start] = true;
            while let Some(i) = stack.pop() {
                let (x, y) = (i % gw, i / gw);
                cells += 1;
                minx = minx.min(x);
                maxx = maxx.max(x);
                miny = miny.min(y);
                maxy = maxy.max(y);
                for dy in -GAP..=GAP {
                    for dx in -GAP..=GAP {
                        let (nx, ny) = (x as isize + dx, y as isize + dy);
                        if nx < 0 || ny < 0 || nx >= gw as isize || ny >= gh as isize {
                            continue;
                        }
                        let j = ny as usize * gw + nx as usize;
                        if grid[j] && !seen[j] {
                            seen[j] = true;
                            stack.push(j);
                        }
                    }
                }
            }
            let b = Bx::new(
                minx as f32 * CELL,
                miny as f32 * CELL,
                (maxx - minx + 1) as f32 * CELL,
                (maxy - miny + 1) as f32 * CELL,
            );
            // Fuera: líneas finas (subrayados, filetes), motas y el marco de la página.
            if b.w < 14.0 || b.h < 14.0 || cells < 20 {
                continue;
            }
            if b.w > page_w * 0.9 && b.h > page_h * 0.9 {
                continue;
            }
            boxes.push(b);
        }
        // Une las cajas que se solapan.
        let mut merged = true;
        while merged {
            merged = false;
            'outer: for i in 0..boxes.len() {
                for j in i + 1..boxes.len() {
                    if boxes[i].inflate(2.0).intersection_area(&boxes[j]) > 0.0 {
                        let u = boxes[i].union(&boxes[j]);
                        boxes[i] = u;
                        boxes.remove(j);
                        merged = true;
                        break 'outer;
                    }
                }
            }
        }
        boxes.into_iter().map(|b| b.inflate(1.0)).collect()
    }
}
