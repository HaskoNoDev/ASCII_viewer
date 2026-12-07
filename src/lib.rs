//! Shared code for the terminal and GUI players: prompts, downloading,
//! ffmpeg decoding, and turning an RGB frame into a grid of character cells.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// One character cell: shade index in the top byte, RGB in the low 24 bits
/// (0 when colour is off or the cell is blank).
pub type Cell = u32;

pub struct Style {
    pub shades: Vec<&'static str>,
    pub fullwidth: bool,
}

impl Style {
    /// width / height of one character cell
    pub fn char_aspect(&self) -> f64 {
        if self.fullwidth {
            1.0
        } else {
            0.5
        }
    }
}

pub fn make_style(choice: &str) -> Style {
    let chars = |s: &'static str| -> Vec<&'static str> {
        s.char_indices()
            .map(|(i, c)| &s[i..i + c.len_utf8()])
            .collect()
    };
    match choice {
        "2" => Style {
            shades: vec![" ", "░", "▒", "▓", "█"],
            fullwidth: false,
        },
        "3" => Style {
            shades: chars("　一二十口日田目由甲申電黒龍麤鬱"),
            fullwidth: true,
        },
        "4" => Style {
            shades: chars("　丶一二三十土王玉目田由甲申用角門問間開関闇電雷雲霊龍龖龘麤鬱鸞"),
            fullwidth: true,
        },
        "5" => Style {
            shades: vec![" ", "#"],
            fullwidth: false,
        },
        "6" => Style {
            shades: vec![" ", "█"],
            fullwidth: false,
        },
        _ => Style {
            shades: vec![" ", ".", "+", "%", "#"],
            fullwidth: false,
        },
    }
}

pub fn print_style_menu() {
    println!("\nChoose character style:");
    println!("  [1] 5-level ASCII (. + % #)");
    println!("  [2] 5-level Blocks (░ ▒ ▓ █)");
    println!("  [3] 16-level Kanji/Hanzi (一 十 日 田 電 龍 鬱)");
    println!("  [4] 32-level Kanji/Hanzi (丶 一 三 王 目 門 闇 龘 鸞)");
    println!("  [5] Binary: # = 1, blank = 0");
    println!("  [6] Binary: █ = 1, blank = 0");
}

pub fn prompt(msg: &str) -> String {
    print!("{msg}");
    let _ = io::stdout().flush();
    let mut s = String::new();
    let _ = io::stdin().read_line(&mut s);
    s.trim().to_string()
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(n: u32) -> *mut c_void;
        fn GetConsoleMode(h: *mut c_void, mode: *mut u32) -> i32;
        fn SetConsoleMode(h: *mut c_void, mode: u32) -> i32;
        fn SetConsoleOutputCP(cp: u32) -> i32;
    }
    #[link(name = "winmm")]
    extern "system" {
        fn timeBeginPeriod(ms: u32) -> u32;
    }
    pub fn init(vt: bool) {
        unsafe {
            timeBeginPeriod(1); // default sleep granularity is ~15 ms
            SetConsoleOutputCP(65001);
            if vt {
                let h = GetStdHandle(-11i32 as u32);
                let mut mode = 0u32;
                if GetConsoleMode(h, &mut mode) != 0 {
                    SetConsoleMode(h, mode | 0x0004); // ENABLE_VIRTUAL_TERMINAL_PROCESSING
                }
            }
        }
    }
}

/// Windows: 1 ms timer resolution, UTF-8 console, and (if `vt`) ANSI escape support.
pub fn init_platform(vt: bool) {
    #[cfg(windows)]
    win::init(vt);
    #[cfg(not(windows))]
    let _ = vt;
}

