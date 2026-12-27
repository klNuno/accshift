//! Headless frame benchmark (ui + tessellate), throwaway and not shipped.

#[cfg(not(feature = "harness"))]
fn main() {
    eprintln!("build with --features harness");
}

#[cfg(feature = "harness")]
fn main() {
    bench::run();
}

#[cfg(feature = "harness")]
mod bench {
    use std::hint::black_box;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use accshift_egui::harness;
    use accshift_egui::screens::Screen;
    use egui::{
        pos2, vec2, Context, Event, Modifiers, MouseWheelUnit, PointerButton, Pos2, RawInput,
        Rect, TouchPhase, ViewportId,
    };

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    mod prof {
        use std::collections::HashMap;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        const CAP: usize = 262_144;
        static ACTIVE: AtomicBool = AtomicBool::new(false);
        static IDX: AtomicUsize = AtomicUsize::new(0);
        static SAMPLES: [AtomicUsize; CAP] = [const { AtomicUsize::new(0) }; CAP];

        extern "C" fn on_sigprof(
            _sig: libc::c_int,
            _info: *mut libc::siginfo_t,
            ucontext: *mut libc::c_void,
        ) {
            if !ACTIVE.load(Ordering::Relaxed) {
                return;
            }
            let uc = unsafe { &*(ucontext as *const libc::ucontext_t) };
            let rip = uc.uc_mcontext.gregs[libc::REG_RIP as usize] as usize;
            let i = IDX.fetch_add(1, Ordering::Relaxed);
            if i < CAP {
                SAMPLES[i].store(rip, Ordering::Relaxed);
            }
        }

        pub fn start() {
            unsafe {
                let mut sa: libc::sigaction = std::mem::zeroed();
                sa.sa_sigaction = on_sigprof as *const () as usize;
                sa.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
                libc::sigemptyset(&mut sa.sa_mask);
                libc::sigaction(libc::SIGPROF, &sa, std::ptr::null_mut());
                let it = libc::itimerval {
                    it_interval: libc::timeval {
                        tv_sec: 0,
                        tv_usec: 500,
                    },
                    it_value: libc::timeval {
                        tv_sec: 0,
                        tv_usec: 500,
                    },
                };
                libc::setitimer(libc::ITIMER_PROF, &it, std::ptr::null_mut());
            }
        }

        pub fn set_active(on: bool) {
            ACTIVE.store(on, Ordering::Relaxed);
        }

        pub fn stop_and_report() {
            ACTIVE.store(false, Ordering::Relaxed);
            unsafe {
                let zero: libc::itimerval = std::mem::zeroed();
                libc::setitimer(libc::ITIMER_PROF, &zero, std::ptr::null_mut());
            }
            let n = IDX.load(Ordering::Relaxed).min(CAP);
            if n == 0 {
                println!("PROFILE: 0 samples");
                return;
            }
            // Find executable PIE load base via dladdr on our own function.
            let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
            let base = if unsafe { libc::dladdr(start as *const libc::c_void, &mut info) } != 0 {
                info.dli_fbase as usize
            } else {
                0
            };
            let mut by_addr: HashMap<usize, usize> = HashMap::new();
            for s in &SAMPLES[..n] {
                let rip = s.load(Ordering::Relaxed);
                *by_addr.entry(rip).or_default() += 1;
            }
            // Group by symbol using addr2line on relative offsets for executable addresses,
            // falling back to dladdr for shared libraries.
            let mut exe_addrs: Vec<(usize, usize)> = Vec::new();
            let mut by_sym: HashMap<String, usize> = HashMap::new();
            for (&rip, &cnt) in &by_addr {
                let mut dli: libc::Dl_info = unsafe { std::mem::zeroed() };
                if unsafe { libc::dladdr(rip as *const libc::c_void, &mut dli) } != 0
                    && dli.dli_fbase as usize == base
                {
                    exe_addrs.push((rip - base, cnt));
                } else {
                    let name = if !dli.dli_sname.is_null() {
                        unsafe { std::ffi::CStr::from_ptr(dli.dli_sname) }
                            .to_string_lossy()
                            .into_owned()
                    } else if !dli.dli_fname.is_null() {
                        format!(
                            "[{}]",
                            unsafe { std::ffi::CStr::from_ptr(dli.dli_fname) }.to_string_lossy()
                        )
                    } else {
                        format!("0x{rip:x}")
                    };
                    *by_sym.entry(name).or_default() += cnt;
                }
            }
            if !exe_addrs.is_empty() {
                let mut child = std::process::Command::new("addr2line")
                    .args(["-f", "-C", "-e", "/proc/self/exe"])
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .spawn();
                if let Ok(ref mut child) = child {
                    use std::io::Write;
                    if let Some(mut stdin) = child.stdin.take() {
                        for &(off, _) in &exe_addrs {
                            let _ = writeln!(stdin, "0x{off:x}");
                        }
                    }
                    if let Ok(out) = child.wait_with_output() {
                        let s = String::from_utf8_lossy(&out.stdout);
                        let mut lines = s.lines();
                        for &(_, cnt) in &exe_addrs {
                            let func = lines.next().unwrap_or("??");
                            let _loc = lines.next();
                            *by_sym.entry(func.to_string()).or_default() += cnt;
                        }
                    }
                } else {
                    for &(off, cnt) in &exe_addrs {
                        *by_sym.entry(format!("exe+0x{off:x}")).or_default() += cnt;
                    }
                }
            }
            let mut rows: Vec<(String, usize)> = by_sym.into_iter().collect();
            rows.sort_by(|a, b| b.1.cmp(&a.1));
            println!("\nPROFILE (SIGPROF 2kHz, {n} samples):");
            for (sym, cnt) in rows.into_iter().take(25) {
                println!("{:6.2}%  {:6}  {}", cnt as f64 * 100.0 / n as f64, cnt, sym);
            }
        }
    }

    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    mod prof {
        pub fn start() {}
        pub fn set_active(_on: bool) {}
        pub fn stop_and_report() {}
    }

