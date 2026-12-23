//! Synced lyrics in Horizon: a HUD block, a now-playing widget and lyrics floating in the world.
//!
//! Reading the media player and downloading lyrics is done by the helper
//! (`lyrics-desktop --feed`, see this repo's crates/). It prints one line a
//! moment (see `Frame::parse`) and takes commands on stdin; this mod starts it
//! and draws. So the mod needs nothing but std.

use mod_api::client::hud_layout::PoseOp;
use mod_api::text::TextStyle;
use mod_api::{
    ClientHost, ClientTickPostEvent, CommandEvent, DrawContext, Flow, GuiDraw, GuiRenderPostEvent, Hooks,
    Identifier, Registrar, RegistrationContext, ScreenMouseButtonPressedPreEvent, ScreenMouseDraggedPreEvent,
    ScreenMouseScrolledPreEvent, ScreenRenderPostEvent, SettingSpec, Text,
};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const WHITE: u32 = 0xFFFF_FFFF;
const DIM: u32 = 0xFFA0_A0A0;
const BG: u32 = 0x8000_0000;
const ANIM_SECS: f32 = 0.3;
const EXIT_SECS: f32 = 0.4;
const MOD_ID: &str = "achernar_lyrics";
/// Top left of the widget while it is being dragged in the editor.
/// Side offset (-1..1) of the last line spawned in the world, so two lines never come in the same place.
static LAST_SIDE: AtomicU32 = AtomicU32::new(0);
static DRAG: Mutex<Option<[f32; 2]>> = Mutex::new(None);
/// GUI size of the last frame the HUD drew (the mouse hooks have no draw context).
static GUI_SIZE: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];
fn gui_size() -> [f32; 2] {
    [f32::from_bits(GUI_SIZE[0].load(Ordering::Relaxed)), f32::from_bits(GUI_SIZE[1].load(Ordering::Relaxed))]
}
const COVER_SPRITE: &str = "achernar_lyrics:cover";
static COVER_MADE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

// ---------------------------------------------------------------- helper link

#[derive(Clone, Default)]
struct Frame {
    playing: bool,
    pos: u64,
    dur: u64,
    title: String,
    artist: String,
    /// Why there are no lyric lines; empty when there are.
    status: String,
    /// Time span of `cur`; `cur` is empty in an instrumental gap.
    start: u64,
    end: u64,
    prev: String,
    cur: String,
    next: String,
}

impl Frame {
    /// `2 \t playing \t pos \t dur \t title \t artist \t status \t start \t end \t prev \t cur \t next`
    fn parse(line: &str) -> Option<Frame> {
        let mut p = line.split('\t');
        if p.next()? != "2" {
            return None;
        }
        let mut s = || p.next().unwrap_or("").to_owned();
        let num = |v: String| v.parse().unwrap_or(0);
        Some(Frame {
            playing: s() == "1",
            pos: num(s()),
            dur: num(s()),
            title: s(),
            artist: s(),
            status: s(),
            start: num(s()),
            end: num(s()),
            prev: s(),
            cur: s(),
            next: s(),
        })
    }

    /// Where the song is now: the helper's position plus the time since it said so.
    fn now(&self, at: Instant) -> u64 {
        let pos = self.pos + if self.playing { at.elapsed().as_millis() as u64 } else { 0 };
        if self.dur > 0 { pos.min(self.dur) } else { pos }
    }
}

struct State {
    frame: Frame,
    at: Instant,
    /// When the lyric line last changed, for the entrance animation.
    changed: Instant,
    notice: Option<(String, Instant)>,
    /// Where the current line floats in the world; set when it changes.
    anchor: Option<[f64; 3]>,
    flip: bool,
    /// The line that was up before the current one, for its exit animation.
    left: String,
    /// How many lines have been sung, for "rainbow by line".
    line_no: u64,
    /// A cover waiting for `client_tick_post` to upload it (empty: no cover).
    cover_pending: Option<(u32, u32, Vec<u8>)>,
    cover: Option<(u32, u32)>,
    /// World-lyrics motion: the camera last frame, its smoothed speed (blocks/s), the eye height the
    /// anchor was set at, an unfinished teleport glide, the smoothed screen spot, and the lead used.
    last_cam: [f64; 3],
    last_ms: u64,
    speed: f64,
    ref_y: f64,
    glide: [f64; 3],
    smooth: Option<(f32, f32)>,
    spawn_cam: [f64; 3],
    lead: f64,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static STDIN: Mutex<Option<ChildStdin>> = Mutex::new(None);
static STARTED: OnceLock<()> = OnceLock::new();
/// What the helper was last told, so a changed slider is sent once.
static SENT_OFFSET: AtomicI64 = AtomicI64::new(i64::MIN);
/// Added to the slider by `/lyrics offset +100`.
static OFFSET_DELTA: AtomicI64 = AtomicI64::new(0);

fn helper_path() -> PathBuf {
    let appdata = std::env::var_os("APPDATA").unwrap_or_default();
    PathBuf::from(appdata).join("achernar").join("AchernarLyrics").join("lyrics-desktop.exe")
}

fn notice(text: impl Into<String>) {
    if let Some(s) = STATE.lock().unwrap().as_mut() {
        s.notice = Some((text.into(), Instant::now()));
    }
}

fn tell_helper(command: &str) {
    if let Some(stdin) = STDIN.lock().unwrap().as_mut() {
        let _ = writeln!(stdin, "{command}").and_then(|_| stdin.flush());
    }
}

/// `W \t H \t hex RGBA`; empty hex means the player has no cover.
fn set_cover(img: &str) {
    let mut p = img.split('\t');
    let (w, h) = (p.next().and_then(|v| v.parse().ok()), p.next().and_then(|v| v.parse().ok()));
    let hex = p.next().unwrap_or("");
    let (Some(w), Some(h)) = (w, h) else { return };
    let rgba: Vec<u8> = (0..hex.len() / 2).filter_map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()).collect();
    if let Some(s) = STATE.lock().unwrap().as_mut() {
        s.cover_pending = Some((w, h, rgba));
    }
}

/// The most colourful average of the cover, brightened, for the "album" colour.
fn album_colour(rgba: &[u8]) -> u32 {
    let (mut r, mut g, mut b, mut total) = (0f32, 0f32, 0f32, 0f32);
    for px in rgba.chunks_exact(4) {
        let (pr, pg, pb) = (px[0] as f32, px[1] as f32, px[2] as f32);
        let weight = 1.0 + (pr.max(pg).max(pb) - pr.min(pg).min(pb)).powi(2) / 64.0;
        (r, g, b, total) = (r + pr * weight, g + pg * weight, b + pb * weight, total + weight);
    }
    let boost = |v: f32| ((v / total.max(1.0)) * 1.25).clamp(90.0, 255.0) as u32;
    0xFF00_0000 | boost(r) << 16 | boost(g) << 8 | boost(b)
}
static ALBUM: AtomicU32 = AtomicU32::new(WHITE);

fn set_frame(frame: Frame) {
    let now = Instant::now();
    let mut guard = STATE.lock().unwrap();
    let state = guard.get_or_insert_with(|| State {
        frame: Frame::default(),
        at: now,
        changed: now,
        notice: None,
        anchor: None,
        flip: false,
        left: String::new(),
        line_no: 0,
        cover_pending: None,
        cover: None,
        last_cam: [0.0; 3],
        last_ms: 0,
        speed: 0.0,
        ref_y: 0.0,
        glide: [0.0; 3],
        smooth: None,
        spawn_cam: [0.0; 3],
        lead: 0.0,
    });
    if (frame.cur.as_str(), frame.start, &frame.title) != (state.frame.cur.as_str(), state.frame.start, &state.frame.title) {
        state.left = std::mem::take(&mut state.frame.cur);
        state.line_no += 1;
        state.changed = now;
        state.anchor = None;
        state.flip = !state.flip;
    }
    state.frame = frame;
    state.at = now;
}

