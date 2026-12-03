//! Blank pages: the backs of one-sided letters a duplex scan brings in.
//!
//! A page is looked at in grey at 150 dpi (enough to keep a 10-point
//! letter's strokes dark), without its margins (where hole punches, staples
//! and the feeder's shadows are), as a grid of cells about 4 mm across. A
//! cell holds ink when a share of its pixels are much darker than the
//! paper. Before counting, what a scanner draws on an empty sheet is taken
//! out: specks of dust and noise, and long thin lines at any slant (a
//! streak from dirty glass, the paper's edge and its shadow), since writing
//! is short strokes, and a streak broken into dashes that line up over
//! 40 mm, as one fading in and out across the sheet does; writing that
//! touches such a line still counts. A page is blank when no more
//! than [`MAX_INKED_CELLS`] cells hold ink, which a single word ("Anlage",
//! a page number) already exceeds. Show-through from the other side is
//! light grey and stays under the darkness threshold.

use image::{DynamicImage, GrayImage, imageops::FilterType};

/// The resolution pages are judged at.
const LOOK_DPI: f64 = 150.0;
/// The cell size at that resolution, in pixels (about 4 mm).
const CELL: u32 = 24;
/// Pixels in a cell that must be dark for it to hold ink (2% of it).
const DARK_PIXELS_PER_CELL: usize = 12;
/// Cells with ink a blank page may still have (dust, a crease).
pub const MAX_INKED_CELLS: usize = 2;
/// Margins left out, as a share of each side.
const MARGIN_X: f64 = 0.07;
const MARGIN_Y: f64 = 0.05;
/// A row or column darker than this share of the way across is an edge.
const EDGE_SHARE: f64 = 0.6;
/// A dark part at least this long (10 mm at 150 dpi) ...
const LINE_LENGTH: f64 = 59.0;
/// ... with nearly all its pixels ([`LINE_SHARE`]) this close to its main
/// axis (a band about 1.4 mm wide) holds a line, not writing.
const LINE_HALF_WIDTH: f64 = 4.0;
const LINE_SHARE: f64 = 0.8;
/// Dark parts smaller than this are specks of dust or the sensor's noise.
const MIN_STROKE_PIXELS: usize = 6;
/// A dash, a piece of a line too short to be one alone, is at most this
/// thick (about 0.7 mm) and at least twice as long as it is thick.
const DASH_THICKNESS: f64 = 4.0;
/// Dashes in a row along one straight line over this length (40 mm) ...
const BROKEN_LINE_SPAN: f64 = 236.0;
/// ... at least this many of them, covering at least this share of it,
/// are a broken line: a scanner's streak that fades in and out along the
/// sheet (the streaks measured had 12 and 23 dashes covering a quarter and
/// a third of them). A column of a few digits is too few, too far apart.
const BROKEN_LINE_DASHES: usize = 4;
const BROKEN_LINE_COVER: f64 = 0.15;
/// Dashes of one line lie this close to it (pixels) and this close to its
/// slant (degrees).
const DASH_OFF_LINE: f64 = 4.0;
const DASH_SLANT: f64 = 10.0;

/// What the detector saw on a page, in numbers only, so a page judged
/// wrong can be understood from the app's log without its picture.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Judgement {
    /// Cells holding ink once lines and specks are out.
    pub inked_cells: usize,
    /// The paper's grey, and darker than which is ink.
    pub paper: u8,
    pub threshold: u8,
    /// Dark pixels inside the margins, before anything is taken out.
    pub dark_pixels: usize,
    /// Specks, lines, and broken lines taken out.
    pub specks: usize,
    pub lines: usize,
    pub broken_lines: usize,
}

impl Judgement {
    pub fn blank(&self) -> bool {
        self.inked_cells <= MAX_INKED_CELLS
    }
}

/// Whether a page scanned at `resolution` is blank.
pub fn is_blank(image: &DynamicImage, resolution: u32) -> bool {
    judge(image, resolution).blank()
}

