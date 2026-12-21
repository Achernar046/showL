//! Three-line click-through overlay. All control is through global hotkeys.

use crate::source::{now_ms, Source};
use directories::ProjectDirs;
use eframe::egui::{self, Color32, RichText};
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use lyrics_core::{estimate_position, view_at, Config, Fetcher, Lyrics, NowPlaying};
use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use winit::platform::windows::WindowExtWindows;

const SIZE: [f32; 2] = [1000.0, 200.0];
const RETRY_AFTER: Duration = Duration::from_secs(30);
const OFFSET_STEP_MS: i64 = 100;

#[derive(Clone)]
enum Entry {
    Loading,
    Found(Arc<Lyrics>),
    Missing,
    Failed(Instant),
}

#[derive(Default)]
struct Shared {
    now_playing: Option<NowPlaying>,
    /// Per track, including misses, so each song is looked up once.
    lyrics: HashMap<String, Entry>,
    /// 64x64 RGBA cover of the current track, with its track key.
    cover: Option<(String, Vec<u8>)>,
}

fn track_key(np: &NowPlaying) -> String {
    format!("{}|{}|{}", np.artist, np.title, np.duration_ms.unwrap_or(0) / 1000)
}

/// Polls the player and starts lyric downloads, so the UI thread never blocks.
fn watch(shared: Arc<Mutex<Shared>>, fetcher: Arc<Fetcher>) {
    let source = match Source::new() {
        Ok(s) => s,
        Err(e) => return eprintln!("cannot read media sessions: {e}"),
    };
    loop {
        // A failed read means the player just closed; treat it as nothing playing.
        let np = source.read().ok().flatten().map(|(_, np)| np);
        let key_now = np.as_ref().map(track_key);
        let have = shared.lock().unwrap().cover.as_ref().map(|c| c.0.clone());
        // Decode outside the lock: it takes a few tens of milliseconds.
        let new_cover = match &key_now {
            Some(k) if have.as_ref() != Some(k) => {
                Some((k.clone(), source.cover().and_then(|b| decode_cover(&b)).unwrap_or_default()))
            }
            _ => None,
        };
        let mut state = shared.lock().unwrap();
        if new_cover.is_some() {
            state.cover = new_cover;
        }
        if let Some(np) = &np {
            let key = track_key(np);
            let wanted = match state.lyrics.get(&key) {
                None => true,
                Some(Entry::Failed(at)) => at.elapsed() >= RETRY_AFTER,
                Some(_) => false,
            };
            if wanted {
                state.lyrics.insert(key.clone(), Entry::Loading);
                let (shared, fetcher, np) = (shared.clone(), fetcher.clone(), np.clone());
                thread::spawn(move || {
                    let entry = match fetcher.fetch(&np) {
                        Ok(Some(l)) => Entry::Found(Arc::new(l)),
                        Ok(None) => Entry::Missing,
                        Err(e) => {
                            eprintln!("lyrics for {} - {}: {e}", np.artist, np.title);
                            Entry::Failed(Instant::now())
                        }
                    };
                    shared.lock().unwrap().lyrics.insert(key, entry);
                });
            }
        }
        state.now_playing = np;
        drop(state);
        thread::sleep(Duration::from_millis(500));
    }
}

const COVER: u32 = 64;

fn decode_cover(bytes: &[u8]) -> Option<Vec<u8>> {
    let img = image::load_from_memory(bytes).ok()?;
    Some(img.resize_to_fill(COVER, COVER, image::imageops::FilterType::Triangle).to_rgba8().into_raw())
}

/// Previous, current and next line; an empty string means "draw nothing there".
/// Without synced lyrics: the track name and why. All empty when nothing plays.
fn lines(shared: &Mutex<Shared>, offset_ms: i64) -> [String; 3] {
    let (np, entry) = {
        let state = shared.lock().unwrap();
        let Some(np) = state.now_playing.clone() else { return Default::default() };
        let entry = state.lyrics.get(&track_key(&np)).cloned();
        (np, entry)
    };
    let status = match entry {
        Some(Entry::Found(lyrics)) if lyrics.synced.is_some() => {
            let view = view_at(&lyrics, estimate_position(&np, now_ms(), offset_ms));
            // A gap in the song still takes up its row, so the other lines don't jump.
            let current = view.current.filter(|c| !c.is_empty()).unwrap_or_else(|| "♪".into());
            return [view.prev.unwrap_or_default(), current, view.next.unwrap_or_default()];
        }
        Some(Entry::Found(_)) | Some(Entry::Missing) => "no synced lyrics",
        Some(Entry::Failed(_)) => "lyrics failed to load, retrying",
        Some(Entry::Loading) | None => "looking for lyrics...",
    };
    [String::new(), format!("{} - {}", np.artist, np.title), status.into()]
}

