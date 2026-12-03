//! Blank pages: the backs of one-sided letters a duplex scan brings in.
//!
//! A page is looked at in grey at 150 dpi (enough to keep a 10-point
//! letter's strokes dark), without its margins (where hole punches, staples
//! and the feeder's shadows are), as a grid of cells about 4 mm across. A
//! cell holds ink when a share of its pixels are much darker than the
//! paper. Before counting, what a scanner draws on an empty sheet is taken
//! out: specks of dust and noise, and long thin lines at any slant (a
//! streak from dirty glass, the paper's edge and its shadow; a broken one
//! when its pieces are each at least 10 mm long), since writing is short
//! strokes; writing that touches such a line still counts. A page is blank when no more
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

/// Whether a page scanned at `resolution` is blank.
pub fn is_blank(image: &DynamicImage, resolution: u32) -> bool {
    inked_cells(image, resolution) <= MAX_INKED_CELLS
}

/// How many cells of the page hold ink.
pub fn inked_cells(image: &DynamicImage, resolution: u32) -> usize {
    let gray = small_gray(image, resolution);
    let (w, h) = gray.dimensions();
    if w < CELL * 2 || h < CELL * 2 {
        return 0;
    }
    let (x0, x1) = (
        (f64::from(w) * MARGIN_X) as u32,
        w - (f64::from(w) * MARGIN_X) as u32,
    );
    let (y0, y1) = (
        (f64::from(h) * MARGIN_Y) as u32,
        h - (f64::from(h) * MARGIN_Y) as u32,
    );
    let threshold = dark_threshold(&gray, x0, x1, y0, y1);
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
            ink[((y - y0) * bw + (x - x0)) as usize] =
                !rows[y as usize] && !cols[x as usize] && dark(x, y);
        }
    }
    drop_lines_and_specks(&mut ink, bw, bh);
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
    inked
}

/// The pixels of a part (indices in a mask `w` wide) that make a straight
/// line through it, at any slant: those within [`LINE_HALF_WIDTH`] of its
/// main axis, when the axis is long and they are nearly all of the part.
/// Strokes of writing that touch the line are left out of it, so they still
/// count; a signature, however long, spreads across and has no line.
fn line_pixels(part: &[usize], w: u32) -> Option<Vec<usize>> {
    let point = |i: usize| (f64::from(i as u32 % w), f64::from(i as u32 / w));
    let n = part.len() as f64;
    let (mut sx, mut sy, mut sxx, mut syy, mut sxy) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for &i in part {
        let (x, y) = point(i);
        (sx, sy) = (sx + x, sy + y);
        (sxx, syy, sxy) = (sxx + x * x, syy + y * y, sxy + x * y);
    }
    let (mx, my) = (sx / n, sy / n);
    let (a, c, b) = (sxx / n - mx * mx, syy / n - my * my, sxy / n - mx * my);
    let spread = (((a - c) / 2.0).powi(2) + b * b).sqrt();
    let along = (a + c) / 2.0 + spread;
    // A segment of length L spreads L / sqrt(12) along it.
    if (12.0 * along).sqrt() < LINE_LENGTH {
        return None;
    }
    // The main axis's direction, and each pixel's distance from it.
    let angle = 0.5 * (2.0 * b).atan2(a - c);
    let (dx, dy) = (angle.cos(), angle.sin());
    let line: Vec<usize> = part
        .iter()
        .copied()
        .filter(|&i| {
            let (x, y) = point(i);
            ((x - mx) * dy - (y - my) * dx).abs() <= LINE_HALF_WIDTH
        })
        .collect();
    (line.len() as f64 >= n * LINE_SHARE).then_some(line)
}

/// Takes out of `ink` (a `w` by `h` mask) what isn't writing: specks of
/// dust and sensor noise, and lines long and thin, at any slant, that a
/// scanner draws (a dirty glass's streak, the paper's edge and its shadow),
/// each piece of a broken one when the piece is itself at least
/// [`LINE_LENGTH`] long. Writing is made of short strokes; a long one is a
/// line, and a page with writing has strokes besides its lines.
fn drop_lines_and_specks(ink: &mut [bool], w: u32, h: u32) {
    let mut seen = vec![false; ink.len()];
    let mut stack = Vec::new();
    let mut part = Vec::new();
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
            for &i in &part {
                ink[i] = false;
            }
        } else if let Some(line) = line_pixels(&part, w) {
            for i in line {
                ink[i] = false;
            }
        }
    }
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
fn dark_threshold(gray: &GrayImage, x0: u32, x1: u32, y0: u32, y1: u32) -> u8 {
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
    (paper - 70).clamp(20, 160) as u8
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
}