/// How many cells of the page hold ink.
pub fn inked_cells(image: &DynamicImage, resolution: u32) -> usize {
    judge(image, resolution).inked_cells
}

/// Looks at a page scanned at `resolution`.
pub fn judge(image: &DynamicImage, resolution: u32) -> Judgement {
    let gray = small_gray(image, resolution);
    let (w, h) = gray.dimensions();
    let mut judgement = Judgement::default();
    if w < CELL * 2 || h < CELL * 2 {
        return judgement;
    }
    let (x0, x1) = (
        (f64::from(w) * MARGIN_X) as u32,
        w - (f64::from(w) * MARGIN_X) as u32,
    );
    let (y0, y1) = (
        (f64::from(h) * MARGIN_Y) as u32,
        h - (f64::from(h) * MARGIN_Y) as u32,
    );
    let (paper, threshold) = dark_threshold(&gray, x0, x1, y0, y1);
    (judgement.paper, judgement.threshold) = (paper, threshold);
    let dark = |x: u32, y: u32| gray.get_pixel(x, y)[0] < threshold;
    // Rows and columns dark nearly all the way across are the paper's edge
    // or the scanner's background past it, never writing, whose letters
    // always leave gaps.
    let rule = |count: usize, span: u32| count as f64 > f64::from(span) * EDGE_SHARE;
    let rows: Vec<bool> = (0..h)
        .map(|y| rule((x0..x1).filter(|&x| dark(x, y)).count(), x1 - x0))
        .collect();
    let cols: Vec<bool> = (0..w)
        .map(|x| rule((y0..y1).filter(|&y| dark(x, y)).count(), y1 - y0))
        .collect();
    let (bw, bh) = (x1 - x0, y1 - y0);
    let mut ink = vec![false; (bw * bh) as usize];
    for y in y0..y1 {
        for x in x0..x1 {
            let is_dark = dark(x, y);
            judgement.dark_pixels += usize::from(is_dark);
            ink[((y - y0) * bw + (x - x0)) as usize] =
                !rows[y as usize] && !cols[x as usize] && is_dark;
        }
    }
    drop_lines_and_specks(&mut ink, bw, bh, &mut judgement);
    let mut inked = 0;
    let mut y = 0;
    while y < bh {
        let mut x = 0;
        while x < bw {
            let mut dark_pixels = 0;
            for cy in y..(y + CELL).min(bh) {
                for cx in x..(x + CELL).min(bw) {
                    dark_pixels += usize::from(ink[(cy * bw + cx) as usize]);
                }
            }
            if dark_pixels >= DARK_PIXELS_PER_CELL {
                inked += 1;
            }
            x += CELL;
        }
        y += CELL;
    }
    judgement.inked_cells = inked;
    judgement
}

/// A dark part's shape: where it is, its main axis, and how long and thick
/// it is along that axis.
struct Shape {
    mx: f64,
    my: f64,
    /// The main axis's direction, in radians.
    angle: f64,
    length: f64,
    thickness: f64,
}

fn shape(part: &[usize], w: u32) -> Shape {
    let n = part.len() as f64;
    let (mut sx, mut sy, mut sxx, mut syy, mut sxy) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for &i in part {
        let (x, y) = point(i, w);
        (sx, sy) = (sx + x, sy + y);
        (sxx, syy, sxy) = (sxx + x * x, syy + y * y, sxy + x * y);
    }
    let (mx, my) = (sx / n, sy / n);
    let (a, c, b) = (sxx / n - mx * mx, syy / n - my * my, sxy / n - mx * my);
    let spread = (((a - c) / 2.0).powi(2) + b * b).sqrt();
    // A segment of length L spreads L / sqrt(12) along it.
    Shape {
        mx,
        my,
        angle: 0.5 * (2.0 * b).atan2(a - c),
        length: (12.0 * ((a + c) / 2.0 + spread)).sqrt(),
        thickness: (12.0 * ((a + c) / 2.0 - spread).max(0.0)).sqrt(),
    }
}

