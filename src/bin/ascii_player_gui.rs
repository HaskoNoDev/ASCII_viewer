//! GUI ASCII / block / kanji video player. Same engine as the terminal version,
//! but draws into its own window, so there is no terminal bottleneck.

use ascii_player::raster::Atlas;
use ascii_player::*;
use minifb::{Key, Window, WindowOptions};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

/// Set while a window is open, so Ctrl-C stops playback instead of the whole program.
static PLAYING: AtomicBool = AtomicBool::new(false);

fn play(
    path: &str,
    keep_aspect: bool,
    style: &Style,
    use_color: bool,
    cell_px: usize,
    running: Arc<AtomicBool>,
) -> Result<(), String> {
    let atlas = Atlas::new(style, cell_px)?;
    // very small characters make a very wide grid, so decode at higher resolution for them
    let mut dec = Decoder::start(path, if cell_px <= 3 { 1920 } else { 960 })?;
    let (vw, vh) = (dec.vw, dec.vh);
    let first_frame_ready = dec.next_frame();
    if !first_frame_ready {
        dec.stop();
        return Ok(());
    }

    let title = format!(
        "ascii_player - {}",
        std::path::Path::new(path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(path)
    );
    let mut window = Window::new(
        &title,
        1280,
        720,
        WindowOptions {
            resize: true,
            ..WindowOptions::default()
        },
    )
    .map_err(|e| format!("could not open window: {e}"))?;
    window.set_target_fps(0);

    let audio = match AudioPlayback::prepare(path) {
        Ok(audio) => audio,
        Err(error) => {
            dec.stop();
            return Err(error);
        }
    };
    let stats = std::env::var("ASCII_STATS").is_ok();
    let (mut rendered, mut dropped, mut render_time) = (0u32, 0u32, Duration::ZERO);

    let frame_dur = Duration::from_secs_f64(1.0 / dec.fps);
    let mut idx: u32 = 0;
    let mut cells: Vec<Cell> = Vec::new();
    let mut pixels: Vec<u32> = Vec::new();
    let mut fallback_start: Option<Instant> = None;

    'playback: while window.is_open()
        && !window.is_key_down(Key::Escape)
        && running.load(Ordering::SeqCst)
    {
        let (ww, wh) = window.get_size();
        if ww == 0 || wh == 0 {
            window.update();
            sleep(Duration::from_millis(10));
            continue;
        }
        if idx > 0 && !dec.next_frame() {
            // Still images decode to one silent frame; keep that frame visible until exit.
            if idx == 1 && audio.is_none() {
                while window.is_open()
                    && !window.is_key_down(Key::Escape)
                    && running.load(Ordering::SeqCst)
                {
                    window.update();
                    sleep(Duration::from_millis(16));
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
                    window.update();
                    continue 'playback;
                }
                if elapsed >= due {
                    break;
                }
                sleep(Duration::from_secs_f64(due - elapsed).min(Duration::from_millis(2)));
            }
        }

        let t0 = Instant::now();
        let gw = (ww / atlas.cw).max(1);
        let gh = (wh / atlas.ch).max(1);
        build_cells(
            &dec.buf,
            vw,
            vh,
            gw,
            gh,
            keep_aspect,
            style,
            use_color,
            0xFF,
            &mut cells,
        );
        pixels.resize(ww * wh, 0);
        atlas.draw(&cells, gw, gh, use_color, &mut pixels, ww, wh);
        render_time += t0.elapsed();
        rendered += 1;
        window
            .update_with_buffer(&pixels, ww, wh)
            .map_err(|e| e.to_string())?;
        if frame_idx == 0 {
            if let Some(audio) = audio.as_ref() {
                audio.play()?;
            }
            fallback_start = Some(Instant::now());
        }
    }

    dec.stop();
    if stats && rendered > 0 {
        eprintln!(
            "rendered {rendered}, dropped {dropped}, {:.2} ms/frame build+draw",
            render_time.as_secs_f64() * 1000.0 / rendered as f64
        );
    }
    Ok(())
}

struct Settings {
    keep_aspect: bool,
    style_choice: String,
    use_color: bool,
    cell_px: usize,
}

fn ask_cell_px() -> usize {
    let s = prompt("Character size in pixels (1 = most detail, default=5): ");
    if s.is_empty() {
        return 5;
    }
    match s.parse::<f64>() {
        Ok(v) if v.is_finite() => {
            let px = v.round().clamp(1.0, 100.0) as usize;
            if (px as f64 - v).abs() > 1e-9 {
                println!("Sizes are whole pixels (1 to 100), so using {px} px.");
            }
            px
        }
        _ => {
            println!("Couldn't read \"{s}\" as a number, using 5 px.");
            5
        }
    }
}

fn ask_settings() -> Settings {
    let keep_aspect =
        prompt("Keep original aspect ratio? (y/n, default=y): ").to_lowercase() != "n";
    print_style_menu();
    let style_choice = prompt("Enter choice (1-6, default=1): ");
    let use_color = prompt("Enable RGB color? (y/n, default=n): ").to_lowercase() == "y";
    let cell_px = ask_cell_px();
    Settings {
        keep_aspect,
        style_choice,
        use_color,
        cell_px,
    }
}

fn main() {
    init_platform(false);

    let running = Arc::new(AtomicBool::new(true));
    {
        let r = running.clone();
        let _ = ctrlc::set_handler(move || {
            if PLAYING.load(Ordering::SeqCst) {
                r.store(false, Ordering::SeqCst);
            } else {
                std::process::exit(0); // Ctrl-C at a prompt just quits
            }
        });
    }

    let mut settings: Option<Settings> = None;
    loop {
        let input = prompt(
            "\nEnter a video URL or local file path (s = change settings, blank or q = quit): ",
        );
        match input.to_lowercase().as_str() {
            "" | "q" | "quit" | "exit" => break,
            "s" | "settings" => {
                settings = Some(ask_settings());
                continue;
            }
            _ => {}
        }
        if settings.is_none() {
            settings = Some(ask_settings());
        }
        let st = settings.as_ref().unwrap();

        let result = (|| -> Result<(), String> {
            let video = get_video_source(&input, "downloaded_video.mp4")?;
            let style = make_style(&st.style_choice);
            println!(
                "Opening window ({} px characters)... Esc or close the window to stop.",
                st.cell_px
            );
            running.store(true, Ordering::SeqCst);
            PLAYING.store(true, Ordering::SeqCst);
            let r = play(
                &video,
                st.keep_aspect,
                &style,
                st.use_color,
                st.cell_px,
                running.clone(),
            );
            PLAYING.store(false, Ordering::SeqCst);
            r
        })();

        if let Err(e) = result {
            println!("\nAn error occurred: {e}");
        }
    }
}
