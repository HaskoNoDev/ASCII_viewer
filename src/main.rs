//! Terminal ASCII / block / kanji video player (Rust port of no.py).
//! External tools: yt-dlp (download), ffmpeg/ffprobe (decode), ffplay (audio).

use ascii_player::*;
use std::fmt::Write as FmtWrite;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

const MAX_DECODE_WIDTH: usize = 480;

/// Colour quantisation mask. 0xF0 = 16 levels per channel: far fewer colour
/// changes (=> far fewer bytes) with little visible difference at this resolution.
const COLOR_MASK: u8 = 0xF0;
/// If two changed cells are separated by <= this many unchanged cells, just
/// re-emit the gap instead of paying for a cursor-move escape sequence.
const GAP_FILL: usize = 6;
/// Skip redrawing a cell whose character is unchanged and whose colour moved
/// by no more than this (sum of per-channel differences).
const COLOR_TOLERANCE: i32 = 40;

#[inline]
fn close_enough(a: Cell, b: Cell) -> bool {
    if a == b {
        return true;
    }
    if (a >> 24) != (b >> 24) {
        return false;
    }
    let d = |sh: u32| (((a >> sh) & 255) as i32 - ((b >> sh) & 255) as i32).abs();
    d(16) + d(8) + d(0) <= COLOR_TOLERANCE
}

struct Renderer {
    prev: Vec<Cell>,
    cur: Vec<Cell>,
    size: (usize, usize, usize, usize),
    last_color: Option<Cell>, // colour currently active in the terminal
}

impl Renderer {
    fn new() -> Self {
        Renderer {
            prev: vec![],
            cur: vec![],
            size: (0, 0, 0, 0),
            last_color: None,
        }
    }

    #[inline]
    fn emit_cell(out: &mut String, cell: Cell, style: &Style, last: &mut Option<Cell>) {
        let idx = (cell >> 24) as usize;
        let rgb = cell & 0x00FF_FFFF;
        if idx != 0 && rgb != 0 && *last != Some(rgb) {
            let _ = write!(
                out,
                "\x1b[38;2;{};{};{}m",
                (rgb >> 16) & 255,
                (rgb >> 8) & 255,
                rgb & 255
            );
            *last = Some(rgb);
        }
        out.push_str(style.shades[idx]);
    }

    /// Build the new cell grid, then append only the changes to `out`.
    #[allow(clippy::too_many_arguments)]
    fn render(
        &mut self,
        frame: &[u8],
        vw: usize,
        vh: usize,
        gw: usize,
        gh: usize,
        origin: (usize, usize),
        keep_aspect: bool,
        style: &Style,
        color: bool,
        out: &mut String,
    ) {
        if self.size != (gw, gh, origin.0, origin.1) {
            // resize or first frame: clear the screen; blank cells already match it
            out.push_str("\x1b[2J");
            self.prev = vec![0; gw * gh];
            self.size = (gw, gh, origin.0, origin.1);
        }
        build_cells(
            frame,
            vw,
            vh,
            gw,
            gh,
            keep_aspect,
            style,
            color,
            COLOR_MASK,
            &mut self.cur,
        );

        let col_mul = if style.fullwidth { 2 } else { 1 };
        for y in 0..gh {
            let base = y * gw;
            let mut cursor: Option<usize> = None; // next x the terminal cursor will write to
            for x in 0..gw {
                if close_enough(self.cur[base + x], self.prev[base + x]) {
                    // keep what is actually on screen so errors can't accumulate
                    self.cur[base + x] = self.prev[base + x];
                    continue;
                }
                match cursor {
                    Some(cx) if cx == x => {}
                    Some(cx) if cx < x && x - cx <= GAP_FILL => {
                        for gx in cx..x {
                            Self::emit_cell(out, self.cur[base + gx], style, &mut self.last_color);
                        }
                    }
                    _ => {
                        let _ = write!(
                            out,
                            "\x1b[{};{}H",
                            y + origin.1 + 1,
                            (x + origin.0) * col_mul + 1
                        );
                    }
                }
                Self::emit_cell(out, self.cur[base + x], style, &mut self.last_color);
                cursor = Some(x + 1);
            }
        }
        std::mem::swap(&mut self.prev, &mut self.cur);
    }
}

fn term_size() -> (usize, usize) {
    terminal_size::terminal_size()
        .map(|(c, r)| (c.0 as usize, r.0 as usize))
        .or_else(|| {
            Some((
                std::env::var("COLUMNS").ok()?.parse().ok()?,
                std::env::var("LINES").ok()?.parse().ok()?,
            ))
        })
        .unwrap_or((80, 24))
}