fn point(i: usize, w: u32) -> (f64, f64) {
    (f64::from(i as u32 % w), f64::from(i as u32 / w))
}

/// The pixels of a part (indices in a mask `w` wide) that make a straight
/// line through it, at any slant: those within [`LINE_HALF_WIDTH`] of its
/// main axis, when the axis is long and they are nearly all of the part.
/// Strokes of writing that touch the line are left out of it, so they still
/// count; a signature, however long, spreads across and has no line.
fn line_pixels(part: &[usize], w: u32, s: &Shape) -> Option<Vec<usize>> {
    if s.length < LINE_LENGTH {
        return None;
    }
    let (dx, dy) = (s.angle.cos(), s.angle.sin());
    let line: Vec<usize> = part
        .iter()
        .copied()
        .filter(|&i| {
            let (x, y) = point(i, w);
            ((x - s.mx) * dy - (y - s.my) * dx).abs() <= LINE_HALF_WIDTH
        })
        .collect();
    (line.len() as f64 >= part.len() as f64 * LINE_SHARE).then_some(line)
}

/// A short thin piece that may belong to a broken line.
struct Dash {
    pixels: Vec<usize>,
    shape: Shape,
}

/// Takes out the dashes that lie in a row along one straight line, over
/// [`BROKEN_LINE_SPAN`]: a scanner's streak that fades in and out breaks
/// into pieces each too short to be a line alone. Each dash votes for the
/// lines through it near its own slant (a Hough transform); every line with
/// enough votes is then checked once, most votes first, against the dashes
/// still there: close to it and to its slant, enough of them, spread far
/// enough and covering enough of that spread. Returns how many lines went.
/// Writing has few dashes, and they don't line up over 40 mm: the bars of
/// a word's letters span a few millimetres.
fn drop_broken_lines(ink: &mut [bool], dashes: Vec<Dash>, w: u32, h: u32) -> usize {
    use std::f64::consts::{FRAC_PI_2, PI};
    const STEPS: usize = 360; // half a degree each
    const ROW: f64 = 2.0; // pixels a bin of distance spans
    if dashes.len() < BROKEN_LINE_DASHES {
        return 0;
    }
    let step = PI / STEPS as f64;
    let reach = f64::from(w).hypot(f64::from(h));
    let bins = (2.0 * reach / ROW).ceil() as usize + 1;
    let slant = DASH_SLANT.to_radians();
    let around = (slant / step).round() as i64;
    // One vote per dash and line, so a long piece alone never outweighs
    // many in a row.
    let mut votes = vec![0u16; STEPS * bins];
    // Each dash votes for every line it would count as on: within
    // DASH_OFF_LINE of it, not only the nearest bin, so dashes along a
    // slant whose distances fall in neighbouring bins still add up.
    let off = (DASH_OFF_LINE / ROW).ceil() as i64;
    let mut voted = Vec::new();
    for dash in &dashes {
        // The line's normal is the dash's direction turned a quarter.
        let at = ((dash.shape.angle + FRAC_PI_2).rem_euclid(PI) / step).round() as i64;
        voted.clear();
        for k in at - around..=at + around {
            let t = k.rem_euclid(STEPS as i64) as usize;
            let theta = t as f64 * step;
            let rho = dash.shape.mx * theta.cos() + dash.shape.my * theta.sin();
            let r = ((rho + reach) / ROW).round() as i64;
            for r in r - off..=r + off {
                if (0..bins as i64).contains(&r) {
                    voted.push(t * bins + r as usize);
                }
            }
        }
        voted.sort_unstable();
        voted.dedup();
        for &bin in &voted {
            votes[bin] = votes[bin].saturating_add(1);
        }
    }
    let mut candidates: Vec<(u16, usize)> = votes
        .iter()
        .enumerate()
        .filter(|(_, v)| usize::from(**v) >= BROKEN_LINE_DASHES)
        .map(|(bin, v)| (*v, bin))
        .collect();
    candidates.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut gone = vec![false; dashes.len()];
    let mut found = 0;
    for (_, bin) in candidates.into_iter().take(4096) {
        let (t, r) = (bin / bins, bin % bins);
        let theta = t as f64 * step;
        let rho = r as f64 * ROW - reach;
        let direction = theta - FRAC_PI_2;
        let members: Vec<usize> = (0..dashes.len())
            .filter(|&i| {
                let s = &dashes[i].shape;
                let off = (s.mx * theta.cos() + s.my * theta.sin() - rho).abs();
                let turn = (s.angle - direction).rem_euclid(PI);
                !gone[i] && off <= DASH_OFF_LINE && turn.min(PI - turn) <= slant
            })
            .collect();
        if members.len() < BROKEN_LINE_DASHES {
            continue;
        }
        // Where each dash lies along the line, to measure the spread and
        // how much of it the dashes cover.
        let mut spans: Vec<(f64, f64)> = members
            .iter()
            .map(|&i| {
                let s = &dashes[i].shape;
                let at = s.mx * direction.cos() + s.my * direction.sin();
                (at - s.length / 2.0, at + s.length / 2.0)
            })
            .collect();
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        let (lo, hi) = (
            spans[0].0,
            spans.iter().map(|s| s.1).fold(f64::MIN, f64::max),
        );
        let (mut covered, mut end) = (0.0, f64::MIN);
        for (a, b) in spans {
            let a = a.max(end);
            if b > a {
                covered += b - a;
                end = b;
            }
        }
        if hi - lo >= BROKEN_LINE_SPAN && covered >= (hi - lo) * BROKEN_LINE_COVER {
            for i in members {
                gone[i] = true;
                for &p in &dashes[i].pixels {
                    ink[p] = false;
                }
            }
            found += 1;
        }
    }
    found
}