/// Runs the helper and copies its output in. It quits by itself once the game
/// is gone, because writing to the closed pipe fails.
fn run_helper() {
    let path = helper_path();
    let mut command = Command::new(&path);
    command.arg("--feed").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => return set_frame(Frame { status: format!("cannot start {} ({e})", path.display()), ..Frame::default() }),
    };
    *STDIN.lock().unwrap() = child.stdin.take();
    SENT_OFFSET.store(i64::MIN, Ordering::Relaxed);
    if let Some(stdout) = child.stdout.take() {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some(text) = line.strip_prefix("msg\t") {
                notice(text);
            } else if let Some(img) = line.strip_prefix("img\t") {
                set_cover(img);
            } else if let Some(frame) = Frame::parse(&line) {
                set_frame(frame);
            }
        }
    }
    let _ = child.wait();
    *STDIN.lock().unwrap() = None;
    set_frame(Frame { status: "helper stopped, restart the game".into(), ..Frame::default() });
}

// -------------------------------------------------------------------- drawing

fn alpha(color: u32, a: f32) -> u32 {
    let a = ((color >> 24) as f32 * a.clamp(0.0, 1.0)) as u32;
    (a << 24) | (color & 0x00FF_FFFF)
}

fn rainbow(millis: u64) -> u32 {
    let h = (millis % 4000) as f32 / 4000.0 * 6.0;
    let x = ((1.0 - (h % 2.0 - 1.0).abs()) * 255.0) as u32;
    let (r, g, b) = match h as u32 {
        0 => (255, x, 0),
        1 => (x, 255, 0),
        2 => (0, 255, x),
        3 => (0, x, 255),
        4 => (x, 0, 255),
        _ => (255, 0, x),
    };
    0xFF00_0000 | (r << 16) | (g << 8) | b
}

fn mix(a: u32, b: u32, t: f32) -> u32 {
    let ch = |s: u32| {
        let (x, y) = (((a >> s) & 255) as f32, ((b >> s) & 255) as f32);
        (x + (y - x) * t.clamp(0.0, 1.0)) as u32
    };
    0xFF00_0000 | ch(16) << 16 | ch(8) << 8 | ch(0)
}

#[derive(Clone, Copy)]
struct Fmt {
    bold: bool,
    shadow: bool,
    glow: bool,
    /// 0 plain, 1 outline, 2 neon, 3 embossed, 4 retro (hard offset shadow).
    look: u32,
}

/// Device pixels per GUI pixel, kept from the last HUD frame: text lands on whole pixels only if it is drawn at a multiple of 1/this.
static GUI_SCALE: AtomicU32 = AtomicU32::new(1);
/// Crisp text: snap scale and position to whole device pixels (a fractional scale smears the bitmap font).
static CRISP: AtomicU32 = AtomicU32::new(1);
fn snap(v: f32) -> f32 {
    let g = GUI_SCALE.load(Ordering::Relaxed).max(1) as f32;
    if CRISP.load(Ordering::Relaxed) == 0 { v } else { (v * g).round() / g }
}

/// Per-part effect: `[dx, dy, alpha multiplier]` for part `i`.
type Fx<'a> = &'a dyn Fn(usize) -> [f32; 3];

/// A row of text centred on `cx`, drawn in coloured parts at `scale` (`xs` squeezes it sideways).
#[allow(clippy::too_many_arguments)]
fn put_fx<S: AsRef<str>>(b: &mut dyn DrawContext, parts: &[(S, u32)], cx: f32, y: f32, scale: f32, xs: f32, bg: u32, fmt: Fmt, fx: Fx) {
    let mut style = TextStyle::default();
    style.bold = Some(fmt.bold);
    let w: f32 = parts.iter().map(|p| b.text_width(p.0.as_ref())).sum();
    let g = GUI_SCALE.load(Ordering::Relaxed).max(1) as f32;
    // Never below one device pixel per texel, and on a whole device pixel.
    let scale = if CRISP.load(Ordering::Relaxed) == 0 { scale } else { ((scale * g).round().max(1.0)) / g };
    let (cx, y) = (snap(cx), snap(y));
    let mut ops = vec![GuiDraw::Push(vec![PoseOp::Translate(cx, y), PoseOp::Scale(scale * xs, scale)])];
    if bg >> 24 != 0 {
        ops.push(GuiDraw::Fill { x0: (-w / 2.0 - 4.0) as i32, y0: -3, x1: (w / 2.0 + 4.0) as i32, y1: 10, color: bg });
    }
    let mut x = -w / 2.0;
    for (i, (text, color)) in parts.iter().enumerate() {
        let text = text.as_ref();
        let [dx, dy, a] = fx(i);
        let color = alpha(*color, a);
        let mut copy = |ox: f32, oy: f32, c: u32| {
            ops.push(GuiDraw::Text {
                text: Text::literal(text).with_style(style.clone()),
                x: (x + dx + ox).round() as i32,
                y: (dy + oy).round() as i32,
                color: c,
                shadow: false,
            });
        };
        let dark = alpha(0xFF00_0000, a);
        if fmt.glow {
            for (gx, gy) in [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0)] {
                copy(gx, gy, alpha(color, 0.3));
            }
        }
        match fmt.look {
            1 => {
                for (ox, oy) in [(-1.0, -1.0), (0.0, -1.0), (1.0, -1.0), (-1.0, 0.0), (1.0, 0.0), (-1.0, 1.0), (0.0, 1.0), (1.0, 1.0)] {
                    copy(ox, oy, dark);
                }
            }
            2 => {
                for (ox, oy) in [(-2.0, 0.0), (2.0, 0.0), (0.0, -2.0), (0.0, 2.0)] {
                    copy(ox, oy, alpha(color, 0.18));
                }
                for (ox, oy) in [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0)] {
                    copy(ox, oy, alpha(color, 0.4));
                }
            }
            3 => {
                copy(1.0, 1.0, dark);
                copy(-1.0, -1.0, alpha(0xFFFF_FFFF, a * 0.5));
            }
            4 => {
                copy(2.0, 2.0, alpha(0xFF30_3030, a));
                copy(1.0, 1.0, alpha(0xFF30_3030, a));
            }
            _ => {}
        }
        ops.push(GuiDraw::Text {
            text: Text::literal(text).with_style(style.clone()),
            x: (x + dx).round() as i32,
            y: dy.round() as i32,
            color,
            shadow: fmt.shadow && fmt.look == 0,
        });
        x += b.text_width(text);
    }
    ops.push(GuiDraw::Pop);
    let _ = b.gui_paint(&ops);
}

fn put<S: AsRef<str>>(b: &mut dyn DrawContext, parts: &[(S, u32)], cx: f32, y: f32, scale: f32, bg: u32, fmt: Fmt) {
    put_fx(b, parts, cx, y, scale, 1.0, bg, fmt, &|_| [0.0, 0.0, 1.0]);
}

