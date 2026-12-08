//! Dev tool: render one frame through the GUI pipeline to a PPM file (no window).
//! cargo run --release --example headless -- <video> <style 1-6> <color y/n> <cell px> <skip frames> <out.ppm>
use ascii_player::raster::Atlas;
use ascii_player::*;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (video, style, color, px, skip, out) = (
        &a[1],
        make_style(&a[2]),
        a[3] == "y",
        a[4].parse().unwrap(),
        a[5].parse::<usize>().unwrap(),
        &a[6],
    );
    let atlas = Atlas::new(&style, px).unwrap();
    let mut dec = Decoder::start(video, 960).unwrap();
    for _ in 0..=skip {
        assert!(dec.next_frame());
    }
    let (w, h) = (1280usize, 720usize);
    let (gw, gh) = (w / atlas.cw, h / atlas.ch);
    let mut cells = Vec::new();
    let t = std::time::Instant::now();
    build_cells(
        &dec.buf, dec.vw, dec.vh, gw, gh, true, &style, color, 0xFF, &mut cells,
    );
    let mut buf = vec![0u32; w * h];
    atlas.draw(&cells, gw, gh, color, &mut buf, w, h);
    eprintln!(
        "grid {gw}x{gh} cells, build+draw {:.2} ms",
        t.elapsed().as_secs_f64() * 1000.0
    );
    let mut f = std::fs::File::create(out).unwrap();
    use std::io::Write;
    write!(f, "P6\n{w} {h}\n255\n").unwrap();
    for p in buf {
        f.write_all(&[(p >> 16) as u8, (p >> 8) as u8, p as u8])
            .unwrap();
    }
    dec.stop();
}