fn play(
    path: &str,
    keep_aspect: bool,
    style: &Style,
    use_color: bool,
    max_cols: Option<usize>,
    running: Arc<AtomicBool>,
) -> Result<(), String> {
    let mut dec = Decoder::start(path, MAX_DECODE_WIDTH)?;
    let (vw, vh) = (dec.vw, dec.vh);
    // Keep the first frame ready while audio is primed, then display it before playback.
    let first_frame_ready = dec.next_frame();
    if !first_frame_ready {
        dec.stop();
        return Ok(());
    }
    let audio = match AudioPlayback::prepare(path) {
        Ok(audio) => audio,
        Err(error) => {
            dec.stop();
            return Err(error);
        }
    };

    let stdout = io::stdout();
    let mut w = io::BufWriter::with_capacity(1 << 20, stdout.lock());
    let mut renderer = Renderer::new();
    let stats = std::env::var("ASCII_STATS").is_ok();
    let (mut rendered, mut dropped, mut bytes, mut render_time) =
        (0u32, 0u32, 0usize, Duration::ZERO);
    let _ = w.write_all(b"\x1b[?25l\x1b[2J");
    let _ = w.flush();

    let frame_dur = Duration::from_secs_f64(1.0 / dec.fps);
    let mut text = String::with_capacity(1 << 20);
    let mut idx: u32 = 0;
    let mut last_rows = 24usize;
    let mut fallback_start: Option<Instant> = None;

    'playback: while running.load(Ordering::SeqCst) {
        if idx > 0 && !dec.next_frame() {
            // Still images decode to one silent frame; keep that frame visible until exit.
            if idx == 1 && audio.is_none() {
                while running.load(Ordering::SeqCst) {
                    sleep(Duration::from_millis(50));
                }
            }
            break;
        }
        let frame_idx = idx;
        idx += 1;
        if frame_idx > 0 {
            let due = frame_idx as f64 * frame_dur.as_secs_f64();
            loop {
                let elapsed = if let Some(audio) = audio.as_ref() {
                    audio.position_seconds()?
                } else {
                    fallback_start
                        .expect("first frame initializes the playback clock")
                        .elapsed()
                        .as_secs_f64()
                };
                if elapsed > due + frame_dur.as_secs_f64() {
                    dropped += 1;
                    continue 'playback;
                }
                if elapsed >= due {
                    break;
                }
                sleep(Duration::from_secs_f64(due - elapsed).min(Duration::from_millis(2)));
            }
        }

        let (cols, rows) = term_size();
        last_rows = rows;
        let term_h = rows.saturating_sub(1).max(1);
        let term_w = if style.fullwidth {
            (cols / 2).max(1)
        } else {
            cols.max(1)
        };

        // Optional cap: render into a smaller, centred grid to limit bytes/frame
        let (mut gw, mut gh) = (term_w, term_h);
        if let Some(cap) = max_cols {
            let cap_cells = if style.fullwidth {
                (cap / 2).max(1)
            } else {
                cap.max(1)
            };
            if term_w > cap_cells {
                gh = (term_h * cap_cells / term_w).max(1);
                gw = cap_cells;
            }
        }
        let origin = ((term_w - gw) / 2, (term_h - gh) / 2);

        text.clear();
        let t0 = Instant::now();
        renderer.render(
            &dec.buf,
            vw,
            vh,
            gw,
            gh,
            origin,
            keep_aspect,
            style,
            use_color,
            &mut text,
        );
        render_time += t0.elapsed();
        bytes += text.len();
        rendered += 1;
        if w.write_all(text.as_bytes())
            .and_then(|_| w.flush())
            .is_err()
        {
            break;
        }
        if frame_idx == 0 {
            if let Some(audio) = audio.as_ref() {
                audio.play()?;
            }
            fallback_start = Some(Instant::now());
        }
    }

    let _ = w.write_all(format!("\x1b[0m\x1b[?25h\x1b[{};1H\n", last_rows.max(1)).as_bytes());
    let _ = w.flush();
    dec.stop();
    if stats && rendered > 0 {
        eprintln!(
            "rendered {rendered}, dropped {dropped}, {:.1} KB/frame, {:.2} ms/frame compute",
            bytes as f64 / rendered as f64 / 1024.0,
            render_time.as_secs_f64() * 1000.0 / rendered as f64
        );
    }
    Ok(())
}

fn main() {
    init_platform(true);

    let running = Arc::new(AtomicBool::new(true));
    {
        let r = running.clone();
        let _ = ctrlc::set_handler(move || r.store(false, Ordering::SeqCst));
    }

    let result = (|| -> Result<(), String> {
        let user_input = prompt("Enter a video URL or local file path: ");
        let keep_aspect =
            prompt("Keep original aspect ratio? (y/n, default=y): ").to_lowercase() != "n";
        print_style_menu();
        let style_choice = prompt("Enter choice (1-6, default=1): ");
        let use_color = prompt("Enable RGB color? (y/n, default=n): ").to_lowercase() == "y";
        let max_cols: Option<usize> = prompt(
            "Max render width in columns (Enter = fit window; try 120 if zoomed out lags): ",
        )
        .parse()
        .ok()
        .filter(|&n: &usize| n > 0);

        let video = get_video_source(&user_input, "downloaded_video.mp4")?;
        let style = make_style(&style_choice);
        play(
            &video,
            keep_aspect,
            &style,
            use_color,
            max_cols,
            running.clone(),
        )
    })();

    if let Err(e) = result {
        println!("\nAn error occurred: {e}");
    }
    prompt("\nPlayback finished. Press Enter to exit...");
}