    struct Runner {
        ctx: Context,
        screen: Screen,
        size: egui::Vec2,
        scale: f32,
        time: f64,
        events: Vec<Event>,
    }

    impl Runner {
        fn new(scene_name: &str) -> Self {
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("parity/scenes")
                .join(format!("{scene_name}.json"));
            let scene = harness::load(&path).expect("load scene");
            let size = vec2(scene.viewport.width, scene.viewport.height);
            let scale = scene.viewport.scale;
            let ctx = Context::default();
            let screen = Screen::for_scene(&ctx, &scene).expect("build screen");
            let mut r = Self {
                ctx,
                screen,
                size,
                scale,
                time: 0.0,
                events: Vec::new(),
            };
            r.step_real();
            r
        }

        fn make_input(&mut self) -> RawInput {
            let mut input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
                time: Some(self.time),
                events: std::mem::take(&mut self.events),
                ..Default::default()
            };
            input
                .viewports
                .entry(ViewportId::ROOT)
                .or_default()
                .native_pixels_per_point = Some(self.scale);
            input
        }

        fn step_real(&mut self) {
            self.time += 1.0 / 60.0;
            let input = self.make_input();
            let screen = &mut self.screen;
            let mut out = self.ctx.run_ui(input, |ui| screen.ui(ui));
            out.textures_delta.clear();
            let prims = self.ctx.tessellate(out.shapes, out.pixels_per_point);
            black_box(prims);
        }

        fn settle(&mut self) {
            let deadline = Instant::now() + Duration::from_secs(20);
            let mut streak = 0;
            while streak < 3 {
                assert!(Instant::now() < deadline, "never settled");
                self.step_real();
                streak = if self.screen.ready() { streak + 1 } else { 0 };
                std::thread::sleep(Duration::from_millis(4));
            }
            // Extra frames to let entrance animations and fades complete on synthetic clock.
            for _ in 0..80 {
                self.step_real();
            }
        }

        fn send(&mut self, ev: Event) {
            self.events.push(ev);
        }

        fn click(&mut self, at: Pos2) {
            self.send(Event::PointerMoved(at));
            self.step_real();
            for pressed in [true, false] {
                self.send(Event::PointerButton {
                    pos: at,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                });
                self.step_real();
            }
            self.send(Event::PointerMoved(pos2(250.0, 18.0)));
            self.step_real();
            self.settle();
        }