/// `n` squares, the first `filled` in `color`: the countdown through a long gap.
fn dots(b: &mut dyn DrawContext, n: usize, filled: usize, color: u32, cx: f32, y: f32, scale: f32) {
    let mut ops = vec![GuiDraw::Push(vec![PoseOp::Translate(cx, y), PoseOp::Scale(scale, scale)])];
    for i in 0..n {
        let x = (i as f32 - n as f32 / 2.0) as i32 * 9;
        let c = if i < filled { color } else { alpha(DIM, 0.5) };
        ops.push(GuiDraw::Fill { x0: x, y0: 2, x1: x + 5, y1: 7, color: c });
    }
    ops.push(GuiDraw::Pop);
    let _ = b.gui_paint(&ops);
}

/// A few twinkling plus-shaped sparks over a line `w` pixels wide.
fn sparkle(b: &mut dyn DrawContext, cx: f32, y: f32, w: f32, scale: f32, t: f32) {
    let mut ops = vec![GuiDraw::Push(vec![PoseOp::Translate(cx, y), PoseOp::Scale(scale, scale)])];
    for k in 0..5 {
        let phase = t * 1.3 + k as f32 * 1.7;
        let a = (phase.sin() * 0.5 + 0.5).powi(3);
        let seed = (phase / std::f32::consts::TAU).floor() + k as f32 * 7.0;
        let (rx, ry) = (hash(seed as usize, 1.0), hash(seed as usize, 2.0));
        let (x, yy) = (((rx - 0.5) * w) as i32, (ry * 8.0) as i32 - 1);
        let c = alpha(WHITE, a);
        ops.push(GuiDraw::Fill { x0: x - 2, y0: yy, x1: x + 3, y1: yy + 1, color: c });
        ops.push(GuiDraw::Fill { x0: x, y0: yy - 2, x1: x + 1, y1: yy + 3, color: c });
    }
    ops.push(GuiDraw::Pop);
    let _ = b.gui_paint(&ops);
}

/// Cheap repeatable noise in 0..1.
fn hash(i: usize, t: f32) -> f32 {
    ((i as f32 * 12.9898 + t * 78.233).sin() * 43758.547).fract().abs()
}

fn prefix(s: &str, chars: usize) -> (&str, &str) {
    let at = s.char_indices().nth(chars).map_or(s.len(), |(i, _)| i);
    s.split_at(at)
}

fn fit(b: &dyn DrawContext, s: &str, max: f32) -> String {
    let mut out = s.to_owned();
    while b.text_width(&out) > max && out.pop().is_some() {}
    if out.len() < s.len() { out + "..." } else { out }
}

fn clock(ms: u64) -> String {
    format!("{}:{:02}", ms / 60_000, ms / 1000 % 60)
}

/// Greedy word wrap to `max` screen pixels at `scale`; no limit when `max` is 0.
fn wrap(b: &dyn DrawContext, text: &str, max: f32, scale: f32) -> Vec<String> {
    if max <= 0.0 {
        return vec![text.to_owned()];
    }
    let mut rows: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        match rows.last_mut() {
            Some(row) if b.text_width(&format!("{row} {word}")) * scale <= max => {
                row.push(' ');
                row.push_str(word);
            }
            _ => rows.push(word.to_owned()),
        }
    }
    if rows.is_empty() { vec![String::new()] } else { rows }
}

/// Everything the settings (and the chosen preset) say about how to draw.
struct Style {
    mode: u32,
    c1: u32,
    c2: u32,
    millis: u64,
    scale: f32,
    enter: u32,
    exit: u32,
    idle: u32,
    motion_speed: f32,
    motion_size: f32,
    typewriter_speed: f32,
    layout: u32,
    typewriter_sync: bool,
    karaoke: bool,
    countdown: bool,
    preview: bool,
    previous: bool,
    upper: bool,
    sparkle: bool,
    fmt: Fmt,
    bg: u32,
}

impl Style {
    /// Colour of character `i` of `n` in line number `line`.
    fn tint(&self, i: usize, n: usize, line: u64) -> u32 {
        let t = if n > 1 { i as f32 / (n - 1) as f32 } else { 0.0 };
        match self.mode {
            1 => mix(self.c1, self.c2, t),
            2 => rainbow(self.millis + i as u64 * 140),
            3 => rainbow(line * 700),
            4 => ALBUM.load(Ordering::Relaxed),
            _ => self.c1,
        }
    }

    /// `text` split into runs of one colour: one run for a solid colour, one per letter when the
    /// colour varies along the line or `split` asks for letters to move on their own.
    fn paint(&self, text: &str, from: usize, total: usize, line: u64, fade: f32, split: bool) -> Vec<(String, u32)> {
        if !split && matches!(self.mode, 0 | 3 | 4) {
            return vec![(text.to_owned(), alpha(self.tint(0, 1, line), fade))];
        }
        text.chars()
            .enumerate()
            .map(|(i, c)| (c.to_string(), alpha(self.tint(from + i, total, line), fade)))
            .collect()
    }

    /// Letters move on their own for these.
    fn per_char(&self) -> bool {
        matches!(self.idle, 1..=3) || self.enter == 7
    }

    /// Idle motion of the whole line: `(dx, dy, scale factor)`.
    fn line_motion(&self) -> (f32, f32, f32) {
        let t = self.millis as f32 / 1000.0 * self.motion_speed;
        let z = self.motion_size;
        match self.idle {
            4 => (0.0, 0.0, 1.0 + (t * 2.0).sin() * 0.06 * z),
            5 => (0.0, (t * 1.5).sin() * 2.0 * z, 1.0),
            6 => ((t * 1.5).sin() * 3.0 * z, 0.0, 1.0),
            _ => (0.0, 0.0, 1.0),
        }
    }

    /// Idle motion of letter `i`: `(dx, dy)`.
    fn letter_motion(&self, i: usize) -> (f32, f32) {
        let t = self.millis as f32 / 1000.0 * self.motion_speed;
        let z = self.motion_size;
        match self.idle {
            1 => (0.0, (t * 3.0 + i as f32 * 0.5).sin() * 2.0 * z),
            2 => (0.0, -(t * 4.0 + i as f32 * 0.6).sin().abs() * 3.0 * z),
            3 => {
                let step = (t * 20.0).floor();
                ((hash(i, step) - 0.5) * 2.0 * z, (hash(i, step + 0.5) - 0.5) * 2.0 * z)
            }
            _ => (0.0, 0.0),
        }
    }
}