/// Everything the in-game mod draws from, at one moment.
struct Frame {
    playing: bool,
    pos: u64,
    dur: u64,
    title: String,
    artist: String,
    /// Why there are no lyric lines; empty when there are.
    status: &'static str,
    /// Time span of `cur` (for fills and the countdown); `cur` is empty in a gap.
    span: (u64, u64),
    prev: String,
    cur: String,
    next: String,
}

fn frame(shared: &Mutex<Shared>, offset_ms: i64) -> Option<Frame> {
    let (np, entry) = {
        let state = shared.lock().unwrap();
        let np = state.now_playing.clone()?;
        let entry = state.lyrics.get(&track_key(&np)).cloned();
        (np, entry)
    };
    let pos = estimate_position(&np, now_ms(), offset_ms);
    let dur = np.duration_ms.unwrap_or(0);
    let mut f = Frame {
        playing: np.playing,
        pos,
        dur,
        title: np.title.clone(),
        artist: np.artist.clone(),
        status: "",
        span: (0, 0),
        prev: String::new(),
        cur: String::new(),
        next: String::new(),
    };
    f.status = match entry {
        Some(Entry::Found(l)) if l.synced.is_some() => {
            let lines = l.synced.as_deref().unwrap_or_default();
            let i = lyrics_core::line_index(lines, pos);
            let text = |i: Option<usize>| i.and_then(|i| lines.get(i)).map(|l| l.text.clone()).unwrap_or_default();
            let after = i.map_or(0, |i| i + 1);
            f.prev = text(i.and_then(|i| i.checked_sub(1)));
            f.cur = text(i);
            f.next = text(Some(after));
            f.span = (
                i.map_or(0, |i| lines[i].t_ms),
                lines.get(after).map_or(dur.max(pos), |l| l.t_ms),
            );
            ""
        }
        Some(Entry::Found(_)) | Some(Entry::Missing) => "no synced lyrics",
        Some(Entry::Failed(_)) => "lyrics failed to load, retrying",
        Some(Entry::Loading) | None => "looking for lyrics...",
    };
    Some(f)
}

fn clean(s: &str) -> String {
    s.replace(['\t', '\r', '\n'], " ")
}

fn feed_line(f: Option<&Frame>) -> String {
    let Some(f) = f else { return "2\t0\t0\t0\t\t\twaiting for music...\t0\t0\t\t\t".into() };
    let (start, end) = f.span;
    [
        "2".into(),
        (f.playing as u8).to_string(),
        f.pos.to_string(),
        f.dur.to_string(),
        clean(&f.title),
        clean(&f.artist),
        f.status.into(),
        start.to_string(),
        end.to_string(),
        clean(&f.prev),
        clean(&f.cur),
        clean(&f.next),
    ]
    .join("\t")
}

/// Commands the mod writes on stdin: `offset <ms>`, `link <lrclib link or id>`, `forget`.
/// The answer goes out as a `msg\t<text>` line.
fn command(w: &Watching, offset: &AtomicI64, line: &str, reply: &mut dyn FnMut(String)) {
    let (verb, arg) = line.trim().split_once(' ').unwrap_or((line.trim(), ""));
    match verb {
        "offset" => {
            if let Ok(ms) = arg.trim().parse() {
                offset.store(ms, Ordering::Relaxed);
            }
        }
        "link" | "forget" => {
            let Some(np) = w.shared.lock().unwrap().now_playing.clone() else {
                return reply("Play a song first.".into());
            };
            let id = if verb == "link" {
                match lyrics_core::parse_link(arg) {
                    Some(id) => Some(id),
                    None => return reply("That isn't a lrclib.net link (https://lrclib.net/tracks/123).".into()),
                }
            } else {
                None
            };
            match w.fetcher.set_link(&np, id) {
                Ok(()) => {
                    w.shared.lock().unwrap().lyrics.remove(&track_key(&np));
                    reply(if id.is_some() { "Linked, loading those lyrics.".into() } else { "Link forgotten.".into() });
                }
                Err(e) => reply(format!("Cannot save the link: {e}")),
            }
        }
        _ => {}
    }
}