/// Takes out of `ink` (a `w` by `h` mask) what isn't writing: specks of
/// dust and sensor noise, and lines long and thin, at any slant, that a
/// scanner draws (a dirty glass's streak, the paper's edge and its shadow),
/// whole or broken into dashes in a row (see [`drop_broken_lines`]).
/// Writing is made of short strokes; a long one is a line, and a page with
/// writing has strokes besides its lines.
fn drop_lines_and_specks(ink: &mut [bool], w: u32, h: u32, judgement: &mut Judgement) {
    let mut seen = vec![false; ink.len()];
    let mut stack = Vec::new();
    let mut part = Vec::new();
    let mut dashes = Vec::new();
    for start in 0..ink.len() {
        if !ink[start] || seen[start] {
            continue;
        }
        // One connected part, its pixels.
        part.clear();
        seen[start] = true;
        stack.push(start);
        while let Some(i) = stack.pop() {
            part.push(i);
            let (x, y) = ((i as u32) % w, (i as u32) / w);
            for (dx, dy) in [
                (-1, -1),
                (0, -1),
                (1, -1),
                (-1, 0),
                (1, 0),
                (-1, 1),
                (0, 1),
                (1, 1),
            ] {
                let (nx, ny) = (x as i64 + dx, y as i64 + dy);
                if nx < 0 || ny < 0 || nx >= i64::from(w) || ny >= i64::from(h) {
                    continue;
                }
                let n = (ny as u32 * w + nx as u32) as usize;
                if ink[n] && !seen[n] {
                    seen[n] = true;
                    stack.push(n);
                }
            }
        }
        if part.len() < MIN_STROKE_PIXELS {
            judgement.specks += 1;
            for &i in &part {
                ink[i] = false;
            }
            continue;
        }
        let s = shape(&part, w);
        if let Some(line) = line_pixels(&part, w, &s) {
            judgement.lines += 1;
            for i in line {
                ink[i] = false;
            }
        } else if s.thickness <= DASH_THICKNESS && s.length >= 2.0 * s.thickness.max(1.0) {
            dashes.push(Dash {
                pixels: part.clone(),
                shape: s,
            });
        }
    }
    judgement.broken_lines = drop_broken_lines(ink, dashes, w, h);
}