fn style(host: &dyn ClientHost) -> Style {
    let on = |k: &str, d| host.setting_bool(k).unwrap_or(d);
    let pick = |k: &str, d| host.setting_choice(k).unwrap_or(d);
    let num = |k: &str, d: f64| host.setting_f64(k).unwrap_or(d) as f32;
    let rgb = |k: &str, d| 0xFF00_0000 | host.setting_color(k).unwrap_or(d);
    let mut s = Style {
        mode: pick("color_mode", 0),
        c1: rgb("custom_color", 0xFFFFFF),
        c2: rgb("custom_color2", 0xFF55FF),
        millis: host.millis(),
        scale: num("text_size", 1.0),
        enter: pick("animation", 1),
        exit: pick("exit_animation", 1),
        idle: pick("idle", 0),
        motion_speed: num("motion_speed", 1.0),
        motion_size: num("motion_size", 1.0),
        typewriter_speed: num("typewriter_speed", 30.0),
        layout: pick("layout", 0),
        typewriter_sync: on("typewriter_sync", false),
        karaoke: on("karaoke", true),
        countdown: on("countdown", true),
        preview: on("preview", true),
        previous: on("previous", true),
        upper: on("uppercase", false),
        sparkle: on("sparkle", false),
        fmt: Fmt { bold: on("bold", false), shadow: on("shadow", true), glow: on("glow", false), look: host.setting_choice("text_look").unwrap_or(1) },
        bg: if on("background", true) { BG } else { 0 },
    };
    // Presets: (colour mode, c1, c2, enter, exit, karaoke, bold, upper, shadow, background)
    let p = match pick("preset", 0) {
        1 => Some((0, 0xFFFFFF, 0xFFFFFF, 1, 1, false, false, false, true, true)),
        2 => Some((1, 0x55FFFF, 0xFF55FF, 5, 1, false, true, false, true, false)),
        3 => Some((2, 0xFFFFFF, 0xFFFFFF, 5, 4, false, true, true, true, false)),
        4 => Some((2, 0xFFFFFF, 0xFFFFFF, 2, 2, true, false, false, true, true)),
        5 => Some((0, 0xFFFFFF, 0xFFFFFF, 1, 1, true, false, false, true, true)),
        6 => Some((1, 0xFFAA00, 0xFF5555, 2, 1, true, false, false, true, false)),
        7 => Some((0, 0x55FF55, 0x55FF55, 4, 5, false, true, true, false, true)),
        8 => Some((0, 0xFFD27F, 0xFFD27F, 1, 1, false, false, false, true, false)),
        9 => Some((1, 0xFFAAFF, 0x55FFFF, 1, 1, true, false, false, true, false)),
        10 => Some((0, 0xFFFFFF, 0xFFFFFF, 5, 3, false, true, true, true, false)),
        _ => None,
    };
    if let Some((mode, c1, c2, enter, exit, karaoke, bold, upper, shadow, bg)) = p {
        s.mode = mode;
        (s.c1, s.c2) = (0xFF00_0000 | c1, 0xFF00_0000 | c2);
        (s.enter, s.exit, s.karaoke) = (enter, exit, karaoke);
        s.upper = upper;
        s.fmt = Fmt { bold, shadow, glow: s.fmt.glow, look: s.fmt.look };
        s.bg = if bg { BG } else { 0 };
    }
    s
}

fn case(s: &Style, text: &str) -> String {
    if s.upper { text.to_uppercase() } else { text.to_owned() }
}

/// The line that just left, animated out by `sty.exit`.
#[allow(clippy::too_many_arguments)]
fn leaving(b: &mut dyn DrawContext, st: &State, sty: &Style, cx: f32, y: f32, scale: f32, xs: f32) {
    let e = ((st.changed.elapsed().as_secs_f32()) / EXIT_SECS).min(1.0);
    let left = case(sty, &st.left);
    let n = left.chars().count();
    let (mut text, mut dy, mut dx, mut a, mut sc) = (left.as_str(), 0.0, 0.0, 1.0 - e, 1.0);
    match sty.exit {
        2 => dy = e * 10.0,
        3 => dy = -e * 10.0,
        4 => sc = 1.0 - e * 0.5,
        5 => {
            text = prefix(text, (n as f32 * (1.0 - e)) as usize).0;
            a = 1.0;
        }
        6 => {
            let words: Vec<&str> = left.split_whitespace().collect();
            let keep = (words.len() as f32 * (1.0 - e)).ceil() as usize;
            let len = words.iter().take(keep).map(|w| w.len()).sum::<usize>() + keep.saturating_sub(1);
            text = &left[..len.min(left.len())];
            a = 1.0;
        }
        8 => (dx, dy) = (e * 14.0, -e * 4.0),
        _ => {}
    }
    let wave = sty.exit == 7;
    let parts = sty.paint(text, 0, n, st.line_no.saturating_sub(1), if wave { 1.0 } else { a }, wave);
    let fx = |i: usize| -> [f32; 3] {
        if wave {
            let ei = (e * 1.5 - i as f32 * 0.04).clamp(0.0, 1.0);
            [0.0, -ei * 10.0, 1.0 - ei]
        } else {
            [dx, dy, 1.0]
        }
    };
    put_fx(b, &parts, cx, y, scale * sc, xs, alpha(sty.bg, a), sty.fmt, &fx);
}

/// prev / current / next rows around `(cx, y)`, `row` pixels apart. `max_w` wraps the current line.
#[allow(clippy::too_many_arguments)]
fn rows(b: &mut dyn DrawContext, st: &State, pos: u64, sty: &Style, cx: f32, y: f32, row: f32, scale: f32, xs: f32, max_w: f32) {
    let f = &st.frame;
    let since = st.changed.elapsed().as_secs_f32();
    let ease = 1.0 - (1.0 - (since / ANIM_SECS).min(1.0)).powi(2);
    let span = (f.end.saturating_sub(f.start)).max(1) as f32;
    let progress = (pos.saturating_sub(f.start) as f32 / span).clamp(0.0, 1.0);
    let one_line = sty.layout == 1;

    if !st.left.is_empty() && since < EXIT_SECS && sty.exit != 0 {
        leaving(b, st, sty, cx, y, scale, xs);
    }
    if sty.previous && !one_line && !f.prev.is_empty() && sty.layout != 2 {
        put_fx(b, &[(case(sty, &f.prev), alpha(DIM, 0.8))], cx, y - row, scale * 0.85, xs, 0, sty.fmt, &|_| [0.0, 0.0, 1.0]);
    }

    let mut below = y + row;
    if f.cur.is_empty() {
        let left = f.end.saturating_sub(pos);
        if sty.countdown && left > 3000 && f.end > f.start {
            let prog = pos.saturating_sub(f.start) as f32 / (f.end - f.start) as f32;
            dots(b, 5, (prog * 5.0).ceil() as usize, sty.tint(0, 1, st.line_no), cx, y, scale);
        } else {
            put(b, &[("\u{266A}", alpha(DIM, 0.9))], cx, y, scale, sty.bg, sty.fmt);
        }
    } else {
        let text = case(sty, &f.cur);
        let total = text.chars().count();
        let fade = if sty.enter == 0 || sty.enter == 7 { 1.0 } else { ease };
        let (mut lift, mut sc) = (0.0, scale);
        let mut shown = text.as_str();
        let (mut word_scale, word);
        match sty.enter {
            2 => lift = (1.0 - ease) * 8.0,
            3 => lift = -(1.0 - ease) * 8.0,
            4 => {
                // However slow the setting, the line is typed before the next one starts.
                let need = total as f32 / (0.8 * (span / 1000.0)).max(0.2);
                let typed = if sty.typewriter_sync { total as f32 * (progress / 0.85).min(1.0) } else { since * sty.typewriter_speed.max(need) };
                shown = prefix(shown, typed as usize).0;
            }
            5 => sc = scale * (0.6 + 0.4 * ease),
            6 => {
                let n = text.split_whitespace().count().max(1);
                let k = ((progress / 0.85).min(1.0) * n as f32).ceil() as usize;
                let at = text.split_whitespace().take(k).map(str::len).sum::<usize>() + k.saturating_sub(1);
                shown = &text[..at.min(text.len())];
                // A small bounce as each new word lands.
                let within = (progress / 0.85 * n as f32).fract();
                sc = scale * (1.0 + (1.0 - within).powi(3) * 0.12);
            }
            _ => {}
        }
        word_scale = 1.0;
        if sty.layout == 2 {
            let words: Vec<&str> = text.split_whitespace().collect();
            let k = ((progress * words.len() as f32) as usize).min(words.len().saturating_sub(1));
            word = words.get(k).copied().unwrap_or("").to_owned();
            shown = &word;
            word_scale = 2.2 - (progress * words.len() as f32).fract() * 0.4;
        }
        let (idle_dx, idle_dy, pulse) = sty.line_motion();
        let per_char = sty.per_char();
        let sung_total = (shown.chars().count() as f32 * progress) as usize;
        let lines = if sty.layout == 2 { vec![shown.to_owned()] } else { wrap(b, shown, max_w, sc * word_scale * pulse) };
        let mut offset = 0;
        let mut widest = 0.0f32;
        for (k, line) in lines.iter().enumerate() {
            let len = line.chars().count();
            let parts = if sty.karaoke && sty.layout != 2 {
                let (sung, rest) = prefix(line, sung_total.saturating_sub(offset).min(len));
                let mut parts = sty.paint(sung, offset, total, st.line_no, fade, per_char);
                parts.extend(sty.paint(rest, offset + sung.chars().count(), total, st.line_no, fade, per_char).into_iter().map(|(t, _)| (t, alpha(0xFFB4_B4B4, fade))));
                parts
            } else {
                sty.paint(line, offset, if sty.layout == 2 { len } else { total }, st.line_no, fade, per_char)
            };
            let wait = since;
            let fx = |i: usize| -> [f32; 3] {
                let (mut dx, mut dy, mut a) = (idle_dx, idle_dy + lift, 1.0);
                if per_char {
                    let (mx, my) = sty.letter_motion(i);
                    (dx, dy) = (dx + mx, dy + my);
                    if sty.enter == 7 {
                        let ei = ((wait - i as f32 * 0.03) / 0.25).clamp(0.0, 1.0);
                        a = ei;
                        dy += (1.0 - ei) * 6.0;
                    }
                }
                [dx, dy, a]
            };
            let ry = y + k as f32 * row;
            let w = parts.iter().map(|p| b.text_width(&p.0)).sum::<f32>();
            widest = widest.max(w);
            put_fx(b, &parts, cx, ry, sc * word_scale * pulse, xs, alpha(sty.bg, fade), sty.fmt, &fx);
            below = ry + row;
            offset += len + 1;
        }
        if sty.sparkle {
            sparkle(b, cx, y, widest * sc, sc, sty.millis as f32 / 1000.0);
        }
    }
    if sty.preview && !one_line && sty.layout != 2 && !f.next.is_empty() {
        put_fx(b, &[(case(sty, &f.next), alpha(DIM, 0.8))], cx, below, scale * 0.85, xs, 0, sty.fmt, &|_| [0.0, 0.0, 1.0]);
    }
}