/// For the in-game mod: one line (see `feed_line`) when something changes
/// (a lyric line, play/pause, a seek) plus one a second, so a closed pipe (the game
/// quit) ends this process. The mod fills in the time between lines itself.
pub fn feed() -> Result<(), Box<dyn std::error::Error>> {
    let w = start_watching()?;
    let offset = Arc::new(AtomicI64::new(Config::load(&w.config_path).offset_ms));
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    {
        let (w, offset, tx) = (w.clone(), offset.clone(), tx.clone());
        thread::spawn(move || {
            for line in std::io::stdin().lines().map_while(Result::ok) {
                command(&w, &offset, &line, &mut |m| drop(tx.send(m)));
            }
        });
    }
    let mut stdout = std::io::stdout();
    let (mut sent, mut sent_at, mut sent_pos) = (String::new(), Instant::now(), 0u64);
    let mut sent_cover = String::new();
    loop {
        let f = frame(&w.shared, offset.load(Ordering::Relaxed));
        let line = feed_line(f.as_ref());
        // The mod extends the last position by the time since; a seek breaks that.
        let expected = sent_pos + sent_at.elapsed().as_millis() as u64;
        let seeked = f.as_ref().is_some_and(|f| f.playing && f.pos.abs_diff(expected) > 400);
        // Compare without the position, which changes every tick.
        let key = line.splitn(4, '\t').nth(3).map(str::to_owned).unwrap_or_default() + &line[..3];
        let mut out = String::new();
        let cover = w.shared.lock().unwrap().cover.clone();
        if let Some((key, rgba)) = cover.filter(|(k, _)| *k != sent_cover) {
            // An empty cover (the player gave none) still goes out, to clear the old one.
            let hex: String = rgba.iter().map(|b| format!("{b:02x}")).collect();
            out += &format!("img\t{COVER}\t{COVER}\t{}\n", if rgba.is_empty() { "" } else { &hex });
            sent_cover = key;
        }
        while let Ok(m) = rx.try_recv() {
            out += &format!("msg\t{}\n", clean(&m));
        }
        if key != sent || seeked || sent_at.elapsed() >= Duration::from_secs(1) || !out.is_empty() {
            out += &line;
            if writeln!(stdout, "{out}").and_then(|_| stdout.flush()).is_err() {
                return Ok(());
            }
            (sent, sent_at, sent_pos) = (key, Instant::now(), f.map_or(0, |f| f.pos));
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// The watcher's state, the config file's path and the lyrics source.
#[derive(Clone)]
struct Watching {
    shared: Arc<Mutex<Shared>>,
    config_path: PathBuf,
    fetcher: Arc<Fetcher>,
}

/// Starts the player watcher.
fn start_watching() -> Result<Watching, Box<dyn std::error::Error>> {
    let dirs = ProjectDirs::from("club", "achernar", "AchernarLyrics").ok_or("no home directory")?;
    let local_dir = dirs.data_dir().join("lyrics");
    std::fs::create_dir_all(&local_dir)?;
    eprintln!("your own .lrc files (\"Artist - Title.lrc\"): {}", local_dir.display());

    let shared = Arc::new(Mutex::new(Shared::default()));
    let fetcher = Arc::new(Fetcher::new(local_dir, dirs.cache_dir().to_path_buf()));
    let (watched, f) = (shared.clone(), fetcher.clone());
    thread::spawn(move || watch(watched, f));
    Ok(Watching { shared, config_path: dirs.config_dir().join("config.json"), fetcher })
}

#[derive(Clone, Copy)]
enum Action {
    Toggle,
    Offset(i64),
    Quit,
}

fn register_hotkeys() -> Option<(GlobalHotKeyManager, HashMap<u32, Action>)> {
    let manager = GlobalHotKeyManager::new().map_err(|e| eprintln!("no hotkeys: {e}")).ok()?;
    let mut actions = HashMap::new();
    for (code, name, action) in [
        (Code::KeyL, "L", Action::Toggle),
        (Code::Equal, "=", Action::Offset(OFFSET_STEP_MS)),
        (Code::Minus, "-", Action::Offset(-OFFSET_STEP_MS)),
        (Code::KeyQ, "Q", Action::Quit),
    ] {
        let key = HotKey::new(Some(Modifiers::CONTROL | Modifiers::ALT), code);
        match manager.register(key) {
            Ok(()) => drop(actions.insert(key.id(), action)),
            Err(e) => eprintln!("Ctrl+Alt+{name} unavailable: {e}"),
        }
    }
    Some((manager, actions))
}

struct Overlay {
    shared: Arc<Mutex<Shared>>,
    config: Config,
    config_path: PathBuf,
    /// Dropping the manager unregisters the keys, so it lives here.
    hotkeys: Option<(GlobalHotKeyManager, HashMap<u32, Action>)>,
    offset_notice: Option<Instant>,
    placed: bool,
}

impl Overlay {
    /// Bottom centre of the monitor, once its size is known.
    fn place(&mut self, ctx: &egui::Context) {
        if let Some(monitor) = ctx.input(|i| i.viewport().monitor_size) {
            let pos = egui::pos2((monitor.x - SIZE[0]) / 2.0, monitor.y - SIZE[1] - 120.0);
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos));
            self.placed = true;
        }
    }
}

fn line(ui: &mut egui::Ui, text: &str, size: f32, color: Color32) {
    if text.is_empty() {
        return;
    }
    egui::Frame::NONE
        .fill(Color32::from_black_alpha(210))
        .corner_radius(6)
        .inner_margin(egui::Margin::symmetric(10, 2))
        .show(ui, |ui| ui.label(RichText::new(text).size(size).color(color)));
}

impl eframe::App for Overlay {
    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if !self.placed {
            self.place(ctx);
        }
        while let Ok(event) = GlobalHotKeyEvent::receiver().try_recv() {
            let action = self.hotkeys.as_ref().and_then(|(_, a)| a.get(&event.id).copied());
            let Some(action) = action.filter(|_| event.state == HotKeyState::Pressed) else { continue };
            match action {
                Action::Toggle => self.config.visible = !self.config.visible,
                Action::Offset(step) => {
                    self.config.offset_ms += step;
                    self.offset_notice = Some(Instant::now());
                }
                Action::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            }
            if let Err(e) = self.config.save(&self.config_path) {
                eprintln!("cannot save config: {e}");
            }
        }
        // ponytail: fixed 10 fps tick; schedule on the next line's timestamp if CPU use matters.
        ctx.request_repaint_after(Duration::from_millis(100));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        if !self.config.visible {
            return;
        }
        let [prev, current, next] = lines(&self.shared, self.config.offset_ms);
        let dim = Color32::from_gray(180);
        egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
            ui.vertical_centered(|ui| {
                if current.is_empty() {
                    line(ui, "waiting for music...", 18.0, dim);
                }
                line(ui, &prev, 20.0, dim);
                line(ui, &current, 32.0, Color32::WHITE);
                line(ui, &next, 20.0, dim);
                if self.offset_notice.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
                    line(ui, &format!("offset {:+} ms", self.config.offset_ms), 16.0, Color32::YELLOW);
                }
            });
        });
    }
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    println!("Ctrl+Alt+L show/hide | Ctrl+Alt+= / - lyrics sooner/later | Ctrl+Alt+Q quit");
    let Watching { shared, config_path, .. } = start_watching()?;

    let viewport = egui::ViewportBuilder::default()
        .with_inner_size(SIZE)
        .with_transparent(true)
        .with_decorations(false)
        .with_always_on_top()
        .with_mouse_passthrough(true)
        .with_active(false);
    eframe::run_native(
        "Lyrics Overlay",
        eframe::NativeOptions { viewport, ..Default::default() },
        Box::new(|cc| {
            // eframe turns on a shadow for undecorated windows, which outlines the empty overlay.
            if let Some(window) = cc.winit_window() {
                window.set_undecorated_shadow(false);
            }
            Ok(Box::new(Overlay {
                shared,
                config: Config::load(&config_path),
                config_path,
                hotkeys: register_hotkeys(),
                offset_notice: None,
                placed: false,
            }))
        }),
    )?;
    Ok(())
}
