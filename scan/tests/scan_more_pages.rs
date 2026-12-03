//! End to end through the helper, as the scan window drives it: a scan,
//! then "Scan More Pages" into the same window, then the PDF. Every page
//! must stay the picture it was scanned as, in the order scanned. In 0.20.1
//! the second scan wrote its pages over the first one's files, so a PDF of
//! fronts and backs came out as the same pages repeated.

use std::path::{Path, PathBuf};
use std::process::Command;

use cww_scan::helper::{Helper, PageFile};
use cww_scan::{ColorMode, End, Request};
use image::{GrayImage, Luma};

/// A page told apart from the others by its size and grey.
fn sheet(n: u32) -> GrayImage {
    GrayImage::from_fn(100 + n * 10, 140, |x, y| {
        Luma([if (x + y) % 7 == 0 {
            0
        } else {
            40 * n as u8 + 60
        }])
    })
}

/// Puts `sheets` in the sample scanner's feeder, in that order.
fn load_feeder(feeder: &Path, sheets: &[u32]) {
    for entry in std::fs::read_dir(feeder).unwrap() {
        std::fs::remove_file(entry.unwrap().path()).unwrap();
    }
    for (i, &n) in sheets.iter().enumerate() {
        sheet(n).save(feeder.join(format!("{i}.png"))).unwrap();
    }
}

fn scan(helper: &mut Helper, session: &Path) -> Vec<PageFile> {
    let request = Request {
        device: "sample:folder".into(),
        color: false,
        resolution: 72,
        duplex: true,
    };
    let mut pages = Vec::new();
    let end = helper
        .scan(&request, session, &mut |page| pages.push(page))
        .unwrap();
    assert_eq!(end, End::Done);
    pages
}

#[test]
fn scanning_more_pages_into_a_window_keeps_every_page_in_order() {
    let feeder = tempfile::tempdir().unwrap();
    let session = tempfile::tempdir().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_cww-scan-helper"));
    command
        .env("CWW_SCAN_SAMPLE_DIR", feeder.path())
        .env("CWW_SCAN_SAMPLE_DPI", "72");
    let mut helper = Helper::spawn(command).unwrap();

    // A front and its back, then the next sheet's front and back.
    load_feeder(feeder.path(), &[1, 2]);
    let mut pages = scan(&mut helper, session.path());
    load_feeder(feeder.path(), &[3, 4]);
    pages.extend(scan(&mut helper, session.path()));

    let paths: Vec<&PathBuf> = pages.iter().map(|p| &p.path).collect();
    assert_eq!(paths.len(), 4);
    for (i, path) in paths.iter().enumerate() {
        assert!(
            !paths[..i].contains(path),
            "page {} was written over page {}",
            i + 1,
            paths[..i].iter().position(|p| p == path).unwrap() + 1
        );
    }

    let mut pdf = cww_scan::pdf::Builder::new();
    for (page, n) in pages.iter().zip(1..) {
        let image = image::open(&page.path).unwrap();
        assert_eq!(
            image.to_luma8(),
            sheet(n),
            "page {n} isn't the sheet scanned"
        );
        pdf.page(&image, page.resolution, ColorMode::Grayscale, &[])
            .unwrap();
    }
    let pdf = String::from_utf8_lossy(&pdf.finish()).into_owned();
    assert!(pdf.contains("/Count 4"));
    // At 72 dpi a page is as many points wide as it has pixels: the pages'
    // sizes, in the PDF's order, are the sheets' in the order scanned.
    let widths: Vec<u32> = pdf
        .match_indices("/MediaBox [0 0 ")
        .map(|(at, m)| {
            let rest = &pdf[at + m.len()..];
            rest[..rest.find(' ').unwrap()].parse().unwrap()
        })
        .collect();
    assert_eq!(widths, [110, 120, 130, 140]);
}