fn hud(b: &mut dyn DrawContext, host: &dyn ClientHost, st: &State, pos: u64, sty: &Style) {
    let w = b.size()[0];
    let y = host.setting_f64("hud_height").unwrap_or(24.0) as f32;
    rows(b, st, pos, sty, w / 2.0, y, 14.0 * sty.scale, sty.scale, 1.0, w * 0.8);
}

/// The lyric line hangs in the world where you were looking when it started, and moves
/// with you as the follow, speed-lead and teleport settings say.
fn world(b: &mut dyn DrawContext, host: &dyn ClientHost, st: &mut State, pos: u64, sty: &Style) {
    let Some(cam) = host.camera() else { return };
    let num = |k: &str, d: f64| host.setting_f64(k).unwrap_or(d);
    // `position` is already the eye.
    let eye = cam.position;
    let now = host.millis();

    // How the camera moved since last frame.
    let delta = [eye[0] - st.last_cam[0], eye[1] - st.last_cam[1], eye[2] - st.last_cam[2]];
    let first = st.last_ms == 0 || now < st.last_ms;
    let dt = (now.saturating_sub(st.last_ms) as f64 / 1000.0).max(0.001);
    let moved = (delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2]).sqrt();
    let teleported = !first && moved > 8.0;
    if !first && !teleported {
        st.speed = st.speed * 0.8 + (moved / dt) * 0.2;
    }
    (st.last_cam, st.last_ms) = (eye, now);

    if let Some(anchor) = st.anchor.as_mut().filter(|_| !first) {
        if teleported {
            match host.setting_choice("teleport").unwrap_or(0) {
                1 => (0..3).for_each(|i| anchor[i] += delta[i]),
                2 => (0..3).for_each(|i| st.glide[i] += delta[i]),
                _ => {}
            }
        } else {
            // Sideways: follow when moving fast, or always when locked.
            let follow = host.setting_choice("follow_when").unwrap_or(0) == 1 || st.speed > 6.0;
            let k = num("follow_you", 0.8);
            if follow {
                anchor[0] += delta[0] * k;
                anchor[2] += delta[2] * k;
            }
            // Up and down: only once you are further than the dead zone from where the line started.
            let dead = num("height_dead_zone", 2.5);
            if dead <= 0.0 {
                anchor[1] += delta[1];
                st.ref_y = eye[1];
            } else if (eye[1] - st.ref_y).abs() > dead {
                anchor[1] += eye[1] - st.ref_y;
                st.ref_y = eye[1];
            }
        }
        // A teleport glide moves a fifth of what is left each frame.
        for i in 0..3 {
            let step = st.glide[i] * 0.2;
            anchor[i] += step;
            st.glide[i] -= step;
        }
    }

    let anchor = *st.anchor.get_or_insert_with(|| {
        // Each line appears somewhere new in front of you: a random direction within the side
        // spread (left or right, a little up or down) and a random distance around the setting.
        let seed = st.line_no as f32 + (now % 10_000) as f32 * 0.37;
        let r = |k: f32| hash(seed as usize, seed * 0.13 + k) as f64 * 2.0 - 1.0;
        let spread = num("side_spread", 12.0);
        // Not the same spot twice in a row: if this direction is close to the last one, go to the other side.
        let last = f32::from_bits(LAST_SIDE.load(Ordering::Relaxed)) as f64;
        let mut side = r(1.0);
        if (side - last).abs() < 0.4 {
            side = if last > 0.0 { -side.abs().max(0.5) } else { side.abs().max(0.5) };
        }
        LAST_SIDE.store((side as f32).to_bits(), Ordering::Relaxed);
        let (yaw, pitch) = (
            (cam.yaw as f64 + side * spread).to_radians(),
            (cam.pitch as f64 + r(2.0) * spread * 0.4).to_radians(),
        );
        // Speed lead: seconds of travel to put the line ahead by.
        let lead = (num("speed_lead", 0.0) * st.speed).min(40.0);
        st.lead = lead;
        st.spawn_cam = eye;
        st.ref_y = eye[1];
        st.glide = [0.0; 3];
        let base = num("world_distance", 5.0);
        // "Distance" is the nearest a line appears; the random part only ever pushes it further away.
        let d = (base * (1.0 + (r(3.0) * 0.5 + 0.5) * num("distance_spread", 0.6))).max(3.5) + lead;
        [
            eye[0] - yaw.sin() * pitch.cos() * d,
            eye[1] - pitch.sin() * d + num("world_height", 0.0),
            eye[2] + yaw.cos() * pitch.cos() * d,
        ]
    });
    let Some([nx, ny, _]) = host.project(anchor) else {
        // Behind you: pick a new spot in front the next frame.
        st.anchor = None;
        return;
    };
    let dist = ((anchor[0] - eye[0]).powi(2) + (anchor[1] - eye[1]).powi(2) + (anchor[2] - eye[2]).powi(2)).sqrt().max(0.5);
    let [sw, sh] = b.size();
    // Normalised device coordinates to GUI pixels.
    let (tx, ty) = ((nx + 1.0) / 2.0 * sw, (1.0 - ny) / 2.0 * sh);
    // A text pixel is 0.035 blocks at size 1. The speed lead is taken off the distance so
    // the text does not shrink for being placed further ahead.
    let size_dist = (dist - st.lead).max(1.0);
    let px_per_block = sh / 2.0 / (size_dist as f32 * (cam.fov_degrees.to_radians() / 2.0).tan());
    let scale = (num("world_size", 1.0) as f32 * 0.035 * px_per_block).clamp(0.2, 6.0);

    // Facing: with "face the player" off the text stays turned the way it was placed,
    // so it narrows as you walk round it and is gone from behind.
    let mut xs = 1.0;
    if !host.setting_bool("face_player").unwrap_or(true) {
        let n = [st.spawn_cam[0] - anchor[0], st.spawn_cam[2] - anchor[2]];
        let v = [eye[0] - anchor[0], eye[2] - anchor[2]];
        let (ln, lv) = ((n[0] * n[0] + n[1] * n[1]).sqrt().max(1e-6), (v[0] * v[0] + v[1] * v[1]).sqrt().max(1e-6));
        let c = ((n[0] * v[0] + n[1] * v[1]) / (ln * lv)) as f32;
        if c < 0.08 {
            return;
        }
        xs = c;
    }

    // Keep on screen: clamp, and slide there at the return speed instead of snapping.
    let (mut x, mut y) = (tx, ty);
    if host.setting_bool("keep_on_screen").unwrap_or(false) {
        let half = b.text_width(&st.frame.cur).max(40.0) * scale * xs / 2.0 + 6.0;
        let (cx, cy) = (tx.clamp(half, (sw - half).max(half)), ty.clamp(20.0, (sh - 40.0).max(20.0)));
        let speed = num("return_speed", 6.0) as f32;
        let rate = if speed >= 10.0 { 1.0 } else { 0.04 + speed * 0.05 };
        let (px, py) = st.smooth.unwrap_or((cx, cy));
        // Inside the screen it follows exactly; only the correction is smoothed.
        let (ox, oy) = (tx - cx, ty - cy);
        let (sx, sy) = (px + (cx - px) * rate, py + (cy - py) * rate);
        if ox == 0.0 && oy == 0.0 {
            st.smooth = Some((tx, ty));
        } else {
            st.smooth = Some((sx, sy));
            (x, y) = (sx, sy);
        }
    } else {
        st.smooth = None;
    }
    let max_w = num("line_width", 320.0) as f32;
    rows(b, st, pos, sty, x, y, 14.0 * scale, scale, xs, max_w);
}

