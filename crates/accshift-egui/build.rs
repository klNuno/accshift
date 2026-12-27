// Windows startup: the loader maps every statically imported DLL before
// `main`. A bare Rust exe reaches `main` in about 13 ms here; this one took 31.
// The DLLs below are only needed for accessibility clients (UI Automation),
// links and COM, never for the first frame, so they load on first call.
//
// The exe also gets what `tauri build` gives `accshift-gui.exe`: the VC
// runtime linked statically, and its icon, version and manifest resources.
mod build_icons;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    build_icons::generate();
    compress_fonts();
    let windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    if !(windows && msvc) {
        return;
    }
    for dll in [
        "uiautomationcore.dll",
        "shell32.dll",
        "shlwapi.dll",
        "ole32.dll",
        "oleaut32.dll",
        "combase.dll",
        "comdlg32.dll",
        "crypt32.dll",
        "pdh.dll",
        "powrprof.dll",
        "psapi.dll",
        "ws2_32.dll",
        "bcrypt.dll",
    ] {
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{dll}");
    }
    println!("cargo:rustc-link-arg-bins=delayimp.lib");
    // Release only, as `tauri build` did: the stub library's search path
    // reaches every link of the build, the doctests of the other workspace
    // crates included, which then lose the C++ frame handler.
    if std::env::var("PROFILE").as_deref() == Ok("release") {
        static_vcruntime();
    }
    resources();
}

/// tauri-build's `static_vcruntime::build`, which the Tauri CLI turns on
/// for every build (`STATIC_VCRUNTIME=true`): vcruntime linked in, the UCRT
/// left to Windows, so the exe starts without the VC++ redistributable.
fn static_vcruntime() {
    // The hard-coded msvcrt.lib, replaced by a (mostly) empty object file.
    let machine: &[u8] = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86_64") => &[0x64, 0x86],
        Ok("x86") => &[0x4C, 0x01],
        _ => return,
    };
    let bytes: &[u8] = &[
        1, 0, 94, 3, 96, 98, 60, 0, 0, 0, 1, 0, 0, 0, 0, 0, 132, 1, 46, 100, 114, 101, 99, 116,
        118, 101, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 60, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 10, 16, 0, 46, 100, 114, 101, 99, 116, 118, 101, 0, 0, 0, 0, 1, 0, 0, 0, 3, 0, 4, 0,
        0, 0,
    ];
    let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR");
    let lib = std::path::Path::new(&out_dir).join("msvcrt.lib");
    std::fs::write(&lib, [machine, bytes].concat()).expect("msvcrt.lib");
    println!("cargo:rustc-link-search=native={out_dir}");
    for lib in [
        "libvcruntimed.lib",
        "vcruntime.lib",
        "vcruntimed.lib",
        "libcmtd.lib",
        "msvcrt.lib",
        "msvcrtd.lib",
        "libucrt.lib",
        "libucrtd.lib",
    ] {
        println!("cargo:rustc-link-arg=/NODEFAULTLIB:{lib}");
    }
    for lib in ["libcmt.lib", "libvcruntime.lib", "ucrt.lib"] {
        println!("cargo:rustc-link-arg=/DEFAULTLIB:{lib}");
    }
}

/// The exe's resource file, from the tauri.conf.json the installer is
/// bundled with: the icon as resource 32512, the version
/// info and the Common Controls 6 manifest.
fn resources() {
    let conf_path = std::path::Path::new("tauri.conf.json");
    let icon = std::path::Path::new("icons").join("icon.ico");
    println!("cargo:rerun-if-changed={}", conf_path.display());
    println!("cargo:rerun-if-changed={}", icon.display());
    let conf: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(conf_path).expect("tauri.conf.json"))
            .expect("tauri.conf.json");
    let text = |key: &str| conf[key].as_str().expect(key).to_string();
    let (version, product, identifier) = (text("version"), text("productName"), text("identifier"));
    let mut res = tauri_winres::WindowsResource::new();
    res.set_manifest(MANIFEST);
    // `to_winres_version`: no build metadata in the app's versions.
    let parts: Vec<u64> = version
        .split('.')
        .map(|p| p.parse().expect("numeric version"))
        .collect();
    let packed = (parts[0] << 48) | (parts[1] << 32) | (parts[2] << 16);
    res.set_version_info(tauri_winres::VersionInfo::FILEVERSION, packed);
    res.set_version_info(tauri_winres::VersionInfo::PRODUCTVERSION, packed);
    res.set("FileVersion", &version);
    res.set("ProductVersion", &version);
    res.set("ProductName", &product);
    // No `bundle.publisher`: the identifier's second part.
    res.set(
        "CompanyName",
        identifier.split('.').nth(1).unwrap_or(&identifier),
    );
    res.set("FileDescription", &product);
    res.set_icon_with_id(&icon.display().to_string(), "32512");
    res.compile().expect("Windows resources");
}

/// tauri-build's windows-app-manifest.xml.
const MANIFEST: &str = r#"<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency>
    <dependentAssembly>
      <assemblyIdentity
        type="win32"
        name="Microsoft.Windows.Common-Controls"
        version="6.0.0.0"
        processorArchitecture="*"
        publicKeyToken="6595b64144ccf1df"
        language="*"
      />
    </dependentAssembly>
  </dependency>
</assembly>
"#;

/// Deflates the bundled TTF fonts into `OUT_DIR` so they ship compressed and
/// inflate lazily only when their font family is first used (never on the
/// path to the first frame).
fn compress_fonts() {
    let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR");
    let out_dir = std::path::Path::new(&out_dir);
    let windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let mut fonts = vec!["VT323-Regular.ttf"];
    if !windows {
        fonts.push("NotoSansSC-Subset-Regular.ttf");
        fonts.push("NotoSansSC-Subset-Bold.ttf");
    }
    for name in fonts {
        let src = std::path::Path::new("assets").join("fonts").join(name);
        println!("cargo:rerun-if-changed={}", src.display());
        let raw = std::fs::read(&src).unwrap_or_else(|e| panic!("read {}: {e}", src.display()));
        let compressed = miniz_oxide::deflate::compress_to_vec(&raw, 10);
        let dst = out_dir.join(format!("{name}.deflate"));
        std::fs::write(&dst, compressed).unwrap_or_else(|e| panic!("write {}: {e}", dst.display()));
    }
}