pub fn get_video_source(source: &str, output_path: &str) -> Result<String, String> {
    let source = source
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .to_string();

    if Path::new(&source).is_file() {
        println!("Playing local file: {source}");
        return Ok(source);
    }
    if Path::new(output_path).exists() {
        let _ = std::fs::remove_file(output_path);
    }

    println!("Downloading video from {source}...");
    let status = Command::new("yt-dlp")
        .args([
            "-f",
            "best[ext=mp4]/best",
            "-o",
            output_path,
            "--quiet",
            "--no-warnings",
            &source,
        ])
        .status()
        .map_err(|e| format!("could not run yt-dlp (is it installed and on PATH?): {e}"))?;
    if !status.success() {
        return Err(format!("yt-dlp failed ({status})"));
    }
    println!("Download complete!");
    Ok(output_path.to_string())
}

/// Returns (width, height, fps) of the first video stream.
pub fn probe(path: &str) -> Result<(usize, usize, f64), String> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height,r_frame_rate",
            "-of",
            "csv=p=0",
            path,
        ])
        .output()
        .map_err(|e| format!("could not run ffprobe (is ffmpeg installed and on PATH?): {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text
        .lines()
        .next()
        .ok_or("ffprobe returned no video stream")?;
    let parts: Vec<&str> = line.trim().split(',').collect();
    if parts.len() < 3 {
        return Err(format!("unexpected ffprobe output: {line}"));
    }
    let w: usize = parts[0].parse().map_err(|_| "bad width")?;
    let h: usize = parts[1].parse().map_err(|_| "bad height")?;
    let fps = match parts[2].split_once('/') {
        Some((n, d)) => {
            let (n, d): (f64, f64) = (n.parse().unwrap_or(0.0), d.parse().unwrap_or(1.0));
            if d != 0.0 {
                n / d
            } else {
                0.0
            }
        }
        None => parts[2].parse().unwrap_or(0.0),
    };
    Ok((w, h, if fps > 0.0 { fps } else { 30.0 }))
}

/// ffmpeg subprocess producing raw RGB frames on a pipe.
pub struct Decoder {
    child: Child,
    pipe: ChildStdout,
    pub vw: usize,
    pub vh: usize,
    pub fps: f64,
    pub buf: Vec<u8>,
}

impl Decoder {
    /// Frames wider than `max_width` are downscaled by ffmpeg once, up front.
    pub fn start(path: &str, max_width: usize) -> Result<Self, String> {
        let (sw, sh, fps) = probe(path)?;
        let (vw, vh) = if sw > max_width {
            (max_width, (sh * max_width / sw).max(1))
        } else {
            (sw, sh)
        };
        let mut child = Command::new("ffmpeg")
            .args([
                "-v",
                "quiet",
                "-i",
                path,
                "-an",
                "-vf",
                &format!("scale={vw}:{vh}:flags=fast_bilinear"),
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgb24",
                "-",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("could not run ffmpeg (is it installed and on PATH?): {e}"))?;
        let pipe = child.stdout.take().ok_or("no ffmpeg stdout")?;
        Ok(Decoder {
            child,
            pipe,
            vw,
            vh,
            fps,
            buf: vec![0; vw * vh * 3],
        })
    }

    /// Reads the next frame into `buf`; false at end of video.
    pub fn next_frame(&mut self) -> bool {
        self.pipe.read_exact(&mut self.buf).is_ok()
    }

    pub fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        self.stop();
    }
}

const AUDIO_CHUNK_FRAMES: usize = 1024;
const AUDIO_QUEUE_CHUNKS: usize = 8;
const AUDIO_PRIME_CHUNKS: usize = 4;
const AUDIO_START_UNSET: u64 = u64::MAX;

pub struct AudioPlayback {
    stream: Option<cpal::Stream>,
    origin: Instant,
    audible_start_ns: Arc<AtomicU64>,
    worker: Option<JoinHandle<()>>,
    worker_error: Arc<Mutex<Option<String>>>,
    stream_error: Arc<Mutex<Option<String>>>,
}

impl AudioPlayback {
    /// Prepare audio output and buffer its first samples without starting playback.
    pub fn prepare(path: &str) -> Result<Option<Self>, String> {
        let probe = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-select_streams",
                "a:0",
                "-show_entries",
                "stream=index",
                "-of",
                "csv=p=0",
                path,
            ])
            .output()
            .map_err(|e| format!("could not run ffprobe for audio: {e}"))?;
        if !probe.status.success() {
            return Err("ffprobe failed while checking the audio stream".into());
        }
        if String::from_utf8_lossy(&probe.stdout).trim().is_empty() {
            return Ok(None);
        }

        let device = cpal::default_host()
            .default_output_device()
            .ok_or("no default audio output device is available")?;
        let supported = device
            .default_output_config()
            .map_err(|e| format!("could not configure audio output: {e}"))?;
        let channels = supported.channels();
        let sample_rate = supported.sample_rate().0;
        if channels == 0 {
            return Err("audio output device reported zero channels".into());
        }

        let (sender, receiver) = mpsc::sync_channel(AUDIO_QUEUE_CHUNKS);
        let queued_chunks = Arc::new(AtomicUsize::new(0));
        let audible_start_ns = Arc::new(AtomicU64::new(AUDIO_START_UNSET));
        let worker_error = Arc::new(Mutex::new(None));
        let stream_error = Arc::new(Mutex::new(None));
        let origin = Instant::now();

        let config = supported.config();
        let stream = build_audio_stream(
            &device,
            &config,
            supported.sample_format(),
            receiver,
            queued_chunks.clone(),
            audible_start_ns.clone(),
            origin,
            stream_error.clone(),
        )?;

        let channel_count = channels.to_string();
        let output_rate = sample_rate.to_string();
        let mut child = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-i",
                path,
                "-map",
                "0:a:0",
                "-vn",
                "-ac",
                &channel_count,
                "-ar",
                &output_rate,
                "-acodec",
                "pcm_s16le",
                "-f",
                "s16le",
                "pipe:1",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("could not run ffmpeg for audio: {e}"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or("ffmpeg did not provide audio output")?;
        let child = Arc::new(Mutex::new(child));

        let producer_done = Arc::new(AtomicBool::new(false));
        let worker = {
            let queued_chunks = queued_chunks.clone();
            let producer_done = producer_done.clone();
            let worker_error = worker_error.clone();
            let child = child.clone();
            thread::spawn(move || {
                if let Err(error) =
                    pump_audio(child, stdout, sender, channels as usize, queued_chunks)
                {
                    *worker_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(error);
                }
                producer_done.store(true, Ordering::SeqCst);
            })
        };

        let prime_deadline = Instant::now() + Duration::from_secs(10);
        while queued_chunks.load(Ordering::SeqCst) < AUDIO_PRIME_CHUNKS
            && !producer_done.load(Ordering::SeqCst)
            && Instant::now() < prime_deadline
        {
            thread::sleep(Duration::from_millis(2));
        }
        if queued_chunks.load(Ordering::SeqCst) == 0 {
            drop(stream);
            let _ = child.lock().unwrap_or_else(|e| e.into_inner()).kill();
            let _ = worker.join();
            let error = worker_error
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            return Err(error.unwrap_or_else(|| "ffmpeg produced no audio samples".into()));
        }

        Ok(Some(Self {
            stream: Some(stream),
            origin,
            audible_start_ns,
            worker: Some(worker),
            worker_error,
            stream_error,
        }))
    }

    /// Start output after the first video frame is visible.
    pub fn play(&self) -> Result<(), String> {
        self.stream
            .as_ref()
            .ok_or("audio output stream is unavailable")?
            .play()
            .map_err(|e| format!("could not start audio output: {e}"))
    }

    /// Elapsed time at the audio device's predicted playback position.
    pub fn position_seconds(&self) -> Result<f64, String> {
        if let Some(error) = self
            .stream_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            return Err(format!("audio output failed: {error}"));
        }
        if let Some(error) = self
            .worker_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            return Err(error);
        }
        let start = self.audible_start_ns.load(Ordering::SeqCst);
        if start == AUDIO_START_UNSET {
            return Ok(0.0);
        }
        let elapsed_ns = self.origin.elapsed().as_nanos().min(u64::MAX as u128) as u64;
        Ok(elapsed_ns.saturating_sub(start) as f64 / 1_000_000_000.0)
    }
}