/// Where the widget sits: (x, y, unscaled w, unscaled h, scale). Custom x/y (percent, from the editor) beat the corner.
fn widget_rect(host: &dyn ClientHost, [sw, sh]: [f32; 2]) -> (f32, f32, i32, i32, f32) {
    let scale = host.setting_f64("widget_scale").unwrap_or(1.0) as f32;
    let (w, h) = match host.setting_choice("widget_style").unwrap_or(0) {
        0 => (170, 44),
        1 => (150, 16),
        _ => (130, 22),
    };
    let m = 6.0;
    let (bw, bh) = (w as f32 * scale, h as f32 * scale);
    let (cx, cy) = (host.setting_f64("widget_x").unwrap_or(-1.0), host.setting_f64("widget_y").unwrap_or(-1.0));
    let (x, y) = if cx >= 0.0 && cy >= 0.0 {
        (cx as f32 / 100.0 * (sw - bw).max(0.0), cy as f32 / 100.0 * (sh - bh).max(0.0))
    } else {
        match host.setting_choice("widget_position").unwrap_or(1) {
            0 => (m, m),
            1 => (sw - bw - m, m),
            2 => (m, sh - bh - m - 24.0),
            3 => (sw - bw - m, sh - bh - m - 24.0),
            _ => ((sw - bw) / 2.0, m + 40.0),
        }
    };
    (x, y, w, h, scale)
}

fn widget(b: &mut dyn DrawContext, host: &dyn ClientHost, st: &State, pos: u64, sty: &Style) {
    let f = &st.frame;
    let num = |k: &str, d: f64| host.setting_f64(k).unwrap_or(d);
    let op = num("widget_opacity", 0.6) as f32;
    let bg = alpha(0xFF00_0000 | host.setting_color("widget_bg").unwrap_or(0), op);
    let title_c = 0xFF00_0000 | host.setting_color("widget_title").unwrap_or(0xFFFFFF);
    let kind = host.setting_choice("widget_style").unwrap_or(0);
    let bar = [0i32, 2, 4][host.setting_choice("widget_bar").unwrap_or(1).min(2) as usize];
    let accent = sty.tint(0, 1, st.line_no);

    let cover = st.cover.filter(|_| kind == 0);
    let text_x = if cover.is_some() { 44 } else { 4 };
    let (x, y, w, h, scale) = widget_rect(host, b.size());
    let room = (w - text_x - 4) as f32;
    let second = if f.status.is_empty() { f.artist.clone() } else { f.status.clone() };
    let fill = if f.dur > 0 { (pos as f32 / f.dur as f32).clamp(0.0, 1.0) } else { 0.0 };
    let mut ops = vec![GuiDraw::Push(vec![PoseOp::Translate(x, y), PoseOp::Scale(scale, scale)])];
    if kind != 2 {
        ops.push(GuiDraw::Fill { x0: 0, y0: 0, x1: w, y1: h, color: bg });
    }
    let text = |t: String, x: i32, y: i32, c: u32, shadow: bool| GuiDraw::Text { text: Text::literal(t), x, y, color: c, shadow };
    match kind {
        0 => {
            ops.push(text(fit(b, &f.title, room), text_x, 5, title_c, true));
            ops.push(text(fit(b, &second, room), text_x, 16, DIM, true));
            ops.push(text(format!("{} / {}", clock(pos), clock(f.dur)), text_x, 27, DIM, false));
        }
        1 => {
            let line = if f.artist.is_empty() { f.title.clone() } else { format!("{} - {}", f.artist, f.title) };
            ops.push(text(fit(b, &line, room), 4, 4, title_c, true));
        }
        _ => {
            ops.push(text(fit(b, &f.title, room), 0, 0, title_c, true));
            ops.push(text(fit(b, &second, room), 0, 11, DIM, false));
        }
    }
    if bar > 0 {
        let by = if kind == 2 { h + 1 } else { h - bar };
        ops.push(GuiDraw::Fill { x0: 0, y0: by, x1: w, y1: by + bar, color: alpha(DIM, 0.35) });
        ops.push(GuiDraw::Fill { x0: 0, y0: by, x1: (w as f32 * fill) as i32, y1: by + bar, color: accent });
    }
    ops.push(GuiDraw::Pop);
    let _ = b.gui_paint(&ops);
    if let Some((cw, ch)) = cover {
        let dst = [x + 4.0 * scale, y + 4.0 * scale, 36.0 * scale, 36.0 * scale];
        // The game names a dynamic image in two forms; whichever is real draws, the other is refused.
        for name in [COVER_SPRITE, "achernar_lyrics:gui/sprites/cover"] {
            b.sprite(name, dst, [0.0, 0.0, cw as f32, ch as f32], None);
        }
    }
}

// ------------------------------------------------------------------ the mod

#[derive(Default)]
struct Mod;

