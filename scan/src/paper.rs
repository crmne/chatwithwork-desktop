//! A sheet-fed page cut down to its paper, and never into it.
//!
//! Feeders scan wider than the sheet, and some backends pad a sheet shorter
//! than the length asked for: canon_dr fills the rest with its background
//! grey, one value exactly. Backends' own crops (canon_dr's and fujitsu's
//! `swcrop`) look for the paper's edge against the scanner's background;
//! where that background is light, as on Canon's P-208, they can't see it,
//! crop to the writing instead, and cut into it. So the app asks for no
//! such crop, and takes away here only what can't be the paper: lines along
//! the outside that are one grey (the padding), or nearly all much darker
//! than the paper with next to nothing as light as it (a dark background
//! past its edge; a dark band printed on the sheet has its writing in it).
//! A sensor never reads paper that evenly, so where the paper has the
//! sensor's noise, an even line is padding whatever its grey: canon_dr's
//! 0xee is within a few greys of some paper. Only on a page with no noise
//! (thresholded to black and white) could an even line be the paper's
//! margin, and there it's padding only when its grey isn't the paper's.
//! It stops at the first line that's neither, so the writing and the
//! paper's margins are always kept; a light background beside the sheet
//! stays, a few millimetres of it.

use image::{DynamicImage, GrayImage};

/// Lines darker than the paper by this much are the scanner's background.
const DARKER: i32 = 60;
/// The share of a line's pixels that must be background.
const BACKGROUND_SHARE: f64 = 0.97;
/// A line is even when this share of it is within [`EVEN`] greys of its
/// most common grey: the padding, with a stray pixel or two of the sheet's
/// corner where it was skewed.
const EVEN_SHARE: f64 = 0.98;
const EVEN: i32 = 2;
/// Below this share of even lines in the middle of the page, the paper has
/// the sensor's noise.
const NOISY: f64 = 0.01;
/// On a page without noise, an even line is padding only when its grey is
/// further than this from the paper's.
const PAPER_SPREAD: i32 = 4;
/// The share of a dark background's line that may be as light as the
/// paper: dust on it, never writing.
const LIGHT_SHARE: f64 = 0.003;

/// The page without the padding and dark background around its paper.
pub fn trim(image: DynamicImage) -> DynamicImage {
    let gray = image.to_luma8();
    let (w, h) = gray.dimensions();
    if w < 16 || h < 16 {
        return image;
    }
    let paper = paper_grey(&gray);
    let middle: Vec<u32> = (h / 4..h * 3 / 4).collect();
    let even_rows = middle
        .iter()
        .filter(|&&y| even(&mut (w / 4..w * 3 / 4).map(|x| gray.get_pixel(x, y)[0])).is_some())
        .count();
    // A page thresholded to black and white has no noise, however few of
    // its rows are even (a halftone has none): nearly every pixel there is
    // black or white.
    let (mut between, mut all) = (0usize, 0usize);
    for &y in &middle {
        for x in w / 4..w * 3 / 4 {
            all += 1;
            between += usize::from((3..=252).contains(&gray.get_pixel(x, y)[0]));
        }
    }
    let thresholded = (between as f64) < all as f64 * NOISY;
    let noisy = !thresholded && (even_rows as f64) < middle.len() as f64 * NOISY;
    let off_paper = |values: &mut dyn Iterator<Item = u8>| -> bool {
        let values: Vec<u8> = values.collect();
        let n = values.len();
        let (mut dark, mut light) = (0usize, 0usize);
        for &v in &values {
            if i32::from(v) < paper - DARKER {
                dark += 1;
            } else if i32::from(v) > paper - DARKER / 2 {
                light += 1;
            }
        }
        // Padding is one grey; on a page without noise, one that isn't the
        // paper's, so a margin of the paper's own grey stays.
        // A dark one, like a dark background, has next to nothing as light
        // as the paper in it: a dark band printed on the sheet has its
        // writing.
        let padding = even(&mut values.iter().copied()).is_some_and(|grey| {
            let grey = i32::from(grey);
            (noisy || (grey - paper).abs() > PAPER_SPREAD)
                && (grey >= paper - DARKER / 2 || light as f64 <= n as f64 * LIGHT_SHARE)
        });
        // A dark background has next to nothing as light as the paper: a
        // dark band printed on the sheet, with light writing in it, has more.
        let background =
            dark as f64 >= n as f64 * BACKGROUND_SHARE && light as f64 <= n as f64 * LIGHT_SHARE;
        n > 0 && (padding || background)
    };
    let row = |y: u32, x0: u32, x1: u32| off_paper(&mut (x0..x1).map(|x| gray.get_pixel(x, y)[0]));
    let col = |x: u32, y0: u32, y1: u32| off_paper(&mut (y0..y1).map(|y| gray.get_pixel(x, y)[0]));

    let mut top = 0;
    while top < h && row(top, 0, w) {
        top += 1;
    }
    let mut bottom = h;
    while bottom > top && row(bottom - 1, 0, w) {
        bottom -= 1;
    }
    if bottom - top < h / 4 {
        // Nearly all of it looks like background: a dark sheet, or none.
        return image;
    }
    let mut left = 0;
    while left < w && col(left, top, bottom) {
        left += 1;
    }
    let mut right = w;
    while right > left && col(right - 1, top, bottom) {
        right -= 1;
    }
    if right - left < w / 4 {
        return image;
    }
    if (top, left, bottom, right) == (0, 0, h, w) {
        return image;
    }
    image.crop_imm(left, top, right - left, bottom - top)
}