impl Drop for AudioPlayback {
    fn drop(&mut self) {
        self.stream.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn pump_audio(
    child: Arc<Mutex<Child>>,
    mut stdout: ChildStdout,
    sender: SyncSender<Vec<i16>>,
    channels: usize,
    queued_chunks: Arc<AtomicUsize>,
) -> Result<(), String> {
    let chunk_bytes = AUDIO_CHUNK_FRAMES * channels * 2;
    loop {
        let mut bytes = vec![0u8; chunk_bytes];
        let mut filled = 0;
        while filled < bytes.len() {
            match stdout.read(&mut bytes[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) => {
                    let mut child = child.lock().unwrap_or_else(|e| e.into_inner());
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("could not read decoded audio: {e}"));
                }
            }
        }
        let valid = filled - filled % (channels * 2);
        if valid == 0 {
            break;
        }
        let samples = bytes[..valid]
            .chunks_exact(2)
            .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        queued_chunks.fetch_add(1, Ordering::SeqCst);
        if sender.send(samples).is_err() {
            queued_chunks.fetch_sub(1, Ordering::SeqCst);
            let mut child = child.lock().unwrap_or_else(|e| e.into_inner());
            let _ = child.kill();
            let _ = child.wait();
            return Ok(());
        }
        if filled < chunk_bytes {
            break;
        }
    }
    let status = child
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .wait()
        .map_err(|e| format!("could not wait for audio decoder: {e}"))?;
    if !status.success() {
        return Err(format!("ffmpeg audio decoder failed ({status})"));
    }
    Ok(())
}

fn build_audio_stream(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    format: cpal::SampleFormat,
    receiver: Receiver<Vec<i16>>,
    queued_chunks: Arc<AtomicUsize>,
    audible_start_ns: Arc<AtomicU64>,
    origin: Instant,
    stream_error: Arc<Mutex<Option<String>>>,
) -> Result<cpal::Stream, String> {
    match format {
        cpal::SampleFormat::F32 => build_audio_stream_typed::<f32>(
            device,
            config,
            receiver,
            queued_chunks,
            audible_start_ns,
            origin,
            stream_error,
        ),
        cpal::SampleFormat::I16 => build_audio_stream_typed::<i16>(
            device,
            config,
            receiver,
            queued_chunks,
            audible_start_ns,
            origin,
            stream_error,
        ),
        cpal::SampleFormat::U16 => build_audio_stream_typed::<u16>(
            device,
            config,
            receiver,
            queued_chunks,
            audible_start_ns,
            origin,
            stream_error,
        ),
        _ => Err(format!(
            "unsupported audio output sample format: {format:?}"
        )),
    }
}

fn build_audio_stream_typed<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    receiver: Receiver<Vec<i16>>,
    queued_chunks: Arc<AtomicUsize>,
    audible_start_ns: Arc<AtomicU64>,
    origin: Instant,
    stream_error: Arc<Mutex<Option<String>>>,
) -> Result<cpal::Stream, String>
where
    T: cpal::SizedSample + cpal::FromSample<i16>,
{
    let mut current = Vec::new();
    let mut offset = 0;
    device
        .build_output_stream(
            config,
            move |output: &mut [T], info| {
                let timestamp = info.timestamp();
                for sample in output {
                    if offset == current.len() {
                        match receiver.try_recv() {
                            Ok(chunk) => {
                                queued_chunks.fetch_sub(1, Ordering::SeqCst);
                                current = chunk;
                                offset = 0;
                                if audible_start_ns.load(Ordering::SeqCst) == AUDIO_START_UNSET {
                                    let delay = timestamp
                                        .playback
                                        .duration_since(&timestamp.callback)
                                        .unwrap_or_default();
                                    let start_ns = origin
                                        .elapsed()
                                        .saturating_add(delay)
                                        .as_nanos()
                                        .min(u64::MAX as u128)
                                        as u64;
                                    let _ = audible_start_ns.compare_exchange(
                                        AUDIO_START_UNSET,
                                        start_ns,
                                        Ordering::SeqCst,
                                        Ordering::SeqCst,
                                    );
                                }
                            }
                            Err(_) => {
                                *sample = T::from_sample(0i16);
                                continue;
                            }
                        }
                    }
                    *sample = T::from_sample(current[offset]);
                    offset += 1;
                }
            },
            move |error| {
                *stream_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(error.to_string());
            },
            None,
        )
        .map_err(|e| format!("could not create audio output stream: {e}"))
}