#[mod_api::horizon_mod]
impl Hooks for Mod {
    fn register(&self, r: &mut dyn Registrar, _cx: &RegistrationContext) {
        let choice = |k: &str, label: &str, opts: &[&str], d| SettingSpec::choice(k, label, opts.iter().copied(), d);
        for spec in [
            SettingSpec::toggle("show_lyrics", "[Basics] Show lyrics", true),
            choice("display", "[Basics] Show lyrics in", &["HUD", "World", "HUD and world"], 0),
            choice(
                "preset",
                "[Basics] Preset",
                &["Custom (use the settings)", "Clean", "Neon", "Music Video", "Rainbow Wave", "Karaoke", "Sunset", "Retro", "Elegant", "Dreamy", "Poster"],
                0,
            ),
            SettingSpec::range("sync_offset", "[Basics] Sync offset (ms, + = lyrics sooner)", -3000.0, 3000.0, 50.0, 0.0),
            choice("text_look", "[Text] Text style", &["Plain", "Outline", "Neon", "Embossed", "Retro"], 1),
            choice("color_mode", "[Text] Text colour", &["Solid", "Gradient", "Flowing rainbow", "Rainbow by line", "Album cover"], 0),
            SettingSpec::color("custom_color", "[Text] Colour (solid, gradient start)", 0xFFFFFF),
            SettingSpec::color("custom_color2", "[Text] Gradient end", 0xFF55FF),
            SettingSpec::range("text_size", "[Text] HUD text size", 0.5, 3.0, 0.1, 1.0),
            choice("layout", "[Text] Layout", &["Lines", "One line", "Words"], 0),
            SettingSpec::range("hud_height", "[Text] HUD height", 0.0, 400.0, 2.0, 24.0),
            SettingSpec::toggle("bold", "[Text] Bold", false),
            SettingSpec::toggle("uppercase", "[Text] Uppercase", false),
            SettingSpec::toggle("shadow", "[Text] Drop shadow", true),
            SettingSpec::toggle("background", "[Text] Background", true),
            SettingSpec::toggle("crisp", "[Text] Crisp text (snap to whole pixels)", true),
            SettingSpec::toggle("karaoke", "[Text] Karaoke highlight", true),
            SettingSpec::toggle("previous", "[Text] Show previous line", true),
            SettingSpec::toggle("preview", "[Text] Show next line", true),
            SettingSpec::toggle("countdown", "[Text] Instrumental countdown", true),
            SettingSpec::toggle("show_widget", "[Widget] Show player widget", true),
            choice("widget_style", "[Widget] Widget style", &["Card", "Compact", "Minimal"], 0),
            choice("widget_position", "[Widget] Widget position", &["Top left", "Top right", "Bottom left", "Bottom right", "Top centre"], 1),
            SettingSpec::range("widget_x", "[Widget] Widget x % (-1 = use the position above; /lyrics edit to drag)", -1.0, 100.0, 0.5, -1.0),
            SettingSpec::range("widget_y", "[Widget] Widget y % (-1 = use the position above)", -1.0, 100.0, 0.5, -1.0),
            SettingSpec::range("widget_scale", "[Widget] Widget scale", 0.5, 3.0, 0.1, 1.0),
            SettingSpec::range("widget_opacity", "[Widget] Widget opacity", 0.1, 1.0, 0.05, 0.6),
            SettingSpec::color("widget_bg", "[Widget] Widget background", 0x000000),
            SettingSpec::color("widget_title", "[Widget] Widget title colour", 0xFFFFFF),
            choice("widget_bar", "[Widget] Widget progress bar", &["Off", "Thin", "Thick"], 1),
            SettingSpec::toggle("hide_paused", "[Widget] Hide while music is paused", true),
            choice("animation", "[Motion] Enter animation", &["None", "Fade", "Rise", "Drop", "Typewriter", "Pop", "Words", "Wave"], 1),
            choice("exit_animation", "[Motion] Exit animation", &["None", "Fade", "Drop", "Rise", "Shrink", "Backspace", "Word by word", "Wave", "Drift"], 1),
            SettingSpec::range("typewriter_speed", "[Motion] Typewriter speed (letters/s)", 5.0, 80.0, 1.0, 30.0),
            SettingSpec::toggle("typewriter_sync", "[Motion] Type in time with the song", false),
            choice("idle", "[Motion] Motion", &["None", "Wave", "Bounce", "Shake", "Pulse", "Float", "Sway"], 0),
            SettingSpec::range("motion_speed", "[Motion] Motion speed", 0.2, 4.0, 0.1, 1.0),
            SettingSpec::range("motion_size", "[Motion] Motion size", 0.2, 4.0, 0.1, 1.0),
            SettingSpec::toggle("glow", "[Motion] Glow", false),
            SettingSpec::toggle("sparkle", "[Motion] Sparkle", false),
            SettingSpec::range("world_distance", "[World] distance (nearest)", 3.0, 16.0, 0.5, 6.0),
            SettingSpec::range("world_height", "[World] height", -3.0, 3.0, 0.1, 0.0),
            SettingSpec::range("world_size", "[World] text size", 0.3, 4.0, 0.1, 1.0),
            SettingSpec::range("side_spread", "[World] random direction (degrees either side)", 0.0, 60.0, 1.0, 20.0),
            SettingSpec::range("distance_spread", "[World] random extra distance (0 = always the same)", 0.0, 1.5, 0.05, 0.6),
            SettingSpec::range("line_width", "[World] line width (px, 0 = no wrap)", 0.0, 800.0, 20.0, 320.0),
            SettingSpec::toggle("face_player", "[World] face the player", true),
            SettingSpec::range("speed_lead", "[World] speed lead (seconds ahead)", 0.0, 3.0, 0.1, 0.0),
            choice("follow_when", "[World] follow when", &["Fast only", "Locked"], 0),
            SettingSpec::range("follow_you", "[World] follow you (0 = fixed)", 0.0, 1.0, 0.05, 0.8),
            SettingSpec::range("height_dead_zone", "[World] height dead zone (blocks, 0 = off)", 0.0, 8.0, 0.5, 2.5),
            SettingSpec::toggle("keep_on_screen", "[World] keep on screen", false),
            SettingSpec::range("return_speed", "[World] return speed (10 = instant)", 1.0, 10.0, 1.0, 6.0),
            choice("teleport", "[World] on teleport", &["Stay", "Jump", "Glide"], 0),
        ] {
            let _ = r.register_setting(spec);
        }
    }

    /// Uploads a new cover; only a tick hook may change the game's textures.
    fn client_tick_post(&self, host: &mut dyn ClientHost, _event: &mut ClientTickPostEvent) {
        let Ok(mut guard) = STATE.try_lock() else { return };
        let Some(st) = guard.as_mut() else { return };
        if let Some((w, h, rgba)) = st.cover_pending.take() {
            st.cover = None;
            let made = COVER_MADE.load(Ordering::Relaxed);
            let mut why = String::new();
            let ok = !rgba.is_empty()
                && Identifier::parse(COVER_SPRITE).is_ok_and(|id| {
                    let r = if made { host.update_dynamic_texture(&id, w, h, &rgba) } else { host.create_dynamic_texture(&id, w, h, &rgba) };
                    if let Err(e) = &r { why = format!("cover: {e:?}"); }
                    r.is_ok()
                });
            if !why.is_empty() { st.notice = Some((why, Instant::now())); }
            if ok {
                COVER_MADE.store(true, Ordering::Relaxed);
                ALBUM.store(album_colour(&rgba), Ordering::Relaxed);
                st.cover = Some((w, h));
            }
        }
    }