        fn measure_frame(&mut self, check: bool, profile: bool, hash: &mut u64) -> (f64, f64, usize) {
            self.time += 1.0 / 60.0;
            let input = self.make_input();
            let screen = &mut self.screen;
            if profile {
                prof::set_active(true);
            }
            let t0 = Instant::now();
            let mut out = self.ctx.run_ui(input, |ui| screen.ui(ui));
            let t1 = Instant::now();
            let n_shapes = out.shapes.len();
            out.textures_delta.clear();
            let prims = self.ctx.tessellate(out.shapes, out.pixels_per_point);
            let t2 = Instant::now();
            if profile {
                prof::set_active(false);
            }
            if check {
                hash_prims(hash, &prims);
            }
            black_box(prims);
            let ui_ms = (t1 - t0).as_secs_f64() * 1000.0;
            let tess_ms = (t2 - t1).as_secs_f64() * 1000.0;
            (ui_ms, tess_ms, n_shapes)
        }
    }

    fn hash_prims(h: &mut u64, prims: &[egui::ClippedPrimitive]) {
        let mut mix = |v: u64| {
            *h ^= v;
            *h = h.wrapping_mul(0x100000001b3);
        };
        mix(prims.len() as u64);
        for p in prims {
            mix(p.clip_rect.min.x.to_bits() as u64);
            mix(p.clip_rect.min.y.to_bits() as u64);
            mix(p.clip_rect.max.x.to_bits() as u64);
            mix(p.clip_rect.max.y.to_bits() as u64);
            if let egui::epaint::Primitive::Mesh(m) = &p.primitive {
                mix(m.vertices.len() as u64);
                mix(m.indices.len() as u64);
                for v in &m.vertices {
                    mix(v.pos.x.to_bits() as u64);
                    mix(v.pos.y.to_bits() as u64);
                    mix(v.uv.x.to_bits() as u64);
                    mix(v.uv.y.to_bits() as u64);
                    mix(u32::from_le_bytes(v.color.to_array()) as u64);
                }
                for &idx in &m.indices {
                    mix(idx as u64);
                }
            }
        }
    }

    fn pct(sorted: &[f64], p: f64) -> f64 {
        let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
        sorted[idx.min(sorted.len() - 1)]
    }

    struct Stats {
        ui: Vec<f64>,
        tess: Vec<f64>,
        total: Vec<f64>,
        shapes: usize,
        hash: u64,
    }

    impl Stats {
        fn new(cap: usize) -> Self {
            Self {
                ui: Vec::with_capacity(cap),
                tess: Vec::with_capacity(cap),
                total: Vec::with_capacity(cap),
                shapes: 0,
                hash: 0xcbf29ce484222325,
            }
        }

        fn push(&mut self, ui: f64, tess: f64, shapes: usize) {
            self.ui.push(ui);
            self.tess.push(tess);
            self.total.push(ui + tess);
            self.shapes = shapes;
        }

        fn extend_from(&mut self, other: &Stats) {
            self.ui.extend_from_slice(&other.ui);
            self.tess.extend_from_slice(&other.tess);
            self.total.extend_from_slice(&other.total);
            self.shapes = other.shapes;
            self.hash ^= other.hash;
        }

        fn report(&self, name: &str, check: bool) {
            let mut ui = self.ui.clone();
            let mut tess = self.tess.clone();
            let mut total = self.total.clone();
            ui.sort_by(f64::total_cmp);
            tess.sort_by(f64::total_cmp);
            total.sort_by(f64::total_cmp);
            if check {
                println!(
                    "{:<14} ui={:.3}ms (p90 {:.3})  tess={:.3}ms (p90 {:.3})  sum={:.3}ms (p90 {:.3})  shapes={} hash={:016x}",
                    name,
                    pct(&ui, 0.5),
                    pct(&ui, 0.9),
                    pct(&tess, 0.5),
                    pct(&tess, 0.9),
                    pct(&total, 0.5),
                    pct(&total, 0.9),
                    self.shapes,
                    self.hash,
                );
            } else {
                println!(
                    "{:<14} ui={:.3}ms (p90 {:.3})  tess={:.3}ms (p90 {:.3})  sum={:.3}ms (p90 {:.3})  shapes={}",
                    name,
                    pct(&ui, 0.5),
                    pct(&ui, 0.9),
                    pct(&tess, 0.5),
                    pct(&tess, 0.9),
                    pct(&total, 0.5),
                    pct(&total, 0.9),
                    self.shapes,
                );
            }
        }
    }

    fn run_grid_idle(frames: usize, check: bool, profile: bool) -> Stats {
        let mut r = Runner::new("workspace-glass-dark-100");
        r.settle();
        r.send(Event::PointerMoved(pos2(250.0, 18.0)));
        for _ in 0..40 {
            r.step_real();
        }
        let mut s = Stats::new(frames);
        for _ in 0..frames {
            let (u, t, sh) = r.measure_frame(check, profile, &mut s.hash);
            s.push(u, t, sh);
        }
        s
    }

    fn run_grid_hover(frames: usize, check: bool, profile: bool) -> Stats {
        let mut r = Runner::new("workspace-glass-dark-100");
        r.settle();
        let points = [
            pos2(205.0, 152.0),
            pos2(315.0, 152.0),
            pos2(425.0, 152.0),
            pos2(95.0, 152.0),
        ];
        for i in 0..40 {
            if i % 10 == 0 {
                r.send(Event::PointerMoved(points[(i / 10) % points.len()]));
            }
            r.step_real();
        }
        let mut s = Stats::new(frames);
        for i in 0..frames {
            if i % 15 == 0 {
                r.send(Event::PointerMoved(points[(i / 15) % points.len()]));
            }
            let (u, t, sh) = r.measure_frame(check, profile, &mut s.hash);
            s.push(u, t, sh);
        }
        s
    }

    fn run_grid_scroll(frames: usize, check: bool, profile: bool) -> Stats {
        let mut r = Runner::new("workspace-glass-dark-100");
        r.settle();
        r.send(Event::PointerMoved(pos2(430.0, 260.0)));
        for _ in 0..40 {
            r.step_real();
        }
        let mut s = Stats::new(frames);
        for i in 0..frames {
            let dir = if (i / 40) % 2 == 0 { -24.0 } else { 24.0 };
            r.send(Event::MouseWheel {
                unit: MouseWheelUnit::Point,
                delta: vec2(0.0, dir),
                phase: TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: Modifiers::NONE,
            });
            let (u, t, sh) = r.measure_frame(check, profile, &mut s.hash);
            s.push(u, t, sh);
        }
        s
    }

    fn run_settings(frames: usize, check: bool, profile: bool) -> Stats {
        let mut r = Runner::new("settings-glass-dark-100");
        r.settle();
        r.click(pos2(87.0, 18.0));
        for _ in 0..40 {
            r.step_real();
        }
        let mut s = Stats::new(frames);
        for _ in 0..frames {
            let (u, t, sh) = r.measure_frame(check, profile, &mut s.hash);
            s.push(u, t, sh);
        }
        s
    }

    fn run_list(frames: usize, check: bool, profile: bool) -> Stats {
        let mut r = Runner::new("list-glass-dark-100");
        r.settle();
        r.click(pos2(816.0, 60.0));
        r.click(pos2(300.0, 159.0));
        for _ in 0..40 {
            r.step_real();
        }
        let mut s = Stats::new(frames);
        for _ in 0..frames {
            let (u, t, sh) = r.measure_frame(check, profile, &mut s.hash);
            s.push(u, t, sh);
        }
        s
    }

    pub fn run() {
        let mut scenario = String::from("all");
        let mut frames = 400usize;
        let mut check = false;
        let mut profile = false;
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--scenario" => {
                    if let Some(v) = args.next() {
                        scenario = v;
                    }
                }
                "--frames" => {
                    if let Some(v) = args.next() {
                        frames = v.parse().expect("valid --frames");
                    }
                }
                "--check" => {
                    check = true;
                }
                "--profile" => {
                    profile = true;
                }
                _ => {}
            }
        }
        let list: Vec<(&str, fn(usize, bool, bool) -> Stats)> = match scenario.as_str() {
            "all" => vec![
                ("grid-idle", run_grid_idle),
                ("grid-hover", run_grid_hover),
                ("grid-scroll", run_grid_scroll),
                ("settings", run_settings),
                ("list", run_list),
            ],
            "grid-idle" => vec![("grid-idle", run_grid_idle)],
            "grid-hover" => vec![("grid-hover", run_grid_hover)],
            "grid-scroll" => vec![("grid-scroll", run_grid_scroll)],
            "settings" => vec![("settings", run_settings)],
            "list" => vec![("list", run_list)],
            other => panic!("unknown scenario: {other}"),
        };
        if profile {
            prof::start();
        }
        let mut all = Stats::new(frames * list.len());
        for (name, f) in list {
            let st = f(frames, check, profile);
            st.report(name, check);
            all.extend_from(&st);
        }
        if scenario == "all" {
            all.report("ALL", check);
        }
        if profile {
            prof::stop_and_report();
        }
    }
}