/// Turn an RGB frame (vw x vh) into a gw x gh grid of cells (nearest-neighbour),
/// letterboxed to keep the video's aspect ratio if requested.
/// `mask` quantises colour channels (0xFF = exact).
#[allow(clippy::too_many_arguments)]
pub fn build_cells(
    frame: &[u8],
    vw: usize,
    vh: usize,
    gw: usize,
    gh: usize,
    keep_aspect: bool,
    style: &Style,
    color: bool,
    mask: u8,
    cells: &mut Vec<Cell>,
) {
    cells.clear();
    cells.resize(gw * gh, 0);
    let num_shades = (style.shades.len() - 1) as u32;

    let (new_w, new_h, xo, yo) = if keep_aspect {
        let target = (vw as f64 / vh as f64) / style.char_aspect();
        let (nw, nh) = if gw as f64 / gh as f64 > target {
            (((gh as f64 * target) as usize).max(1), gh)
        } else {
            (gw, ((gw as f64 / target) as usize).max(1))
        };
        (nw, nh, (gw - nw) / 2, (gh - nh) / 2)
    } else {
        (gw, gh, 0, 0)
    };

    let sx_off: Vec<usize> = (0..new_w)
        .map(|x| (x * vw / new_w).min(vw - 1) * 3)
        .collect();

    // fills destination rows y0.. (rows.len() is a multiple of gw)
    let fill = |y0: usize, rows: &mut [Cell]| {
        for (i, row_cells) in rows.chunks_mut(gw).enumerate() {
            let y = y0 + i;
            if y < yo || y >= yo + new_h {
                continue;
            }
            let row = &frame[(((y - yo) * vh / new_h).min(vh - 1)) * vw * 3..];
            for (d, &off) in row_cells[xo..xo + new_w].iter_mut().zip(&sx_off) {
                let (r, g, b) = (row[off] as u32, row[off + 1] as u32, row[off + 2] as u32);
                let gray = (299 * r + 587 * g + 114 * b) / 1000;
                let idx = (gray * num_shades + 127) / 255;
                let rgb = if color && idx != 0 {
                    (((r as u8 & mask) as u32) << 16)
                        | (((g as u8 & mask) as u32) << 8)
                        | (b as u8 & mask) as u32
                } else {
                    0
                };
                *d = (idx << 24) | rgb;
            }
        }
    };

    let threads = worker_threads(gw * gh);
    if threads <= 1 {
        fill(0, cells);
    } else {
        let band = gh.div_ceil(threads).max(1);
        std::thread::scope(|sc| {
            for (bi, chunk) in cells.chunks_mut(band * gw).enumerate() {
                let fill = &fill;
                sc.spawn(move || fill(bi * band, chunk));
            }
        });
    }
}

/// How many threads are worth using for `work` items (1 for small jobs, where
/// thread start-up would cost more than it saves).
pub fn worker_threads(work: usize) -> usize {
    // ASCII_THREADS=n forces a thread count (used for testing)
    if let Some(n) = std::env::var("ASCII_THREADS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
    {
        return n.max(1);
    }
    if work < 40_000 {
        return 1;
    }
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(8)
}

#[cfg(feature = "gui")]
pub mod raster;