    fn gui_render_post(&self, host: &dyn ClientHost, event: &mut GuiRenderPostEvent<'_>) {
        if event.gui_hidden || host.is_paused() || !host.setting_bool("show_lyrics").unwrap_or(true) {
            return;
        }
        STARTED.get_or_init(|| drop(std::thread::spawn(run_helper)));

        let offset = host.setting_f64("sync_offset").unwrap_or(0.0) as i64 + OFFSET_DELTA.load(Ordering::Relaxed);
        if SENT_OFFSET.swap(offset, Ordering::Relaxed) != offset {
            tell_helper(&format!("offset {offset}"));
        }

        // Never stall a frame: if the reader is writing, skip drawing this once.
        let Ok(mut guard) = STATE.try_lock() else { return };
        let Some(st) = guard.as_mut() else { return };
        if st.notice.as_ref().is_some_and(|(_, t)| t.elapsed() > Duration::from_secs(4)) {
            st.notice = None;
        }
        if !st.frame.playing && !st.frame.title.is_empty() && host.setting_bool("hide_paused").unwrap_or(true) {
            return;
        }
        let pos = st.frame.now(st.at);
        let sty = style(host);
        let b = &mut *event.batch;
        GUI_SCALE.store(host.gui_scale().unwrap_or(1), Ordering::Relaxed);
        CRISP.store(host.setting_bool("crisp").unwrap_or(true) as u32, Ordering::Relaxed);
        let [gw, gh] = b.size();
        GUI_SIZE[0].store(gw.to_bits(), Ordering::Relaxed);
        GUI_SIZE[1].store(gh.to_bits(), Ordering::Relaxed);

        let widget_on = host.setting_bool("show_widget").unwrap_or(true);
        if widget_on {
            widget(b, host, st, pos, &sty);
        }
        if st.frame.status.is_empty() {
            let mode = host.setting_choice("display").unwrap_or(0);
            if mode != 1 {
                hud(b, host, st, pos, &sty);
            }
            if mode != 0 {
                world(b, host, st, pos, &sty);
            }
        } else if !widget_on {
            let w = b.size()[0];
            put(b, &[(st.frame.status.as_str(), DIM)], w / 2.0, 24.0, 1.0, BG, sty.fmt);
        }
        if let Some((text, _)) = &st.notice {
            let [w, h] = b.size();
            put(b, &[(text.as_str(), 0xFFFF_FF55)], w / 2.0, h - 70.0, 1.0, BG, sty.fmt);
        }
    }

    // ---- the editor: /lyrics edit opens a screen where the widget can be dragged and resized
    fn screen_render_post(&self, host: &dyn ClientHost, event: &mut ScreenRenderPostEvent<'_>) {
        if host.mod_screen() != Some(MOD_ID) {
            return;
        }
        let b = &mut *event.draw;
        let (x, y, w, h, s) = widget_rect(host, b.size());
        let (x0, y0, x1, y1) = (x as i32 - 2, y as i32 - 2, (x + w as f32 * s) as i32 + 2, (y + h as f32 * s) as i32 + 2);
        let edge = 0xFFFF_FF55;
        let _ = b.gui_paint(&[
            GuiDraw::Fill { x0, y0, x1, y1: y0 + 1, color: edge },
            GuiDraw::Fill { x0, y0: y1 - 1, x1, y1, color: edge },
            GuiDraw::Fill { x0, y0, x1: x0 + 1, y1, color: edge },
            GuiDraw::Fill { x0: x1 - 1, y0, x1, y1, color: edge },
        ]);
        let cw = b.size()[0] / 2.0;
        put(b, &[("Drag the widget, scroll to resize, right-click to reset, Esc to finish", WHITE)], cw, 12.0, 1.0, BG, Fmt { bold: false, shadow: true, glow: false, look: 1 });
    }

    fn screen_mouse_button_pressed_pre(&self, host: &dyn ClientHost, event: &mut ScreenMouseButtonPressedPreEvent<'_>) -> Flow {
        if host.mod_screen() != Some(MOD_ID) {
            return Flow::Continue;
        }
        let [mx, my] = event.screen.mouse;
        let (x, y, w, h, s) = widget_rect(host, gui_size());
        if event.button == 1 {
            host.set_setting(MOD_ID, "widget_x", "-1");
            host.set_setting(MOD_ID, "widget_y", "-1");
        } else if event.button == 0 {
            *DRAG.lock().unwrap() = (mx >= x && mx <= x + w as f32 * s && my >= y && my <= y + h as f32 * s).then_some([x, y]);
        }
        event.cancelled = true;
        Flow::Cancel
    }

    fn screen_mouse_dragged_pre(&self, host: &dyn ClientHost, event: &mut ScreenMouseDraggedPreEvent<'_>) -> Flow {
        if host.mod_screen() != Some(MOD_ID) {
            return Flow::Continue;
        }
        if let Some(p) = DRAG.lock().unwrap().as_mut() {
            let [sw, sh] = gui_size();
            let (_, _, w, h, s) = widget_rect(host, [sw, sh]);
            p[0] = (p[0] + event.delta[0]).clamp(0.0, (sw - w as f32 * s).max(0.0));
            p[1] = (p[1] + event.delta[1]).clamp(0.0, (sh - h as f32 * s).max(0.0));
            let pct = |v: f32, room: f32| if room > 0.0 { (v / room * 100.0).clamp(0.0, 100.0) } else { 0.0 };
            host.set_setting(MOD_ID, "widget_x", &format!("{:.1}", pct(p[0], sw - w as f32 * s)));
            host.set_setting(MOD_ID, "widget_y", &format!("{:.1}", pct(p[1], sh - h as f32 * s)));
        }
        event.cancelled = true;
        Flow::Cancel
    }

    fn screen_mouse_scrolled_pre(&self, host: &dyn ClientHost, event: &mut ScreenMouseScrolledPreEvent<'_>) -> Flow {
        if host.mod_screen() != Some(MOD_ID) {
            return Flow::Continue;
        }
        let s = (host.setting_f64("widget_scale").unwrap_or(1.0) + event.scroll[1].signum() * 0.1).clamp(0.5, 3.0);
        host.set_setting(MOD_ID, "widget_scale", &format!("{s:.1}"));
        event.cancelled = true;
        Flow::Cancel
    }

    fn command(&self, host: &mut dyn ClientHost, event: &mut CommandEvent<'_>) -> Flow {
        let mut words = event.command.trim().splitn(3, ' ');
        if words.next() != Some("lyrics") {
            return Flow::Continue;
        }
        let (sub, arg) = (words.next().unwrap_or(""), words.next().unwrap_or("").trim());
        let reply = match sub {
            "offset" => match arg {
                "reset" => {
                    OFFSET_DELTA.store(0, Ordering::Relaxed);
                    "Offset back to the slider.".to_owned()
                }
                _ => match arg.parse::<i64>() {
                    Ok(ms) => format!("Offset {:+} ms", OFFSET_DELTA.fetch_add(ms, Ordering::Relaxed) + ms),
                    Err(_) => "Use /lyrics offset +100 (or -100, or reset).".to_owned(),
                },
            },
            "link" if !arg.is_empty() => {
                tell_helper(&format!("link {arg}"));
                "Checking the link...".to_owned()
            }
            "edit" => {
                if host.mod_screen_open(MOD_ID) { "Editor open.".to_owned() } else { "Can't open the editor here.".to_owned() }
            }
            "forget" => {
                tell_helper("forget");
                "Forgetting this song's link...".to_owned()
            }
            _ => "/lyrics offset <+-ms|reset> | link <lrclib.net link> | forget | edit".to_owned(),
        };
        let _ = host.show_action_bar(Text::literal(reply));
        event.cancelled = true;
        Flow::Cancel
    }
}
