//! The scene runner itself, see the module above.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use super::record::{Overlay, Recorder};
use crate::app::{AppModel, MockSetup};
use crate::screens::primitives::Primitives;
use crate::screens::Screen;

use egui::{
    pos2, vec2, Event, Key, Modifiers, MouseWheelUnit, PointerButton, Pos2, RawInput, TouchPhase,
    ViewportCommand, ViewportId,
};

static FAILURES: AtomicUsize = AtomicUsize::new(0);

/// Failures recorded by every run in this process.
pub fn failures() -> usize {
    FAILURES.load(Ordering::Relaxed)
}

fn fail(msg: String) {
    eprintln!("scene: {msg}");
    FAILURES.fetch_add(1, Ordering::Relaxed);
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    pub width: f32,
    pub height: f32,
    pub scale: f32,
}

impl Viewport {
    /// The frame size in device pixels.
    pub fn pixels(&self) -> [usize; 2] {
        [
            (self.width * self.scale).round() as usize,
            (self.height * self.scale).round() as usize,
        ]
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Wait(f64),
    Move(Pos2),
    Click(Pos2),
    DblClick(Pos2),
    RClick(Pos2),
    /// The primary button pressed at a point and held: a drag starts.
    Down(Pos2),
    /// The held button released at a point.
    Up(Pos2),
    Key(String),
    Text(String),
    Scroll(Pos2, f32, Modifiers),
    Shot(String),
    /// An `accshift://` URL delivered as a second launch would deliver it.
    DeepLink(String),
    /// The pointer travels to a point over a time (seconds), eased, about
    /// 60 moves a second.
    Glide(Pos2, f64),
    /// A recording shows or hides its drawn pointer; nothing otherwise.
    Cursor(bool),
}

#[derive(Clone, Debug)]
pub struct Scene {
    /// The scene file.
    pub path: PathBuf,
    pub id: String,
    pub scenario: String,
    pub os: Option<String>,
    pub viewport: Viewport,
    pub theme: Option<String>,
    pub locale: Option<String>,
    pub seed: Option<serde_json::Value>,
    /// `streaming`: the mock reports streaming software running.
    pub streaming: bool,
    /// `cs2`: the CS2 bridge is enabled and answers with these rows.
    pub cs2: Option<Vec<serde_json::Value>>,
    /// `steamGame`: the Steam game that runs, by name.
    pub steam_game: Option<String>,
    /// `onboarding`: the first-run onboarding was never completed.
    pub onboarding: bool,
    /// `fail`: commands that fail, with their error message.
    pub fail: Vec<(String, String)>,
    /// `failOnce`: failures of one call each: the command, the arguments
    /// the call must hold and the error message.
    pub fail_once: Vec<(String, serde_json::Value, String)>,
    /// `setup`: the statuses an add-account setup walks through.
    pub setup: Option<Vec<serde_json::Value>>,
    /// `wallpaper`: the desktop picture `get_desktop_wallpaper` answers.
    pub wallpaper: Option<SceneWallpaper>,
    /// `clipboard`: the text a clipboard read answers with (empty by
    /// default).
    pub clipboard: String,
    /// `update`: the state the settings' about card shows (`idle`,
    /// `checking`, `up-to-date`, `failed`, `ready`); the updater stays off.
    pub update: Option<String>,
    /// The `html` fragment (resolved next to the scene file) and its text.
    pub html: Option<(PathBuf, String)>,
    /// `record`: frames per second of a recording of the whole run.
    pub record: Option<f64>,
    /// `rest`: the runner asks for no frame of its own while a step waits,
    /// so the app draws as often as in real use.
    pub rest: bool,
    pub steps: Vec<Step>,
}

impl Scene {
    /// `parity/data`, next to the `parity/scenes` folder the scene sits in.
    pub fn data_dir(&self) -> PathBuf {
        let scenes = self.path.parent().unwrap_or(Path::new("."));
        scenes.parent().unwrap_or(Path::new(".")).join("data")
    }
}

fn point(v: &serde_json::Value) -> Option<Pos2> {
    let a = v.as_array()?;
    Some(pos2(
        a.first()?.as_f64()? as f32,
        a.get(1)?.as_f64()? as f32,
    ))
}

fn parse_step(v: &serde_json::Value) -> Result<Step, String> {
    let o = v.as_object().ok_or("step is not an object")?;
    let bad = || format!("bad step {v}");
    if let Some(ms) = o.get("wait") {
        return Ok(Step::Wait(ms.as_f64().ok_or_else(bad)? / 1000.0));
    }
    if let Some(p) = o.get("move") {
        return Ok(Step::Move(point(p).ok_or_else(bad)?));
    }
    if let Some(p) = o.get("click") {
        return Ok(Step::Click(point(p).ok_or_else(bad)?));
    }
    if let Some(p) = o.get("dblclick") {
        return Ok(Step::DblClick(point(p).ok_or_else(bad)?));
    }
    if let Some(p) = o.get("rclick") {
        return Ok(Step::RClick(point(p).ok_or_else(bad)?));
    }
    if let Some(p) = o.get("down") {
        return Ok(Step::Down(point(p).ok_or_else(bad)?));
    }
    if let Some(p) = o.get("up") {
        return Ok(Step::Up(point(p).ok_or_else(bad)?));
    }
    if let Some(k) = o.get("key") {
        return Ok(Step::Key(k.as_str().ok_or_else(bad)?.to_owned()));
    }
    if let Some(t) = o.get("text") {
        return Ok(Step::Text(t.as_str().ok_or_else(bad)?.to_owned()));
    }
    if let Some(s) = o.get("scroll") {
        let a = s.as_array().ok_or_else(bad)?;
        let f = |i: usize| a.get(i).and_then(serde_json::Value::as_f64).ok_or_else(bad);
        let held = match a.get(3) {
            None => Modifiers::NONE,
            Some(m) => modifiers(m.as_str().ok_or_else(bad)?)?,
        };
        return Ok(Step::Scroll(
            pos2(f(0)? as f32, f(1)? as f32),
            f(2)? as f32,
            held,
        ));
    }
    if let Some(s) = o.get("shot") {
        return Ok(Step::Shot(s.as_str().ok_or_else(bad)?.to_owned()));
    }
    if let Some(u) = o.get("deeplink") {
        return Ok(Step::DeepLink(u.as_str().ok_or_else(bad)?.to_owned()));
    }
    if let Some(p) = o.get("glide") {
        let ms = o
            .get("ms")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(500.0);
        return Ok(Step::Glide(point(p).ok_or_else(bad)?, ms / 1000.0));
    }
    if let Some(on) = o.get("cursor") {
        return Ok(Step::Cursor(on.as_bool().ok_or_else(bad)?));
    }
    // A step only the old reference side acted on: a no-op here.
    if o.contains_key("dom") {
        return Ok(Step::Wait(0.0));
    }
    Err(bad())
}

pub fn load(path: &Path) -> Result<Scene, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let v: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_owned);
    let id = s("id").unwrap_or_else(|| {
        path.file_stem()
            .map(|x| x.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    let vp = v.get("viewport");
    let num = |k: &str, d: f64| {
        vp.and_then(|o| o.get(k))
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(d) as f32
    };
    let viewport = Viewport {
        width: num("width", 860.0),
        height: num("height", 440.0),
        scale: num("scale", 1.5),
    };
    let html = match s("html") {
        Some(rel) => {
            let file = path.parent().unwrap_or(Path::new(".")).join(rel);
            let body = std::fs::read_to_string(&file)
                .map_err(|e| format!("{}: html {}: {e}", path.display(), file.display()))?;
            Some((file, body))
        }
        None => None,
    };
    let steps = v
        .get("steps")
        .and_then(|x| x.as_array())
        .map(|a| a.iter().map(parse_step).collect::<Result<Vec<_>, _>>())
        .transpose()
        .map_err(|e| format!("{}: {e}", path.display()))?
        .unwrap_or_default();
    Ok(Scene {
        path: path.to_path_buf(),
        id,
        scenario: s("scenario").unwrap_or_else(|| "demo".into()),
        os: s("os"),
        viewport,
        theme: s("theme"),
        locale: s("locale"),
        seed: v.get("seed").cloned(),
        streaming: v
            .get("streaming")
            .and_then(|x| x.as_bool())
            .unwrap_or(false),
        cs2: v.get("cs2").and_then(|x| x.as_array()).cloned(),
        steam_game: s("steamGame"),
        onboarding: v
            .get("onboarding")
            .and_then(|x| x.as_bool())
            .unwrap_or(false),
        fail: v
            .get("fail")
            .and_then(|x| x.as_object())
            .map(|o| {
                o.iter()
                    .filter_map(|(cmd, msg)| Some((cmd.clone(), msg.as_str()?.to_string())))
                    .collect()
            })
            .unwrap_or_default(),
        fail_once: v
            .get("failOnce")
            .and_then(|x| x.as_array())
            .map(|rows| {
                rows.iter()
                    .filter_map(|row| {
                        Some((
                            row.get("command")?.as_str()?.to_string(),
                            row.get("args").cloned().unwrap_or_default(),
                            row.get("message")?.as_str()?.to_string(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default(),
        setup: v.get("setup").and_then(|x| x.as_array()).cloned(),
        wallpaper: v
            .get("wallpaper")
            .map(|w| SceneWallpaper::parse(w, path))
            .transpose()
            .map_err(|e| format!("{}: {e}", path.display()))?,
        clipboard: s("clipboard").unwrap_or_default(),
        update: s("update"),
        html,
        record: v
            .get("record")
            .and_then(serde_json::Value::as_f64)
            .filter(|fps| *fps > 0.0),
        rest: v.get("rest").and_then(|x| x.as_bool()).unwrap_or(false),
        steps,
    })
}

/// A scene's `wallpaper`: `image` (a PNG next to the scene), its `rect` on
/// the virtual screen and the window's outer position, physical px. The
/// window's scale factor is the viewport's.
#[derive(Clone, Debug)]
pub struct SceneWallpaper {
    /// The `WallpaperSnapshot` the mock answers, its data URL included.
    pub snapshot: serde_json::Value,
    pub window: [i32; 2],
}

impl SceneWallpaper {
    fn parse(v: &serde_json::Value, scene: &Path) -> Result<Self, String> {
        use base64::Engine as _;
        let ints = |key: &str, n: usize| -> Result<Vec<i32>, String> {
            let list: Vec<i32> = v
                .get(key)
                .and_then(|x| x.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(serde_json::Value::as_i64)
                        .map(|x| x as i32)
                        .collect()
                })
                .unwrap_or_default();
            if list.len() == n {
                Ok(list)
            } else {
                Err(format!("wallpaper: `{key}` needs {n} integers"))
            }
        };
        let image = v
            .get("image")
            .and_then(|x| x.as_str())
            .ok_or("wallpaper: `image` missing")?;
        let file = scene.parent().unwrap_or(Path::new(".")).join(image);
        let bytes = std::fs::read(&file).map_err(|e| format!("read {}: {e}", file.display()))?;
        let rect = ints("rect", 4)?;
        let window = ints("window", 2)?;
        Ok(Self {
            snapshot: serde_json::json!({
                "dataUrl": format!(
                    "data:image/png;base64,{}",
                    base64::engine::general_purpose::STANDARD.encode(bytes)
                ),
                "x": rect[0],
                "y": rect[1],
                "width": rect[2],
                "height": rect[3],
            }),
            window: [window[0], window[1]],
        })
    }
}

/// `Ctrl+Shift`: the held modifiers.
fn modifiers(spec: &str) -> Result<Modifiers, String> {
    let mut modifiers = Modifiers::NONE;
    for m in spec.split('+').filter(|m| !m.is_empty()) {
        match m {
            "Ctrl" => {
                modifiers.ctrl = true;
                modifiers.command = true;
            }
            "Shift" => modifiers.shift = true,
            "Alt" => modifiers.alt = true,
            "Meta" => modifiers.mac_cmd = true,
            other => return Err(format!("unknown modifier {other} in {spec}")),
        }
    }
    Ok(modifiers)
}

/// `Ctrl+Shift+K`, `Enter`, `a`: the key event and the text it types, if any.
fn key_events(spec: &str) -> Result<Vec<Event>, String> {
    let (held, name) = match spec.rsplit_once('+') {
        // `Ctrl++` is Ctrl and the plus key.
        Some((held, "")) => (held.strip_suffix('+').unwrap_or(held), "+"),
        Some((held, name)) => (held, name),
        None => ("", spec),
    };
    let modifiers = modifiers(held)?;
    let key = if name == "ContextMenu" {
        crate::CONTEXT_MENU_KEY
    } else {
        Key::from_name(name)
            .or_else(|| Key::from_name(&name.to_uppercase()))
            .ok_or_else(|| format!("unknown key {name}"))?
    };
    let ev = |pressed| Event::Key {
        key,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers,
    };
    let mut out = vec![ev(true)];
    let typed = !(modifiers.ctrl || modifiers.alt || modifiers.mac_cmd);
    if typed {
        if name.chars().count() == 1 {
            let text = if modifiers.shift {
                name.to_uppercase()
            } else {
                name.to_owned()
            };
            out.push(Event::Text(text));
        } else if name == "Space" {
            out.push(Event::Text(" ".into()));
        }
    }
    out.push(ev(false));
    Ok(out)
}

enum Op {
    Wait(f64),
    Event(Event),
    Shot(String),
    DeepLink(String),
    Cursor(bool),
}

fn expand(steps: &[Step]) -> Result<VecDeque<Op>, String> {
    let mut ops = VecDeque::new();
    let mut pointer = pos2(0.0, 0.0);
    let button = |pos, button, pressed| {
        Op::Event(Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers: Modifiers::NONE,
        })
    };
    // The reference captures' rhythm: 40 ms between press and release.
    let press = |ops: &mut VecDeque<Op>, p: Pos2, b: PointerButton| {
        ops.push_back(button(p, b, true));
        ops.push_back(Op::Wait(0.04));
        ops.push_back(button(p, b, false));
    };
    for step in steps {
        match step {
            Step::Wait(s) => ops.push_back(Op::Wait(*s)),
            Step::Move(p) => {
                pointer = *p;
                ops.push_back(Op::Event(Event::PointerMoved(*p)));
            }
            Step::Click(p) | Step::DblClick(p) | Step::RClick(p) => {
                pointer = *p;
                ops.push_back(Op::Event(Event::PointerMoved(*p)));
                let b = if matches!(step, Step::RClick(_)) {
                    PointerButton::Secondary
                } else {
                    PointerButton::Primary
                };
                press(&mut ops, *p, b);
                if matches!(step, Step::DblClick(_)) {
                    press(&mut ops, *p, b);
                }
            }
            Step::Down(p) | Step::Up(p) => {
                pointer = *p;
                ops.push_back(Op::Event(Event::PointerMoved(*p)));
                ops.push_back(button(
                    *p,
                    PointerButton::Primary,
                    matches!(step, Step::Down(_)),
                ));
            }
            Step::Key(spec) => {
                for e in key_events(spec)? {
                    ops.push_back(Op::Event(e));
                }
            }
            Step::Text(text) => {
                for ch in text.chars() {
                    if ch == ' ' {
                        for e in key_events("Space")? {
                            ops.push_back(Op::Event(e));
                        }
                    } else {
                        ops.push_back(Op::Event(Event::Text(ch.to_string())));
                    }
                    ops.push_back(Op::Wait(0.03));
                }
            }
            Step::Scroll(p, dy, held) => {
                if *p != pointer {
                    pointer = *p;
                    ops.push_back(Op::Event(Event::PointerMoved(*p)));
                }
                // CSS deltaY > 0 scrolls the content up; egui's delta is
                // how the content moves.
                ops.push_back(Op::Event(Event::MouseWheel {
                    unit: MouseWheelUnit::Point,
                    delta: vec2(0.0, -dy),
                    phase: TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                    modifiers: *held,
                }));
            }
            Step::Shot(name) => ops.push_back(Op::Shot(name.clone())),
            Step::DeepLink(url) => ops.push_back(Op::DeepLink(url.clone())),
            Step::Glide(to, secs) => {
                let from = pointer;
                let n = (secs * 60.0).ceil().max(1.0) as usize;
                for i in 1..=n {
                    let t = i as f32 / n as f32;
                    // Eased in and out, like a hand.
                    let e = if t < 0.5 {
                        2.0 * t * t
                    } else {
                        1.0 - (-2.0 * t + 2.0).powi(2) / 2.0
                    };
                    ops.push_back(Op::Event(Event::PointerMoved(from + (*to - from) * e)));
                    ops.push_back(Op::Wait(secs / n as f64));
                }
                pointer = *to;
            }
            Step::Cursor(on) => ops.push_back(Op::Cursor(*on)),
        }
    }
    Ok(ops)
}

enum Phase {
    /// Next scene to set up.
    Next,
    /// Window resized and zoom set; waiting for the frame to match.
    Sizing {
        since: f64,
        resent: bool,
    },
    /// The screen exists; waiting for it to be ready, then a few frames.
    Settling {
        frames: u32,
    },
    Running,
    Done,
}

pub struct SceneRun {
    scenes: Vec<Scene>,
    out: PathBuf,
    index: usize,
    phase: Phase,
    ops: VecDeque<Op>,
    wake_at: f64,
    clock: Instant,
    pending_shot: Option<String>,
    /// Where the screenshot callback of `pending_shot` leaves the frame.
    shot: Arc<Mutex<Option<Arc<egui::ColorImage>>>>,
    build: Option<Scene>,
    /// `deeplink` URLs for the app, taken by the shell.
    links: Vec<String>,
    /// The recording of a `record` scene, once it runs.
    record: Option<Recorder>,
    /// The recorded frame whose screenshot is on its way: its index and
    /// what to draw over it.
    pending_frame: Option<(u64, Overlay)>,
    /// The steps ran out on the frame in flight: the recording ends once
    /// its screenshot is in.
    record_ending: bool,
}

impl SceneRun {
    pub fn new(scenes: Vec<Scene>, out: PathBuf) -> Self {
        Self {
            scenes,
            out,
            index: 0,
            phase: Phase::Next,
            ops: VecDeque::new(),
            wake_at: 0.0,
            clock: Instant::now(),
            pending_shot: None,
            shot: Arc::default(),
            build: None,
            links: Vec::new(),
            record: None,
            pending_frame: None,
            record_ending: false,
        }
    }

    pub fn scene(&self) -> Option<&Scene> {
        self.scenes.get(self.index)
    }

    /// A scene whose screen the shell must build now.
    pub fn take_build(&mut self) -> Option<Scene> {
        self.build.take()
    }

    /// The URLs the last `deeplink` steps delivered.
    pub fn take_links(&mut self) -> Vec<String> {
        std::mem::take(&mut self.links)
    }

    /// The window is being sized for the next scene: its zoom factor is
    /// the scene's device scale alone.
    pub fn holds_zoom(&self) -> bool {
        matches!(self.phase, Phase::Next | Phase::Sizing { .. }) || self.build.is_some()
    }

    /// The current scene cannot be drawn: count it and move on.
    pub fn skip(&mut self, why: &str) {
        if let Some(scene) = self.scenes.get(self.index) {
            fail(format!("{}: {why}", scene.id));
        }
        self.end_recording();
        self.index += 1;
        self.phase = Phase::Next;
        self.ops.clear();
    }

    /// Wait for the recording's frames to be written, and report.
    fn end_recording(&mut self) {
        self.pending_frame = None;
        let Some(rec) = self.record.take() else {
            return;
        };
        let (frames, fps) = (rec.frame, rec.fps);
        let errors = rec.finish();
        let id = self.scenes.get(self.index).map_or("", |s| s.id.as_str());
        for e in errors {
            fail(format!("{id}: {e}"));
        }
        println!("{id}: recorded {frames} frames at {fps} fps");
    }

    /// Inject this frame's events. `ready` is the current screen's own
    /// readiness (avatars uploaded); nothing runs before it.
    pub fn feed(&mut self, ctx: &egui::Context, raw: &mut RawInput, ready: bool) {
        // The window is never activated; egui must still treat it as focused
        // for text fields to take typed text, and the app as the foreground
        // window the user sees (the reference focuses its page the same way).
        raw.focused = true;
        if let Some(vp) = raw.viewports.get_mut(&egui::ViewportId::ROOT) {
            vp.focused = Some(true);
        }
        let now = self.clock.elapsed().as_secs_f64();
        let resting = matches!(self.phase, Phase::Running)
            && self.pending_shot.is_none()
            && now < self.wake_at
            && self.scenes.get(self.index).is_some_and(|s| s.rest);
        if resting {
            let left = std::time::Duration::from_secs_f64(self.wake_at - now);
            ctx.request_repaint_after(left);
        } else {
            ctx.request_repaint();
        }
        match self.phase {
            Phase::Done => {}
            Phase::Next => {
                let Some(scene) = self.scenes.get(self.index) else {
                    self.phase = Phase::Done;
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                    return;
                };
                let native = raw
                    .viewports
                    .get(&ViewportId::ROOT)
                    .and_then(|v| v.native_pixels_per_point)
                    .or_else(|| ctx.native_pixels_per_point())
                    .unwrap_or(1.0);
                let vp = scene.viewport;
                ctx.set_zoom_factor(vp.scale / native);
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(vec2(vp.width, vp.height)));
                match expand(&scene.steps) {
                    Ok(ops) => self.ops = ops,
                    Err(e) => {
                        self.skip(&e);
                        return;
                    }
                }
                // A busy PC can take over egui's 0.8 s to draw the frame
                // between a press and its release: still a click here.
                ctx.options_mut(|o| o.input_options.max_click_duration = f64::INFINITY);
                // A fresh pointer and fresh widget state for every scene.
                raw.events.push(Event::PointerGone);
                ctx.data_mut(|d| d.clear());
                crate::zoom::set_base(ctx, vp.scale / native);
                ctx.clear_animations();
                self.phase = Phase::Sizing {
                    since: now,
                    resent: false,
                };
            }
            Phase::Sizing { since, resent } => {
                let Some(scene) = self.scenes.get(self.index) else {
                    return;
                };
                let vp = scene.viewport;
                let rect = ctx.content_rect();
                let zoomed = (ctx.pixels_per_point() - vp.scale).abs() < 1e-4;
                let fits = zoomed
                    && (rect.width() - vp.width).abs() < 0.01
                    && (rect.height() - vp.height).abs() < 0.01;
                if !fits && zoomed && !resent {
                    // The size went out with the old zoom: ask again in points
                    // of the new one.
                    ctx.send_viewport_cmd(ViewportCommand::InnerSize(vec2(vp.width, vp.height)));
                    self.phase = Phase::Sizing {
                        since,
                        resent: true,
                    };
                } else if fits {
                    self.build = Some(scene.clone());
                    self.phase = Phase::Settling { frames: 0 };
                } else if now - since > 5.0 {
                    self.skip(&format!(
                        "window never reached {}x{} at {} (got {:.1}x{:.1} at {})",
                        vp.width,
                        vp.height,
                        vp.scale,
                        rect.width(),
                        rect.height(),
                        ctx.pixels_per_point()
                    ));
                }
            }
            Phase::Settling { frames } => {
                if self.build.is_some() {
                    return;
                }
                if !ready {
                    return;
                }
                // Two frames with everything uploaded, then the clock starts.
                if frames < 2 {
                    self.phase = Phase::Settling { frames: frames + 1 };
                    return;
                }
                self.phase = Phase::Running;
                self.wake_at = now;
                if let Some(fps) = self.scenes.get(self.index).and_then(|s| s.record) {
                    let base = raw.time.unwrap_or_else(|| ctx.input(|i| i.time));
                    self.record = Some(Recorder::new(fps, now, base));
                    self.wake_at = 0.0;
                    self.record_frame(ctx, raw, now);
                } else {
                    self.run_ops(ctx, raw, now);
                }
            }
            Phase::Running if self.record.is_some() => self.record_frame(ctx, raw, now),
            Phase::Running => self.run_ops(ctx, raw, now),
        }
        if let Some(scene) = self.scenes.get(self.index) {
            crate::clipboard::stage(ctx, &scene.clipboard, &mut raw.events);
        }
    }

    /// One frame of a recording: the last frame queued for writing, then,
    /// once the wall clock reaches the next one, its time handed to egui,
    /// the steps due by then run, and its screenshot asked for.
    fn record_frame(&mut self, ctx: &egui::Context, raw: &mut RawInput, wall: f64) {
        self.collect_frame();
        if self.record_ending && self.pending_frame.is_none() {
            self.record_ending = false;
            self.end_recording();
            self.index += 1;
            self.phase = Phase::Next;
            return;
        }
        let Some(rec) = &mut self.record else { return };
        let due = rec.start_wall + rec.frame_time();
        if self.pending_frame.is_some() || wall < due {
            raw.time = Some(rec.last_time);
            if self.pending_frame.is_none() {
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(due - wall));
            }
            return;
        }
        let at = rec.frame_time();
        rec.last_time = rec.base_time + at;
        raw.time = Some(rec.last_time);
        raw.predicted_dt = (1.0 / rec.fps) as f32;
        let index = self.index;
        self.run_ops(ctx, raw, at);
        if self.index != index {
            // The steps ran out, the last one on this frame: take it, then
            // end the recording once its screenshot is in.
            self.index = index;
            self.phase = Phase::Running;
            self.record_ending = true;
        }
        let Some(rec) = &mut self.record else { return };
        self.pending_frame = Some((rec.frame, rec.overlay(at)));
        rec.frame += 1;
        let (slot, ctx2) = (Arc::clone(&self.shot), ctx.clone());
        ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::ScreenshotCallback::new(
            move |image| {
                *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(image);
                ctx2.request_repaint();
            },
        )));
    }

    /// Queue the recorded frame whose screenshot arrived, if any.
    fn collect_frame(&mut self) {
        if self.pending_frame.is_none() {
            return;
        }
        let image = self.shot.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some(image) = image else { return };
        let Some((frame, overlay)) = self.pending_frame.take() else {
            return;
        };
        let (Some(scene), Some(rec)) = (self.scenes.get(self.index), &mut self.record) else {
            return;
        };
        let want = scene.viewport.pixels();
        if image.size != want {
            fail(format!(
                "{}/frame {frame}: {}x{}, expected {}x{}",
                scene.id, image.size[0], image.size[1], want[0], want[1]
            ));
        }
        let dir = self.out.join(&scene.id);
        if frame == 0 {
            if let Err(e) = std::fs::create_dir_all(&dir) {
                fail(format!("{}: {e}", dir.display()));
            }
        }
        let copies = std::mem::take(&mut rec.shots)
            .into_iter()
            .map(|name| dir.join(format!("{name}.png")))
            .collect();
        rec.write(
            dir.join(format!("frame-{frame:05}.png")),
            image,
            overlay,
            scene.viewport.scale,
            copies,
        );
    }

    fn run_ops(&mut self, ctx: &egui::Context, raw: &mut RawInput, now: f64) {
        if self.pending_shot.is_some() {
            return;
        }
        while now >= self.wake_at {
            let Some(op) = self.ops.pop_front() else {
                self.index += 1;
                self.phase = Phase::Next;
                return;
            };
            match op {
                Op::Wait(secs) => {
                    // A recording keeps its waits on schedule: its frames
                    // are whole steps of its clock, and a wait counted from
                    // the frame would stretch every glide.
                    if self.record.is_some() {
                        self.wake_at += secs;
                        if self.wake_at > now {
                            return;
                        }
                    } else {
                        self.wake_at = now + secs;
                        return;
                    }
                }
                Op::Event(e) => {
                    let is_press = matches!(e, Event::PointerButton { pressed: true, .. });
                    // Scene coordinates are viewport CSS px; under the UI
                    // zoom the app's points are smaller. A scaled stage
                    // moves every event into it already.
                    let k = if crate::zoom::upscaled(ctx) {
                        1.0
                    } else {
                        1.0 / crate::zoom::ui(ctx)
                    };
                    let e = match e {
                        Event::PointerMoved(p) => Event::PointerMoved((p.to_vec2() * k).to_pos2()),
                        Event::PointerButton {
                            pos,
                            button,
                            pressed,
                            modifiers,
                        } => Event::PointerButton {
                            pos: (pos.to_vec2() * k).to_pos2(),
                            button,
                            pressed,
                            modifiers,
                        },
                        e => e,
                    };
                    if let Some(rec) = &mut self.record {
                        match &e {
                            Event::PointerMoved(p) => rec.pointer_to((p.to_vec2() / k).to_pos2()),
                            Event::PointerButton {
                                pos, pressed: true, ..
                            } => rec.press((pos.to_vec2() / k).to_pos2(), now),
                            _ => {}
                        }
                    }
                    raw.events.push(e);
                    if is_press {
                        return;
                    }
                }
                Op::Shot(name) if self.record.is_some() => {
                    // This frame is the shot: what follows waits for the
                    // next one.
                    if let Some(rec) = &mut self.record {
                        rec.shots.push(name);
                    }
                    return;
                }
                Op::Cursor(on) => {
                    if let Some(rec) = &mut self.record {
                        rec.show_cursor(on, now);
                    }
                }
                Op::Shot(name) => {
                    let (slot, ctx2) = (Arc::clone(&self.shot), ctx.clone());
                    ctx.send_viewport_cmd(ViewportCommand::Screenshot(
                        egui::ScreenshotCallback::new(move |image| {
                            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(image);
                            ctx2.request_repaint();
                        }),
                    ));
                    self.pending_shot = Some(name);
                    return;
                }
                Op::DeepLink(url) => {
                    self.links.push(url);
                    ctx.request_repaint();
                }
            }
        }
    }

    /// Write the screenshot that arrived this frame, if any.
    pub fn collect(&mut self) {
        let Some(name) = self.pending_shot.clone() else {
            return;
        };
        let image = self.shot.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some(image) = image else { return };
        self.pending_shot = None;
        let Some(scene) = self.scenes.get(self.index) else {
            return;
        };
        let dir = self.out.join(&scene.id);
        let path = dir.join(format!("{name}.png"));
        let want = scene.viewport.pixels();
        if image.size != want {
            fail(format!(
                "{}/{name}: frame {}x{}, expected {}x{}",
                scene.id, image.size[0], image.size[1], want[0], want[1]
            ));
        }
        let written = std::fs::create_dir_all(&dir)
            .map_err(|e| e.to_string())
            .and_then(|()| crate::bench::write_png(&path, &image));
        match written {
            Ok(()) => println!(
                "{}/{name}.png {}x{}",
                scene.id, image.size[0], image.size[1]
            ),
            Err(e) => fail(format!("{}: {e}", path.display())),
        }
        crate::bench::mark_with(
            "shot",
            &format!(
                "\"scene\":\"{}\",\"name\":\"{name}\",\"w\":{},\"h\":{}",
                scene.id, image.size[0], image.size[1]
            ),
        );
    }
}

impl Screen {
    /// The screen a scene asks for: its `html` fragment, or the app on the
    /// mock with the scene's scenario, OS, theme, locale and seed.
    pub fn for_scene(ctx: &egui::Context, scene: &Scene) -> Result<Screen, String> {
        if let Some((_, html)) = &scene.html {
            return Ok(Screen::Primitives(Primitives::parse(html)?));
        }
        let data_dir = scene.data_dir();
        let data_dir = std::path::absolute(&data_dir).unwrap_or(data_dir);
        // parity/data sits in crates/accshift-egui: the repo is four up.
        let repo_root = data_dir.ancestors().nth(4).map(Path::to_path_buf);
        let setup = MockSetup {
            scenario: scene.scenario.clone(),
            os: scene.os.clone(),
            theme: scene.theme.clone(),
            locale: scene.locale.clone(),
            seed: scene.seed.clone(),
            streaming: scene.streaming,
            cs2: scene.cs2.clone(),
            steam_game: scene.steam_game.clone(),
            onboarding: scene.onboarding,
            failures: scene.fail.clone(),
            failures_once: scene.fail_once.clone(),
            setup: scene.setup.clone(),
            wallpaper: scene
                .wallpaper
                .as_ref()
                .map(|w| (w.snapshot.clone(), w.window, scene.viewport.scale)),
            update: scene.update.clone(),
            data_dir,
            repo_root,
        };
        Ok(Screen::App(Box::new(AppModel::mock(ctx, setup)?)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spike_scene_parses() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("parity/scenes/spike-main.json");
        let scene = load(&path).unwrap();
        assert_eq!(scene.id, "spike-main");
        assert_eq!(scene.viewport.pixels(), [1290, 660]);
        let shots = scene
            .steps
            .iter()
            .filter(|s| matches!(s, Step::Shot(_)))
            .count();
        assert_eq!(shots, 8);
        assert_eq!(scene.steps[0], Step::Wait(0.6));
    }

    // Regression: a frame over 0.8 s between the press and the release lost
    // the click, and the scene shot the screen before it.
    #[test]
    fn a_slow_frame_never_loses_a_click() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("parity/scenes/spike-main.json");
        let ctx = egui::Context::default();
        let mut run = SceneRun::new(vec![load(&path).unwrap()], PathBuf::new());
        run.feed(&ctx, &mut RawInput::default(), true);

        let at = pos2(20.0, 20.0);
        let button = |pressed| Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let mut clicked = false;
        for (time, event) in [
            (0.0, Event::PointerMoved(at)),
            (0.1, button(true)),
            (3.0, button(false)),
        ] {
            let input = RawInput {
                time: Some(time),
                events: vec![event],
                ..RawInput::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                let area = egui::Rect::from_min_size(Pos2::ZERO, vec2(100.0, 100.0));
                let target = ui.interact(area, egui::Id::unique("target"), egui::Sense::click());
                clicked |= target.clicked();
            });
            output.textures_delta.clear();
        }
        assert!(clicked);
    }

    #[test]
    fn keys_expand_to_events() {
        let ev = key_events("Ctrl+K").unwrap();
        assert_eq!(ev.len(), 2);
        let ev = key_events("a").unwrap();
        assert!(matches!(&ev[1], Event::Text(t) if t == "a"));
        assert!(key_events("Hyper+K").is_err());
    }

    #[test]
    fn a_glide_moves_in_eased_steps_and_lands_on_its_point() {
        let steps = [
            parse_step(&serde_json::json!({ "move": [0, 0] })).unwrap(),
            parse_step(&serde_json::json!({ "glide": [100, 50], "ms": 100 })).unwrap(),
            parse_step(&serde_json::json!({ "cursor": false })).unwrap(),
        ];
        assert_eq!(steps[1], Step::Glide(pos2(100.0, 50.0), 0.1));
        let ops = expand(&steps).unwrap();
        let moves: Vec<Pos2> = ops
            .iter()
            .filter_map(|op| match op {
                Op::Event(Event::PointerMoved(p)) => Some(*p),
                _ => None,
            })
            .collect();
        // The first move, then 6 for 100 ms at 60 a second.
        assert_eq!(moves.len(), 7);
        assert_eq!(*moves.last().unwrap(), pos2(100.0, 50.0));
        // Slow, then fast, then slow.
        let first = moves[1].x - moves[0].x;
        let middle = moves[4].x - moves[3].x;
        assert!(first < middle, "{moves:?}");
        let waited: f64 = ops
            .iter()
            .map(|op| if let Op::Wait(s) = op { *s } else { 0.0 })
            .sum();
        assert!((waited - 0.1).abs() < 1e-9);
        assert!(matches!(ops.back(), Some(Op::Cursor(false))));
    }

    #[test]
    fn record_reads_its_rate() {
        let dir = std::env::temp_dir().join(format!("accshift-record-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("r.json");
        std::fs::write(&file, r#"{ "id": "r", "record": 30, "steps": [] }"#).unwrap();
        assert_eq!(load(&file).unwrap().record, Some(30.0));
        std::fs::write(&file, r#"{ "id": "r", "steps": [] }"#).unwrap();
        assert_eq!(load(&file).unwrap().record, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fail_once_reads_its_rows() {
        let dir = std::env::temp_dir().join(format!("accshift-fail-once-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("f.json");
        std::fs::write(
            &file,
            r#"{ "id": "f", "steps": [], "failOnce": [
                { "command": "platform_switch_account", "args": { "platformId": "roblox" }, "message": "no" }
            ] }"#,
        )
        .unwrap();
        assert_eq!(
            load(&file).unwrap().fail_once,
            vec![(
                "platform_switch_account".to_string(),
                serde_json::json!({ "platformId": "roblox" }),
                "no".to_string()
            )]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