fn small_gray(image: &DynamicImage, resolution: u32) -> GrayImage {
    // Scaled up too, from a lower resolution: every size here is 150 dpi's.
    // No scanner scans below 50 dpi; a resolution said to be lower is taken
    // as that, so a page is never scaled up more than three times. An
    // unknown one (0) leaves the page as it is: scaling it up on a guess
    // would stretch short strokes of writing into lines.
    let scale = match resolution {
        0 => 1.0,
        dpi => LOOK_DPI / f64::from(dpi.max(50)),
    };
    let (w, h) = (
        ((f64::from(image.width()) * scale).round() as u32).max(1),
        ((f64::from(image.height()) * scale).round() as u32).max(1),
    );
    // Area averaging keeps thin strokes as grey rather than dropping them.
    image.resize_exact(w, h, FilterType::Triangle).into_luma8()
}

/// Darker than this is ink: well below the paper's own brightness (its
/// most common grey), and never lighter than mid-grey, so show-through and
/// grey recycled paper aren't ink.
fn dark_threshold(gray: &GrayImage, x0: u32, x1: u32, y0: u32, y1: u32) -> (u8, u8) {
    let mut histogram = [0usize; 256];
    for y in y0..y1 {
        for x in x0..x1 {
            histogram[gray.get_pixel(x, y)[0] as usize] += 1;
        }
    }
    let paper = histogram
        .iter()
        .enumerate()
        .max_by_key(|(_, n)| **n)
        .map(|(v, _)| v as i32)
        .unwrap_or(255);
    (paper as u8, (paper - 70).clamp(20, 160) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Luma;

    /// An A4 page at 150 dpi, white, with dark rectangles where asked.
    fn page(marks: &[(u32, u32, u32, u32)], paper: u8) -> DynamicImage {
        let mut img = GrayImage::from_pixel(1240, 1754, Luma([paper]));
        for &(x, y, w, h) in marks {
            for py in y..y + h {
                for px in x..x + w {
                    img.put_pixel(px, py, Luma([20]));
                }
            }
        }
        DynamicImage::ImageLuma8(img)
    }

    #[test]
    fn white_and_grey_paper_are_blank() {
        assert!(is_blank(&page(&[], 255), 150));
        assert!(is_blank(&page(&[], 200), 150));
    }

    #[test]
    fn dust_and_hole_punches_in_the_margin_are_blank() {
        // Two specks in the page, and two punched holes at the left edge.
        let marks = [
            (600, 700, 2, 2),
            (300, 1200, 3, 3),
            (30, 600, 40, 40),
            (30, 1100, 40, 40),
        ];
        assert!(is_blank(&page(&marks, 250), 150));
    }

    #[test]
    fn a_single_word_is_not_blank() {
        // "Anlage" at 12 pt: six letters about 7 x 10 px each, 2 px strokes.
        let marks: Vec<_> = (0..6)
            .map(|i| (500 + i * 14, 800, 2, 20))
            .chain((0..6).map(|i| (500 + i * 14, 800, 9, 2)))
            .collect();
        assert!(!is_blank(&page(&marks, 255), 150));
    }

    #[test]
    fn show_through_is_blank() {
        let mut img = GrayImage::from_pixel(1240, 1754, Luma([250]));
        for y in 300..1400 {
            for x in 200..1000 {
                if (y / 20) % 2 == 0 && (x / 9) % 3 != 0 {
                    img.put_pixel(x, y, Luma([215]));
                }
            }
        }
        assert!(is_blank(&DynamicImage::ImageLuma8(img), 150));
    }

    #[test]
    fn the_papers_edge_and_the_scanners_background_are_blank() {
        // A back the feeder scanned past the paper: the paper's edge as a line
        // across, the scanner's grey below it, and a shadow down one side.
        let mut img = GrayImage::from_pixel(1240, 1754, Luma([250]));
        for y in 1500..1754 {
            for x in 0..1240 {
                img.put_pixel(x, y, Luma([if y < 1504 { 30 } else { 120 }]));
            }
        }
        for y in 0..1500 {
            for x in 1150..1158 {
                img.put_pixel(x, y, Luma([60]));
            }
        }
        assert!(is_blank(&DynamicImage::ImageLuma8(img), 150));
    }

    /// A sheet's back as a feeder scans it, at 150 dpi: paper that isn't
    /// quite white, with the sensor's noise in every pixel.
    fn noisy_back() -> GrayImage {
        let mut seed = 0x2545_f491_u32;
        GrayImage::from_fn(1240, 1754, |_, _| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            Luma([244 + (seed % 9) as u8])
        })
    }

    fn darken(img: &mut GrayImage, x: u32, y: u32, value: u8) {
        if x < img.width() && y < img.height() {
            let old = img.get_pixel(x, y)[0];
            img.put_pixel(x, y, Luma([old.min(value)]));
        }
    }

    #[test]
    fn scanner_lines_across_a_blank_back_are_blank() {
        // A line the feeder's glass draws across the sheet, slightly
        // slanted (the sheet went through a little skewed), and a broken
        // streak down it from dust on the sensor.
        let mut img = noisy_back();
        for x in 0..1240 {
            let y = 1100 + x / 150;
            darken(&mut img, x, y, 120);
            darken(&mut img, x, y + 1, 140);
        }
        for y in 150..1600 {
            if (y / 40) % 5 != 0 {
                for x in 760..762 {
                    darken(&mut img, x, y, 150);
                }
            }
        }
        assert!(is_blank(&DynamicImage::ImageLuma8(img), 150));
    }

    #[test]
    fn edge_shadows_and_show_through_on_a_noisy_back_are_blank() {
        // The shadow of the sheet's edge where the feeder curled it, a little
        // inside the margin and slanted, the dark line of the top edge, and
        // the letter on the front showing through.
        let mut img = noisy_back();
        for y in 0..1754 {
            let x0 = 96 + y / 300;
            for x in x0..x0 + 6 {
                darken(&mut img, x, y, 100 + ((x - x0) * 15) as u8);
            }
        }
        for x in 0..1240 {
            for y in 92..95 {
                darken(&mut img, x, y + x / 400, 90);
            }
        }
        for y in 300..1400 {
            for x in 200..1000 {
                if (y / 20) % 2 == 0 && (x / 9) % 3 != 0 {
                    darken(&mut img, x, y, 212);
                }
            }
        }
        assert!(is_blank(&DynamicImage::ImageLuma8(img), 150));
    }

    #[test]
    fn a_few_lines_on_a_noisy_back_are_not_blank() {
        // A short handwritten note on an otherwise blank back.
        let mut img = noisy_back();
        for line in 0..3u32 {
            for letter in 0..20u32 {
                let (x, y) = (300 + letter * 16, 700 + line * 40);
                for d in 0..14 {
                    darken(&mut img, x + d / 3, y + d, 40);
                    darken(&mut img, x + 1 + d / 3, y + d, 40);
                }
            }
        }
        assert!(!is_blank(&DynamicImage::ImageLuma8(img), 150));
    }

    #[test]
    fn a_word_touching_a_scanner_line_is_not_blank() {
        // "Anlage" whose letters touch a long rule under them.
        let marks: Vec<_> = (0..6)
            .map(|i| (500 + i * 14, 800, 2, 20))
            .chain((0..6).map(|i| (500 + i * 14, 800, 9, 2)))
            .chain([(300, 818, 600, 6)])
            .collect();
        assert!(!is_blank(&page(&marks, 255), 150));
    }

    #[test]
    fn a_line_on_a_low_resolution_scan_is_blank() {
        // 75 dpi: a 15 mm streak is 44 pixels, judged at 150 dpi's sizes.
        let mut img = GrayImage::from_pixel(620, 877, Luma([250]));
        for x in 200..244 {
            img.put_pixel(x, 400, Luma([40]));
        }
        for x in 400..444 {
            img.put_pixel(x, 600, Luma([40]));
        }
        assert!(is_blank(&DynamicImage::ImageLuma8(img), 75));
    }

    #[test]
    fn a_resolution_of_zero_is_judged_without_blowing_up_the_page() {
        assert!(is_blank(&page(&[], 255), 0));
    }

    #[test]
    fn writing_at_an_unknown_resolution_is_not_blank() {
        let marks: Vec<_> = (0..6)
            .map(|i| (500 + i * 14, 800, 2, 20))
            .chain((0..6).map(|i| (500 + i * 14, 800, 9, 2)))
            .collect();
        assert!(!is_blank(&page(&marks, 255), 0));
    }

    #[test]
    fn a_signature_alone_is_not_blank() {
        // One long stroke, waving: long, but spread across, so not a line.
        let mut img = noisy_back();
        for x in 400..760u32 {
            let y = 1200.0 + 30.0 * (f64::from(x) / 18.0).sin();
            for t in 0..3 {
                darken(&mut img, x, y as u32 + t, 50);
            }
        }
        assert!(!is_blank(&DynamicImage::ImageLuma8(img), 150));
    }

    #[test]
    fn a_letter_is_not_blank() {
        // Thirty lines of words: 50 px each, with the gaps between them.
        let marks: Vec<_> = (0..30)
            .flat_map(|line| (0..11).map(move |word| (180 + word * 70, 300 + line * 40, 50, 12)))
            .collect();
        assert!(!is_blank(&page(&marks, 255), 150));
    }

    /// The back of a one-sided letter as Canon's P-208 brought it in at
    /// 300 dpi, made to the numbers measured on the two backs 0.20.2 kept
    /// (never from their pictures): paper clipped white in over half its
    /// pixels and a few greys darker in the rest, the front's text showing
    /// through mirrored no darker than 198, the paper's edge down the left
    /// and along the bottom, and a streak across at 68% of the height,
    /// rising 1 pixel in 80, whose darkness wanders from 230 to 120 and
    /// back along the sheet and whose width from nothing to 10 pixels, so
    /// at 150 dpi it breaks into dashes of 5 to 50 pixels.
    fn letter_back() -> GrayImage {
        let (w, h) = (2552u32, 3521u32);
        let mut seed = 0x9e37_79b9_u32;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        let mut img = GrayImage::from_fn(w, h, |_, _| {
            Luma([match next() % 100 {
                0..57 => 255,
                57..97 => 240 + (next() % 15) as u8,
                _ => 215 + (next() % 25) as u8,
            }])
        });
        let shade = |img: &mut GrayImage, x: u32, y: u32, v: i32| {
            if x < w && y < h {
                let old = i32::from(img.get_pixel(x, y)[0]);
                img.put_pixel(x, y, Luma([old.min(v.clamp(0, 255)) as u8]));
            }
        };
        // The paper's left edge, and its slanted bottom edge.
        for y in 0..h {
            for x in 40..44 {
                shade(&mut img, x, y, 80);
            }
        }
        for x in 0..w {
            for y in 3460 + x / 100..3464 + x / 100 {
                shade(&mut img, x, y, 50);
            }
        }
        // The front showing through, mirrored: lines of letters and a QR
        // code, faint.
        for line in 0..14u32 {
            let y = 500 + line * 70 + if line > 6 { 600 } else { 0 };
            for letter in 0..48u32 {
                let x = 1950 - letter * 30;
                for dy in 0..34 {
                    for dx in 0..4 {
                        let v = 200 + (next() % 30) as i32;
                        shade(&mut img, x + dx, y + dy, v);
                    }
                }
                if letter % 2 == 0 {
                    for dx in 0..20 {
                        for dy in 0..4 {
                            let v = 200 + (next() % 30) as i32;
                            shade(&mut img, x + dx, y + 15 + dy, v);
                        }
                    }
                }
            }
        }
        for y in 300..500u32 {
            for x in 300..500u32 {
                if ((x / 20) + (y / 20)) % 2 == 0 {
                    let v = 198 + (next() % 20) as i32;
                    shade(&mut img, x, y, v);
                }
            }
        }
        // The streak: its darkness and width every 100 pixels, as measured.
        let darkness = [
            230, 208, 195, 175, 173, 142, 121, 133, 131, 143, 155, 156, 161, 153, 134, 133, 121,
            134, 150, 163, 170, 158, 170, 169, 175, 190, 200,
        ];
        let widths = [
            0, 0, 1, 3, 4, 5, 6, 8, 8, 7, 7, 5, 4, 8, 10, 9, 8, 6, 5, 3, 2, 3, 3, 3, 2, 1, 1,
        ];
        for x in 0..w {
            let i = (x / 100) as usize;
            let t = f64::from(x % 100) / 100.0;
            let dark = f64::from(darkness[i]) * (1.0 - t) + f64::from(darkness[i + 1]) * t;
            let width = f64::from(widths[i]) * (1.0 - t) + f64::from(widths[i + 1]) * t;
            let y = 2406 + x / 80;
            let half = (width / 2.0).ceil() as i32 + 1;
            for dy in -half..=half {
                // Darkest in the middle, paler to its sides.
                let edge = f64::from(dy.unsigned_abs()) / (width / 2.0 + 1.0);
                let v = dark + (255.0 - dark) * edge.min(1.0) + f64::from(next() % 60) - 30.0;
                shade(&mut img, x, (y as i32 + dy) as u32, v as i32);
            }
        }
        img
    }

    #[test]
    fn short_dashes_of_a_streak_are_blank() {
        // A streak faded to 2 mm pieces every 7 mm over 45 mm, beside a
        // longer piece of another streak elsewhere, too short to be a line
        // alone: the pieces in a row still go.
        let marks: Vec<_> = (0..7)
            .map(|i| (300 + i * 40, 800, 10, 2))
            .chain([(302, 1200, 50, 2)])
            .collect();
        assert!(
            is_blank(&page(&marks, 255), 150),
            "{}",
            inked_cells(&page(&marks, 255), 150)
        );
    }

    #[test]
    fn dashes_of_a_slanted_streak_are_blank() {
        // Four pieces rising a pixel each 200: their distances from the line
        // fall in neighbouring bins at every angle.
        let marks = [
            (300, 800, 50, 2),
            (500, 801, 50, 2),
            (700, 802, 50, 2),
            (900, 803, 50, 2),
        ];
        assert!(is_blank(&page(&marks, 255), 150));
    }

    #[test]
    fn a_column_of_digits_is_not_blank() {
        // Three ones one above another, far apart: they line up, but are
        // too few and cover too little of the way to be a streak.
        let marks = [(500, 400, 2, 18), (500, 700, 2, 18), (500, 1000, 2, 18)];
        assert!(!is_blank(&page(&marks, 255), 150));
    }

    #[test]
    fn a_letters_back_with_a_streak_and_show_through_is_blank() {
        let back = DynamicImage::ImageLuma8(letter_back());
        assert!(
            is_blank(&back, 300),
            "{} inked cells",
            inked_cells(&back, 300)
        );
    }

    #[test]
    fn a_word_on_a_letters_back_is_not_blank() {
        // "Anlage" at 12 pt on the same back, at 300 dpi.
        let mut img = letter_back();
        for i in 0..6u32 {
            for (x, y, w, h) in [(1000 + i * 28, 1600, 4, 40), (1000 + i * 28, 1600, 18, 4)] {
                for py in y..y + h {
                    for px in x..x + w {
                        img.put_pixel(px, py, Luma([30]));
                    }
                }
            }
        }
        assert!(!is_blank(&DynamicImage::ImageLuma8(img), 300));
    }
}
