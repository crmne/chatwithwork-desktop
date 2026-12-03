//! Says which page images look blank: `cargo run -p cww-scan --example
//! blank -- <dpi> <page.png>...`, for tuning the detector on real scans.

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [dpi, pages @ ..] = args.as_slice() else {
        anyhow::bail!("usage: blank <dpi> <page.png>...");
    };
    let dpi: u32 = dpi.parse()?;
    for path in pages {
        let image = image::open(path)?;
        let j = cww_scan::blank::judge(&image, dpi);
        println!(
            "{path}: {}, {j:?}",
            if j.blank() { "blank" } else { "kept" }
        );
    }
    Ok(())
}