/// The grey of a line that is one grey, give or take a stray pixel.
fn even(values: &mut dyn Iterator<Item = u8>) -> Option<u8> {
    let mut histogram = [0usize; 256];
    let mut n = 0usize;
    for v in values {
        histogram[v as usize] += 1;
        n += 1;
    }
    let (grey, _) = histogram.iter().enumerate().max_by_key(|(_, c)| **c)?;
    let near: usize = histogram
        [grey.saturating_sub(EVEN as usize)..=(grey + EVEN as usize).min(255)]
        .iter()
        .sum();
    (n > 0 && near as f64 >= n as f64 * EVEN_SHARE).then_some(grey as u8)
}

/// The paper's grey: the most common in the middle of the page.
fn paper_grey(gray: &GrayImage) -> i32 {
    let (w, h) = gray.dimensions();
    let mut histogram = [0usize; 256];
    for y in h / 4..h * 3 / 4 {
        for x in w / 4..w * 3 / 4 {
            histogram[gray.get_pixel(x, y)[0] as usize] += 1;
        }
    }
    histogram
        .iter()
        .enumerate()
        .max_by_key(|(_, n)| **n)
        .map_or(255, |(v, _)| v as i32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Luma;

    /// A deterministic sensor's noise around `around`.
    fn noise(seed: &mut u32, around: u8) -> u8 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 17;
        *seed ^= *seed << 5;
        around.saturating_sub(4) + (*seed % 9) as u8
    }

    /// Canon's P-208 at 150 dpi: 216 mm across, its light background beside
    /// a 210 mm sheet, a dense page whose writing starts 3 mm from the
    /// sheet's top, and the rest of the length asked for padded with 0xee.
    fn p208_page() -> (GrayImage, (u32, u32, u32, u32)) {
        let (w, h) = (1276, 2100);
        let (paper_x0, paper_x1, paper_y1) = (18, 1258, 1754);
        let mut seed = 7;
        let mut img = GrayImage::from_fn(w, h, |x, y| {
            if y >= paper_y1 {
                Luma([0xee])
            } else if x < paper_x0 || x >= paper_x1 {
                Luma([noise(&mut seed, 236)])
            } else {
                Luma([noise(&mut seed, 249)])
            }
        });
        // Writing from 3 mm below the top to the bottom margin, lines of
        // words right up to the sheet's sides.
        for line in 0..85u32 {
            for word in 0..16u32 {
                for y in 18 + line * 20..18 + line * 20 + 10 {
                    for x in paper_x0 + 10 + word * 77..paper_x0 + 10 + word * 77 + 60 {
                        img.put_pixel(x, y, Luma([25]));
                    }
                }
            }
        }
        (img, (paper_x0, 0, paper_x1, paper_y1))
    }

    #[test]
    fn padding_goes_and_the_sheet_with_its_writing_stays() {
        let (img, (_, _, _, paper_y1)) = p208_page();
        let out = trim(DynamicImage::ImageLuma8(img.clone()));
        // Only the padding below the sheet went: the full width (the light
        // background beside it can't be told from paper, so it stays) and
        // every row of the sheet, from its very top.
        assert_eq!((out.width(), out.height()), (img.width(), paper_y1));
        assert_eq!(
            out.to_luma8().get_pixel(30, 20)[0],
            25,
            "the first line of writing"
        );
    }

    #[test]
    fn padding_a_grey_or_two_from_the_paper_still_goes() {
        // The P-208's front at 300 dpi as 0.20.2 kept it, made to the
        // numbers measured on it: 2552 x 4200, the paper's most common grey
        // 240 with the rest spread to 255, writing, the paper's end at row
        // 3516, then 0xee exactly to the bed's end, its first rows with a
        // stray white pixel of the sheet's skewed corner.
        let (w, h, end) = (2552u32, 4200u32, 3516u32);
        let mut seed = 0x51ed_270b_u32;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        let mut img = GrayImage::from_fn(w, h, |x, y| {
            if y >= end {
                let corner = y < end + 8 && x > 2500 && next() % 4 == 0;
                Luma([if corner { 255 } else { 0xee }])
            } else if next() % 10 == 0 {
                Luma([240])
            } else {
                Luma([241 + (next() % 15) as u8])
            }
        });
        for line in 0..60u32 {
            for x in (200..2300).filter(|x| x % 40 < 10) {
                for y in 300 + line * 50..306 + line * 50 {
                    img.put_pixel(x, y, Luma([30]));
                }
            }
        }
        let out = trim(DynamicImage::ImageLuma8(img));
        assert_eq!(out.width(), w);
        assert!(
            (end..=end + 8).contains(&out.height()),
            "trimmed to {} rows; the paper ends at {end}",
            out.height()
        );
    }

    #[test]
    fn a_halftone_on_a_black_and_white_page_keeps_its_margins() {
        // Thresholded: white margins exactly, and a halftone with no even
        // row in the middle of the page.
        let img = GrayImage::from_fn(400, 560, |x, y| {
            let inside = (50..350).contains(&x) && (100..460).contains(&y);
            Luma([if inside && (x + y) % 4 == 0 { 0 } else { 255 }])
        });
        let out = trim(DynamicImage::ImageLuma8(img));
        assert_eq!((out.width(), out.height()), (400, 560));
    }

    #[test]
    fn a_dark_header_with_thin_light_writing_stays() {
        // An even dark header, one grey, with a glyph 4 pixels wide in it:
        // 1% of each of its rows.
        let mut seed = 9;
        let mut img = GrayImage::from_fn(400, 560, |_, y| {
            Luma([if y < 40 { 30 } else { noise(&mut seed, 248) }])
        });
        for y in 10..30 {
            for x in 200..204 {
                img.put_pixel(x, y, Luma([250]));
            }
        }
        let out = trim(DynamicImage::ImageLuma8(img));
        assert_eq!(out.height(), 560 - 10, "only the rows above the glyph go");
    }

    #[test]
    fn a_dark_background_past_the_paper_goes() {
        // A fujitsu-style black background around the sheet, with its noise.
        let (w, h) = (1300, 1850);
        let mut seed = 11;
        let img = GrayImage::from_fn(w, h, |x, y| {
            let on_paper = (30..1270).contains(&x) && (40..1794).contains(&y);
            Luma([noise(&mut seed, if on_paper { 248 } else { 20 })])
        });
        let out = trim(DynamicImage::ImageLuma8(img));
        assert_eq!((out.width(), out.height()), (1240, 1754));
    }

    #[test]
    fn a_page_with_nothing_to_take_away_is_unchanged() {
        let mut seed = 3;
        let img = GrayImage::from_fn(400, 560, |_, _| Luma([noise(&mut seed, 248)]));
        let out = trim(DynamicImage::ImageLuma8(img.clone()));
        assert_eq!(out.to_luma8(), img);
    }

    #[test]
    fn margins_of_the_papers_own_grey_stay() {
        // A page thresholded to black and white: its margins are exactly
        // white, like padding, but they are the paper.
        let mut img = GrayImage::from_pixel(400, 560, Luma([255]));
        for y in 100..460 {
            for x in 50..350 {
                if (y / 6) % 2 == 0 && (x / 7) % 3 != 0 {
                    img.put_pixel(x, y, Luma([0]));
                }
            }
        }
        let out = trim(DynamicImage::ImageLuma8(img.clone()));
        assert_eq!((out.width(), out.height()), (400, 560));
    }

    #[test]
    fn a_dark_header_with_light_writing_stays() {
        // A header printed dark to the sheet's top, with white numerals in it.
        let mut seed = 5;
        let mut img = GrayImage::from_fn(400, 560, |_, y| {
            Luma([noise(&mut seed, if y < 40 { 30 } else { 248 })])
        });
        for y in 10..30 {
            for x in (100..140).chain(200..240) {
                if x % 5 < 2 {
                    img.put_pixel(x, y, Luma([250]));
                }
            }
        }
        let out = trim(DynamicImage::ImageLuma8(img.clone()));
        assert_eq!(
            out.height(),
            560 - 10,
            "only the header's rows above its numerals go"
        );
    }

    #[test]
    fn a_dark_page_isnt_taken_for_background() {
        let img = GrayImage::from_pixel(400, 560, Luma([30]));
        let out = trim(DynamicImage::ImageLuma8(img.clone()));
        assert_eq!(out.to_luma8(), img);
    }
}
