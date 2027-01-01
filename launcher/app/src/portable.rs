use super::*;
use std::time::Duration;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
type Res<T> = Result<T, String>;
fn json_file(path: PathBuf) -> Value {
    fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null)
}
pub fn init(p: &Paths) {
    let _ = fs::create_dir_all(p.local_root.join("logs"));
    if let Some(dir) = p.settings_ini.parent() {
        let _ = fs::create_dir_all(dir);
    }
    if !p.settings_ini.exists() {
        if let Ok(mut f)=File::create_new(&p.settings_ini){
            use std::io::Write;
            let _=f.write_all(ini::DEFAULTS.as_bytes());
        }
    }
    if !p.bindings_ini.exists() {
        let _ = fs::copy(p.vodka_dir.join("bindings.ini"), &p.bindings_ini);
    }
}
fn number(v: &Value) -> u64 {
    v.as_u64().unwrap_or(0)
}
fn text(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}
pub fn machine() -> String {
    let id = std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_default();
    let name = std::env::var("COMPUTERNAME").unwrap_or_default();
    format!(
        "profile-{:016x}.json",
        id.bytes()
            .chain(name.bytes())
            .fold(0xcbf29ce484222325u64, |h, x| (h ^ x as u64)
                .wrapping_mul(1099511628211))
    )
}
fn config(p: &Paths) -> Value {
    let mut v = json_file(p.local_root.join(machine()));
    if !v.is_object() { v = json!({}); }
    for k in ["mode","gpu","mesh","cpu","game"] {
        if !v[k].is_string() || text(&v[k]).is_empty() {
            v[k] = json!(if k == "game" { "" } else { "auto" });
        }
    }
    v
}
pub fn discover(p:&Paths,deep:bool){
    discovery::start(&p.game_root,text(&config(p)["game"]),p.local_root.join(format!("found-{}.txt",machine())),deep);
}
pub fn attached(_p:&Paths)->bool{discovery::attached()}
pub fn game(p: &Paths) -> PathBuf {
    discovery::resolve(&p.game_root,text(&config(p)["game"]))
}
fn supported(g: &Value) -> bool {
    g["dx12"] == true
        && g["wave"] == true
        && number(&g["sm"]) >= 102
        && (1..=32).contains(&number(&g["lanes"]))
        && number(&g["max_lanes"]) >= 32
        && (g["uma"] == true || g["vram"].as_u64().is_none_or(|v| v >= 1024))
}
fn legacy_supported(g: &Value, explicit: bool) -> bool {
    let d3d12_ok = if explicit {
        g["d3d12_basic"] == true || g["dx12"] == true
    } else {
        g["d3d12_basic"] == true
    };
    d3d12_ok
        && g["wave"] == true
        && number(&g["sm"]) >= 96
        && (g["uma"] == true || g["vram"].as_u64().is_none_or(|v| v >= 2048))
}
fn architecture(s: &str) -> &'static str {
    for (k, a) in [
        ("GTX 10", "Pascal"),
        ("P106", "Pascal"),
        ("P104", "Pascal"),
        ("P102", "Pascal"),
        ("Quadro P", "Pascal"),
        ("TITAN X", "Pascal"),
        ("GTX 16", "Turing"),
        ("RTX 20", "Turing"),
        ("RTX 30", "Ampere"),
        ("RTX 40", "Ada"),
        ("RTX 50", "Blackwell"),
        ("RX 5", "RDNA"),
        ("RX 6", "RDNA 2"),
        ("RX 7", "RDNA 3"),
        ("RX 9", "RDNA 4"),
        ("Arc(TM) A", "Alchemist"),
        ("Arc A", "Alchemist"),
        ("Arc(TM) B", "Battlemage"),
        ("Arc B", "Battlemage"),
    ] {
        if let Some((_, tail)) = s.split_once(k) {
            if !k.starts_with("RX") || tail.bytes().take_while(u8::is_ascii_digit).count() == 3 {
                return a;
            }
        }
    }
    for k in ["RX 4", "RX 5"] {
        if let Some((_, tail)) = s.split_once(k) {
            if tail.bytes().take_while(u8::is_ascii_digit).count() == 2 {
                return "Polaris";
            }
        }
    }
    "—"
}
fn resolve(mode: &str, can: bool, kind: &str) -> Res<&'static str> {
    match (mode, can) {
        ("auto" | "native", true) => Ok("native"),
        ("auto" | "emulated", _) => Ok("emulated"),
        _ => Err(format!("{kind} Native недоступен. Выберите Auto.")),
    }
}
pub struct Plan(Value);
fn scale_env(scale: &str) -> &'static str {
    match scale {
        "native" => "1.0",
        "ultra quality" => "0.77",
        "quality" => "0.667",
        "balanced" => "0.58",
        "performance" => "0.5",
        "ultra performance" => "0.333",
        _ => "0.667",
    }
}
fn scale_mode_name(scale: &str) -> &'static str {
    match scale {
        "native" => "native",
        "ultra quality" => "ultra quality",
        "quality" => "quality",
        "balanced" => "balanced",
        "performance" => "performance",
        "ultra performance" => "ultra performance",
        _ => "quality",
    }
}

/// Seeds the launcher's recommended `upscaler_mode` into `settings.ini` only
/// when absent/default, instead of exporting `LARP_UPSCALER` / `LARP_UPSCALER_SCALE`
/// env vars that permanently lock F10's Upscaler rows (Issue #20).
/// Leaving `upscaler` as `default` auto-picks DLSS on RTX or FSR elsewhere;
/// explicit `off` keeps the game's TAAU (and MVFG still captures `CS_TAA2_Resolve`).
fn seed_upscaler_defaults(settings_ini: &Path, scale: &str) {
    let mode = scale_mode_name(scale);
    if !settings_ini.is_file() {
        if let Some(parent) = settings_ini.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(settings_ini, ini::DEFAULTS);
    }
    let rows = ini::parse_settings_ini(settings_ini);
    let has_mode = rows
        .iter()
        .any(|r| r.key == "upscaler_mode" && !r.value.eq_ignore_ascii_case("default"));
    if !has_mode {
        let mut updates = std::collections::HashMap::new();
        updates.insert("upscaler_mode".to_owned(), mode.to_owned());
        let _ = ini::update_ini_keys(settings_ini, &updates);
    }
}
fn tune_threads(cores: u64, threads: u64, _emulated_cpu: bool) -> (u64, u64) {
    // `vodka::subrender` clamps values below native BUILT=5; keep 5 on <=12T
    // CPUs (no warning, zero extra recording thread overhead) and 6 on 16T
    // (disables async-compute queue splits: 8 submissions/frame, 0 audio drops).
    if threads <= 4 {
        (5, 2)
    } else if cores <= 5 || threads <= 8 {
        (5, 4)
    } else if cores <= 7 || threads <= 12 {
        (5, 5)
    } else if cores <= 9 || threads <= 16 {
        // Restore seven translation workers (v2.0.1's 5 choked thin_wait 29.5->48.3 ms and lost ~1.8 FPS).
        (6, 7)
    } else {
        (7, 8)
    }
}
fn dstorage_cache_gb(h: &Value) -> u64 {
    let free_mb = number(&h["storage"][1]["free"]);
    let free_mb = if free_mb > 0 { free_mb } else { number(&h["storage"][0]["free"]) };
    if free_mb >= 60_000 {
        16
    } else if free_mb >= 35_000 {
        8
    } else if free_mb >= 20_000 {
        4
    } else if free_mb >= 10_000 {
        2
    } else {
        1
    }
}
fn derive(h: &Value, c: &Value) -> Res<Value> {
    if h["avx"] != true {
        return Err("Для AOT нужны AVX, SSE4.2 и поддержка ОС".into());
    }
    let list = h["gpus"].as_array().ok_or("Нет списка GPU")?;
    // Portable profiles can outlive a driver or an adapter. Fall back only
    // if the saved adapter disappeared. Never override an existing choice.
    let selected = text(&c["gpu"]);
    let saved_id = selected.split('-').count() == 4
        && selected.split('-').all(|s| !s.is_empty() && s.len() <= 8 && s.bytes().all(|b| b.is_ascii_hexdigit()));
    let automatic = selected == "auto"
        || (saved_id && !list.iter().any(|g| text(&g["id"]) == selected));
    let mesh_req = text(&c["mesh"]);
    let force_legacy = mesh_req == "legacy";
    let pick_best = |pred: &dyn Fn(&Value) -> bool| {
        list.iter()
            .filter(|g| pred(g) && (automatic || c["gpu"] == g["id"]))
            .max_by_key(|g| {
                (
                    g["uma"] == false,
                    g["mesh"] == true,
                    number(&g["bandwidth"]),
                    number(&g["vram"]),
                    number(&g["sm"]),
                )
            })
    };
    let (g, legacy_gpu) = if force_legacy {
        (
            pick_best(&|g| legacy_supported(g, true) || supported(g)),
            true,
        )
    } else if let Some(modern) = pick_best(&supported) {
        (Some(modern), false)
    } else if let Some(leg) = pick_best(&|g| legacy_supported(g, false)) {
        (Some(leg), true)
    } else {
        (None, false)
    };
    let g = g.ok_or_else(|| {
            let relevant = |g: &&Value| automatic || c["gpu"] == g["id"];
            if !list.iter().any(|g| relevant(&g)) {
                return "Выбранный GPU не найден. Выберите доступный адаптер или режим Auto.".to_string();
            }
            let polaris = list.iter().filter(relevant).any(|g| architecture(text(&g["name"])) == "Polaris" && g["dx12"] != true);
            let no_eb = list.iter().filter(relevant).any(|g| g["dx12"] != true);
            let wave64_only = list.iter().filter(relevant).any(|g| number(&g["lanes"]) > 32);
            if automatic && list.len() > 1 {
                "Ни один GPU не прошёл проверку. Выберите отдельный адаптер для диагностики SM 6.6, Wave32 и Enhanced Barriers.".to_string()
            } else if polaris {
                "AMD Polaris не прошёл проверку D3D12 и Enhanced Barriers. Требуется также Wave32. Проверьте выбранный GPU и драйвер.".to_string()
            } else if no_eb && wave64_only {
                "GPU/драйвер не поддерживает D3D12 Enhanced Barriers и аппаратный Wave32 (обновите драйвер или используйте GPU с SM 6.6 + Wave32 + Enhanced Barriers)".to_string()
            } else if no_eb {
                "Драйвер GPU не поддерживает D3D12 Enhanced Barriers (D3D12_OPTIONS12.EnhancedBarriersSupported). Обновите драйвер видеокарты и Windows.".to_string()
            } else if wave64_only {
                "GPU поддерживает только Wave64 (нет аппаратного Wave32, необходимого для шейдеров Xbox Series).".to_string()
            } else {
                "Нет подходящего GPU с SM 6.6, Wave32 и Enhanced Barriers".to_string()
            }
        })?;
    let cpu = resolve(text(&c["cpu"]), h["native"] == true, "CPU")?;
    let mesh = if legacy_gpu {
        "legacy"
    } else {
        resolve(mesh_req, g["mesh"] == true, "Mesh")?
    };
    let cores = number(&h["cores"]).max(1);
    let threads = number(&h["threads"]).max(1);
    let arch = architecture(text(&g["name"]));
    let vram = number(&g["vram"]);
    let ram = number(&h["ram"]);
    let limited = cores <= 4 || number(&h["mhz"]) < 2200 || cpu == "emulated";
    let bw = number(&g["bandwidth"]);
    let low = (bw > 0 && bw < 100000)
        || ram < 12000
        || g["uma"] == true
        || vram <= 6144;
    let mode = text(&c["mode"]);
    let scale = match mode {
        "performance" => "performance",
        "quality" => "native",
        "balance" => "quality",
        "custom" => "F10",
        "auto" if legacy_gpu => "performance",
        "auto" if low => "balanced",
        "auto" if mesh == "emulated" || vram < 10000 => "quality",
        "auto" => "native",
        _ => return Err("Неизвестный режим".into()),
    };
    let (subrender, thin) = tune_threads(cores, threads, cpu == "emulated");
    // Safe single-graphics-queue default across all GPU vendors & drivers
    // (eliminates DXGI_ERROR_INVALID_CALL 0x887A0001 on Pascal GTX 10xx,
    // Blackwell RTX 50xx, AMD, and Intel). Users can opt in via Custom mode.
    let nvidia = number(&g["vendor"]) == 0x10de;
    let intel = number(&g["vendor"]) == 0x8086;
    let async_compute = false;
    let pascal = !legacy_gpu && nvidia && mesh == "emulated" && g["mesh"] == false;
    // Selective startup compilation (~7,130 drawn PSOs via LARP_LAZY_DRAWN_REPLAY)
    // prevents 121k-PSO multi-hour stalls on Intel Arc, AMD, Pascal software mesh-emu,
    // <=6 GB VRAM, and legacy GPUs, while `warm-manifest-v2` records & skips blobs across launches.
    let lazy = legacy_gpu || pascal || low || intel || !nvidia;
    let preload_no_depth = if legacy_gpu || intel || low || (ram > 0 && ram <= 20_000) { "drawn" } else { "auto" };
    let preload_drawn_floor_mb: u64 = if ram > 0 && ram <= 20_000 { 1536 } else { 2048 };
    // tequila-sound runs the engine mixer under Windows Pro Audio MMCSS with 2-3
    // shared decoder threads, so reserving an exclusive physical core is unnecessary
    // and freeing it returns 2 logical threads to the game on 6C+/8C+ CPUs.
    let audio_dedicated_core = false;
    let dsp_mode = if threads <= 4 { "sync" } else { "async" };
    let driver_cache_trim = ram > 0 && ram <= 20_000;
    let mesh_scratch_mb: u64 = if vram > 0 && vram <= 6144 { 192 } else { 288 };
    let w = number(&h["width"]);
    let y = number(&h["height"]);
    let res = [
        "3840x1200",
        "3440x1440",
        "2560x1600",
        "2560x1440",
        "2560x1080",
        "1920x1200",
        "1920x1080",
        "1680x1050",
        "1664x936",
        "1280x800",
        "1280x720",
    ]
    .into_iter()
    .filter_map(|s| {
        let (a, b) = s.split_once('x')?;
        let x = a.parse::<u64>().ok()?;
        let z = b.parse::<u64>().ok()?;
        (x <= w && z <= y).then_some(((x * y).abs_diff(w * z) * 1000 / z, s))
    })
    .min_by_key(|p| p.0)
    .map(|p| p.1)
    .unwrap_or("1280x720");
    let res = if legacy_gpu { "1280x720" } else { res };
    let workers = threads.saturating_sub(if limited { 3 } else { 2 }).clamp(1, 24).min(cores);
    // Intel Arc's IGC shader compiler uses heavy per-worker LLVM heaps; cap at 2
    // concurrent startup compilers on <=16 GB RAM so Windows never pagefile-thrashes.
    // On <=16 GB RAM systems (including 4C/8T Ivy Bridge and 8C/16T Sandy Bridge),
    // also bound concurrent PSO workers so Windows physical RAM never dips into thrashing.
    let workers = if legacy_gpu {
        workers.min(2)
    } else if intel && (ram == 0 || ram <= 20_000) {
        workers.min(2)
    } else if cores <= 4 && (ram == 0 || ram <= 20_000) {
        workers.min(3)
    } else if low || !nvidia {
        workers.min(4)
    } else if ram > 0 && ram <= 20_000 {
        workers.min(6)
    } else {
        workers
    };
    let world = if legacy_gpu || intel || threads <= 4 || low {
        1
    } else if cores <= 9 {
        2
    } else {
        (cores / 3).clamp(2, 4)
    };
    // v1.1.0 bulletproof audio: 2 XMA decoders on <=4T, 3 on <=8T, 4 on >8T
    // (running at HIGHEST without MMCSS, title threads capped at NORMAL on <=16T).
    let xma_workers: u64 = if threads <= 4 {
        2
    } else if threads <= 8 {
        3
    } else {
        4
    };
    let title_priority_max: i32 = if threads <= 16 { 0 } else { 1 };
    // Bound retained texture mip footprint across ALL GPUs/RAM tiers (prevents
    // 6 GB Intel Arc A380 WDDM TDR and 16 GB RAM commit exhaustion on all cards).
    let kept_mips_mb: u64 = if legacy_gpu || (1..=6144).contains(&vram) || g["uma"] == true {
        64
    } else if (1..=20_000).contains(&ram) || (1..=8192).contains(&vram) {
        128
    } else {
        256
    };
    let scale_num = if scale == "F10" { "F10" } else { scale_env(scale) };
    Ok(json!({
        "gpu": g,
        "ram": ram,
        "amd": number(&g["vendor"]) == 0x1002,
        "cpu": cpu,
        "mesh": mesh,
        "legacy": legacy_gpu,
        "arch": arch,
        "workers": workers,
        "world": world,
        "subrender": subrender,
        "thin": thin,
        "async_compute": async_compute,
        "arc_safe": intel && matches!(arch, "Alchemist" | "Battlemage"),
        "low_pascal": pascal && (1..=6144).contains(&vram),
        "pascal": pascal,
        "kept_mips_mb": kept_mips_mb,
        "lazy": lazy,
        "preload_no_depth": preload_no_depth,
        "preload_drawn_floor_mb": preload_drawn_floor_mb,
        "audio_dedicated_core": audio_dedicated_core,
        "xma_workers": xma_workers,
        "title_priority_max": title_priority_max,
        "dsp_mode": dsp_mode,
        "driver_cache_trim": driver_cache_trim,
        "mesh_scratch_mb": mesh_scratch_mb,
        "heap_scatter": 0,
        "heap_gap": 4096,
        "entry_busy_direct": 1,
        "disk": dstorage_cache_gb(h),
        "resolution": res,
        "scale": scale,
        "scale_num": scale_num,
        "limit": if legacy_gpu { "Legacy D3D12 / Wave64" } else if low { "Память" } else if limited { "CPU / AOT" } else if mesh == "emulated" { "Mesh" } else { "—" }
    }))
}
pub fn platform(p: &Paths) -> Res<Value> {
    let out = Command::new(p.game_root.join("sp-probe.exe"))
        .arg(game(p))
        .arg(cache_drive::root(&p.local_root).unwrap_or_else(||p.local_root.clone()))
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("sp-probe.exe · {e}"))?;
    if !out.status.success() {
        return Err(format!("sp-probe.exe failed ({}) {}", out.status, String::from_utf8_lossy(&out.stderr).trim()));
    }
    let mut h: Value =
        serde_json::from_slice(&out.stdout).map_err(|e| format!("Ошибка проверки GPU · {e}"))?;
    let mut seen = HashMap::new();
    for g in h["gpus"].as_array_mut().ok_or("DXGI недоступен")? {
        let key = format!(
            "{:x}-{:x}-{:x}",
            number(&g["vendor"]),
            number(&g["device"]),
            number(&g["sub"])
        );
        let i = seen.entry(key.clone()).or_insert(0);
        g["id"] = json!(format!("{key}-{i}"));
        *i += 1;
        g["arch"] = json!(architecture(text(&g["name"])));
        let sup = supported(g);
        g["supported"] = json!(sup);
        g["legacy"] = json!(!sup && legacy_supported(g, false));
    }
    let c = config(p);
    let plan = derive(&h, &c);
    Ok(
        json!({"hardware":h,"config":c,"game":game(p),"plan":plan.as_ref().ok(),"error":plan.as_ref().err()}),
    )
}
pub fn save(p: &Paths, c: &Value) -> Res<Value> {
    let mut normalized=c.clone();
    let path=discovery::input(text(&c["game"]));
    if path.as_os_str().is_empty(){return Err("Найдите игру или выберите game_scarlett_master.exe".into())}
    normalized["confirmed"]=json!(true);
    {
        if !path.is_absolute(){return Err("Укажите полный путь к папке игры или game_scarlett_master.exe".into())}
        discovery::validate(&path)?;
    }
    normalized["game"]=json!(path);
    let c=&normalized;
    let h = platform(p)?;
    derive(&h["hardware"], c)?;
    let f = p.local_root.join(machine());
    let t = f.with_extension("tmp");
    fs::write(&t, c.to_string())
        .and_then(|_| fs::rename(t, f))
        .map_err(|e| e.to_string())?;
    discovery::select(path);
    platform(p)
}
// An older updater overlays ZIPs, leaving obsolete .views files behind.
// Build an isolated pack in that case, leaving the user's files intact.
fn count_files_recursive(dir: &std::path::Path) -> Res<usize> {
    let mut total = 0usize;
    for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.is_dir() {
            total += count_files_recursive(&path)?;
        } else if path.is_file() {
            total += 1;
        }
    }
    Ok(total)
}

fn verify_shaders(dir: &std::path::Path) -> Res<bool> {
    use sha2::{Digest, Sha256};
    let manifest = include_str!("../shaders.sha256");
    for entry in manifest.lines() {
        let (hash, name) = entry.split_once("  ").ok_or("Invalid shader manifest")?;
        let bytes = fs::read(dir.join(name)).map_err(|e| format!("{name}: {e}. Распакуйте полный ZIP."))?;
        if format!("{:x}", Sha256::digest(bytes)) != hash {
            return Err(format!("Повреждён шейдер {name}. Распакуйте полный ZIP в новую папку."));
        }
    }
    Ok(count_files_recursive(dir)? == manifest.lines().count())
}

fn shader_pack(src: PathBuf, root: &std::path::Path) -> Res<PathBuf> {
    if verify_shaders(&src)? { return Ok(src); }
    let clean = root.join(format!("shaders-{}", env!("CARGO_PKG_VERSION")));
    if verify_shaders(&clean) == Ok(true) { return Ok(clean); }
    let stage = root.join(format!("shaders-{}-{}", std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos()));
    fs::create_dir(&stage).map_err(|e| e.to_string())?;
    for line in include_str!("../shaders.sha256").lines() {
        let (_, name) = line.split_once("  ").ok_or("Invalid shader manifest")?;
        let dst = stage.join(name);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        fs::copy(src.join(name), &dst).map_err(|e| e.to_string())?;
    }
    if !verify_shaders(&stage)? { return Err("Invalid shader pack".into()); }
    if fs::rename(&stage, &clean).is_ok() { Ok(clean) } else { Ok(stage) }
}

pub fn plan(p: &Paths) -> Res<Plan> {
    let v = platform(p)?;
    let a = derive(&v["hardware"], &v["config"])?;
    check_mesh_files(&p.vodka_dir, &a)?;
    if !p.vodka_dir.join("shader-replace").is_dir() {
        return Err("В runtime отсутствует shader-replace".into());
    }
    for file in ["SDL3.dll","D3D12/D3D12Core.dll","bindings.ini"] {
        if !p.vodka_dir.join(file).is_file() {
            return Err(format!("Missing runtime/{file}. Extract the complete SandyPascal ZIP."));
        }
    }
    let out = Command::new(p.vodka_dir.join("vodka.exe"))
        .current_dir(&p.vodka_dir)
        .arg("sp-version")
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("runtime · {e}"))?;
    if !out.status.success() || String::from_utf8_lossy(&out.stdout).trim() != "1.0.8" {
        return Err("Версия runtime не совпадает с лаунчером. Распакуйте полный ZIP в новую папку.".into());
    }
    // The Studio runtime keeps its own 1.0.8 protocol version. Pin official bundles.
    if let Some(expected) = option_env!("SP_RUNTIME_SHA256") {
        use sha2::{Digest, Sha256};
        let mut file = fs::File::open(p.vodka_dir.join("vodka.exe")).map_err(|e| e.to_string())?;
        let mut hash = Sha256::new();
        std::io::copy(&mut file, &mut hash).map_err(|e| e.to_string())?;
        if format!("{:x}", hash.finalize()) != expected {
            return Err("Runtime mismatch. Extract the complete SandyPascal ZIP.".into());
        }
    }
    Ok(Plan(a))
}
pub fn cache(p: &Paths, plan: &Plan) -> PathBuf {
    let v = &plan.0;
    let suffix = format!(
        "{}-{}-{}-{}",
        text(&v["gpu"]["id"]),
        text(&v["gpu"]["driver"]),
        text(&v["cpu"]),
        text(&v["mesh"])
    );
    cache_drive::root(&p.local_root).unwrap_or_else(||select_cache(&p.local_root, &suffix))
}

fn select_cache(root: &Path, suffix: &str) -> PathBuf {
    let studio = |prefix: &str| root.join("cache").join(format!("{prefix}-{suffix}"));
    let mut best = studio("v105");
    let mut score = (false, 0u64, false);
    for dir in [best.clone(), studio("v103"), studio("v104"),
                root.with_file_name("Vodka-SandyPascal").join("cache")] {
        if !dir.is_dir() { continue; }
        let len = |file: &str| fs::metadata(dir.join("pipelines").join(file))
            .ok().filter(|m| m.is_file()).map_or(0, |m| m.len());
        let psos = len("created-pipelines.bin");
        let shaders = len("created-shaders.bin");
        let complete = psos > 0 && shaders > 0 && dir.join("shaders").is_dir()
            && dir.join("pipelines/blobs").is_dir();
        // Index size is a cheap proxy for coverage. Never merge or delete caches.
        let weight = (complete, psos.saturating_add(shaders), dir.join("shaders").is_dir());
        if weight > score { best = dir; score = weight; }
    }
    best
}

#[test]
fn upgrade_reuses_populated_cache_without_modifying_it() {
    let tmp = std::env::temp_dir().join(format!("sp-cache-test-{}", std::process::id()));
    fs::create_dir(&tmp).unwrap();
    let root = tmp.join("SandyPascalEdition");
    let old = tmp.join("Vodka-SandyPascal/cache");
    let current = root.join("cache/v105-test");
    assert_eq!(select_cache(&root,"test"), current);
    let seed = |dir: &Path, size: usize| {
        fs::create_dir_all(dir.join("pipelines/blobs")).unwrap();
        fs::create_dir_all(dir.join("shaders")).unwrap();
        for name in ["created-pipelines.bin","created-shaders.bin"] {
            fs::write(dir.join("pipelines").join(name), vec![1u8;size]).unwrap();
        }
    };
    for (prefix,n) in [("v103",1),("v104",2)] {
        let dir=root.join(format!("cache/{prefix}-test"));
        seed(&dir,n);
        assert_eq!(select_cache(&root,"test"),dir);
    }
    seed(&old,10);
    seed(&current,3);
    assert_eq!(select_cache(&root,"test"),old);
    seed(&current,20);
    assert_eq!(select_cache(&root,"test"),current);
    assert_eq!(fs::read(old.join("pipelines/created-shaders.bin")).unwrap(),vec![1u8;10]);
    fs::remove_dir_all(tmp).unwrap();
}
fn dir_entry_sample(dir: &Path, limit: usize) -> usize {
    fs::read_dir(dir)
        .map(|it| it.filter_map(Result::ok).take(limit).count())
        .unwrap_or(0)
}

fn is_reparse_point(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    fs::symlink_metadata(path)
        .map(|m| m.file_attributes() & 0x0400 != 0)
        .unwrap_or(false)
}

fn strip_verbatim(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

fn create_junction(link: &Path, target: &Path) -> bool {
    let link = strip_verbatim(link);
    let target = strip_verbatim(target);
    if !target.is_dir() || link == target {
        return false;
    }
    if let (Ok(lc), Ok(tc)) = (fs::canonicalize(&link), fs::canonicalize(&target)) {
        if lc == tc {
            return true;
        }
    }
    let suffix = format!("{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
    let staged = link.with_file_name(format!(".sp-link-{suffix}"));
    let backup = link.with_file_name(format!(".sp-previous-{suffix}"));
    let made = Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            "New-Item -ItemType Junction -Path $env:SP_LINK -Target $env:SP_TARGET -ErrorAction Stop | Out-Null",
        ])
        .env("SP_LINK", &staged)
        .env("SP_TARGET", &target)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .is_ok_and(|o| o.status.success());
    if !made || !is_reparse_point(&staged) || !matches!((fs::canonicalize(&staged),fs::canonicalize(&target)),(Ok(a),Ok(b)) if a==b) { return false; }
    // Rename only the entry. Never traverse, clear or delete the directory it points to.
    let prior_link = is_reparse_point(&link);
    let exists = prior_link || link.exists();
    if exists && fs::rename(&link,&backup).is_err() {
        let _=fs::remove_dir(&staged);
        return false;
    }
    if fs::rename(&staged,&link).is_err() {
        if exists {let _=fs::rename(&backup,&link);}
        let _=fs::remove_dir(&staged);
        return false;
    }
    if prior_link && is_reparse_point(&backup) { let _=fs::remove_dir(&backup); }
    true
}
/// Preserves converted `meshemu` shader caches across updates and fresh-folder
/// extractions without requiring admin rights or copying 80k+ files.
/// Always prefers `AppData\Local` (typically the OS NVMe SSD) over legacy
/// sibling folders beside the game (which may sit on a mechanical HDD).
fn sync_meshemu_cache(vodka_dir: &Path, local_root: &Path, game_root: &Path, use_meshemu: bool) {
    let me = vodka_dir.join("meshemu");
    if !use_meshemu || !me.is_dir() {
        return;
    }
    if cache_drive::root(local_root).is_some() { return; }
    let persistent_root = local_root.join("cache");
    let legacy_root = local_root.with_file_name("Vodka-SandyPascal").join("cache");
    let sibling_me = game_root
        .join(".vodka-sandypascal")
        .join("dist")
        .join("v0.5.5-sandypascal")
        .join("meshemu");
    let same_drive = |p: &Path| -> bool {
        let a = p.components().next();
        let b = local_root.components().next();
        a.is_some() && a == b
    };
    for name in ["cache", "dump"] {
        let dst = me.join(name);
        let hint_file = local_root.join(format!("meshemu-{name}.path"));
        let persistent = persistent_root.join(format!("meshemu-{name}"));
        let legacy_ssd = legacy_root.join(format!("meshemu-{name}"));
        // Priority order: AppData\Local\Vodka-SandyPascal\cache (NVMe SSD),
        // AppData\Local\SandyPascalEdition\cache (NVMe SSD), saved hint,
        // and only as a last resort the old v0.5.5 sibling folder.
        let mut candidates: Vec<(u8, PathBuf)> = Vec::new();
        candidates.push((3, legacy_ssd.clone()));
        candidates.push((2, persistent.clone()));
        if let Ok(saved) = fs::read_to_string(&hint_file) {
            let p = PathBuf::from(saved.trim());
            if p.is_dir() && p != dst {
                let prio = if same_drive(&p) { 2 } else { 0 };
                candidates.push((prio, p));
            }
        }
        candidates.push((0, sibling_me.join(name)));

        let best = candidates
            .into_iter()
            .filter_map(|(prio, p)| {
                if p == dst || !p.is_dir() {
                    return None;
                }
                let canon = strip_verbatim(&fs::canonicalize(&p).unwrap_or(p));
                let eff_prio = if same_drive(&canon) { prio.max(2) } else { prio };
                let count = dir_entry_sample(&canon, 256);
                Some((count > 0, eff_prio, count, canon))
            })
            .max_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));

        let dst_count = dir_entry_sample(&dst, 256);
        let dst_canon = strip_verbatim(&fs::canonicalize(&dst).unwrap_or_else(|_| dst.clone()));
        let dst_on_ssd = same_drive(&dst_canon);
        let dst_has_double_hop = is_reparse_point(&dst)
            && fs::read_link(&dst)
                .ok()
                .is_some_and(|hop| strip_verbatim(&hop) != dst_canon);

        // If dst already has >=256 entries on the SSD drive without a double-hop
        // junction through another drive, keep it and record its direct target.
        if dst_count >= 256 && dst_on_ssd && !dst_has_double_hop {
            let _ = fs::create_dir_all(local_root);
            let _ = fs::write(&hint_file, dst_canon.to_string_lossy().as_bytes());
            continue;
        }
        if let Some((has_files, best_prio, best_count, best_dir)) = best {
            let upgrades_to_ssd = best_prio >= 2 && (!dst_on_ssd || dst_has_double_hop);
            if has_files
                && (upgrades_to_ssd
                    || (best_count > dst_count && (dst_count == 0 || (!is_reparse_point(&dst) && best_count >= 256))))
            {
                if create_junction(&dst, &best_dir) {
                    let _ = fs::create_dir_all(local_root);
                    let _ = fs::write(&hint_file, best_dir.to_string_lossy().as_bytes());
                    continue;
                }
            }
        }
        if dst_count >= 256 {
            let _ = fs::create_dir_all(local_root);
            let _ = fs::write(&hint_file, dst_canon.to_string_lossy().as_bytes());
            continue;
        }
        let target_ssd = if legacy_root.is_dir() { &legacy_ssd } else { &persistent };
        if dst_count == 0 && fs::create_dir_all(target_ssd).is_ok() {
            if create_junction(&dst, target_ssd) {
                let _ = fs::create_dir_all(local_root);
                let _ = fs::write(&hint_file, target_ssd.to_string_lossy().as_bytes());
            } else {
                let _ = fs::create_dir_all(&dst);
            }
        }
    }
}

/// Returns `(meshemu-conv.exe, dump_dir, cache_dir)` when `meshemu` is active
/// and `dump_dir` contains `.dxil` mesh shaders ready for offline conversion.
pub fn meshemu_conv_paths(p: &Paths, plan: &Plan) -> Option<(PathBuf, PathBuf, PathBuf)> {
    let a = &plan.0;
    if text(&a["mesh"]) != "emulated" {
        return None;
    }
    if !p.local_root.join("cache-root.txt").exists(){sync_meshemu_cache(&p.vodka_dir, &p.local_root, &p.game_root, true);}
    let conv = p.vodka_dir.join("meshemu").join("tools").join("meshemu-conv.exe");
    let dump = p.vodka_dir.join("meshemu").join("dump");
    let cache = p.vodka_dir.join("meshemu").join("cache");
    if conv.is_file() && dump.is_dir() && dir_entry_sample(&dump, 1) > 0 {
        let _ = fs::create_dir_all(&cache);
        Some((conv, dump, cache))
    } else {
        None
    }
}
fn sync_meshemu_shadows(vodka_dir: &Path, _settings_ini: &Path, _use_meshemu: bool) {
    // Always keep `meshemu/skip-shadows.txt` disabled (`.off`): `d3d12.dll` reads
    // it only once at startup, so leaving it enabled breaks character/world body
    // shadows even after switching F10 `shadow_rendering` to `near`/`all` live.
    // Live shadow culling is handled cleanly inside `vodka.exe` via F10.
    let dir = vodka_dir.join("meshemu");
    if !dir.is_dir() {
        return;
    }
    let on_path = dir.join("skip-shadows.txt");
    let off_path = dir.join("skip-shadows.txt.off");
    if on_path.is_file() && !off_path.exists() {
        let _ = fs::rename(&on_path, &off_path);
    }
}

fn check_mesh_files(dir: &Path, plan: &Value) -> Res<bool> {
    if text(&plan["mesh"]) != "emulated" { return Ok(false); }
    for name in ["d3d12.dll", "meshemu/tools/meshemu-conv.exe", "meshemu/corner.txt"] {
        if !dir.join(name).is_file() {
            return Err(format!("Эмуляция Mesh требует runtime/{name}. Распакуйте весь ZIP в отдельную папку."));
        }
    }
    Ok(true)
}

fn pipeline_plan(cmd: &mut Command, a: &Value) {
    if a["lazy"] == true {
        cmd.env("LARP_LAZY_PIPELINES", "1")
            .env("LARP_PRELOAD_NO_DEPTH", text(&a["preload_no_depth"]))
            .env("LARP_LAZY_DRAWN_REPLAY", if a["legacy"] != true && a["low_pascal"] != true && a["arc_safe"] != true {"1"} else {"0"});
    }
}

fn link_selected(p: &Paths, active: bool) -> Res<()> {
    cache_drive::validate(&p.local_root)?;
    if !active { return Ok(()); }
    let selected=cache_drive::root(&p.local_root);
    let restoring=selected.is_none() && p.local_root.join("cache-root.txt").exists();
    if selected.is_none() && !restoring {return Ok(());}
    let root=selected.unwrap_or_else(||p.local_root.with_file_name("Vodka-SandyPascal").join("cache"));
    for name in ["cache","dump"] {
        let dst=p.vodka_dir.join("meshemu").join(name);
        let to=root.join(format!("meshemu-{name}"));
        fs::create_dir_all(&to).map_err(|e|e.to_string())?;
        if !create_junction(&dst,&to) || fs::canonicalize(&dst).ok()!=fs::canonicalize(&to).ok() {
            return Err(format!("Cache link failed: {}",dst.display()));
        }
    }
    Ok(())
}

fn apply_shader_env(cmd: &mut Command, p: &Paths, a: &Value, use_meshemu: bool, legacy_gpu: bool) -> Res<()> {
    let eng = super::load_engine(p);
    let custom = a["scale"] == "F10";
    pipeline_plan(cmd, a);
    cmd.env("LARP_PRELOAD_DRAWN_FLOOR_MB", number(&a["preload_drawn_floor_mb"]).max(512).to_string());
    let ambient_live = p.vodka_dir.join("ambient-live.txt");
    if ambient_live.is_file() {
        cmd.env("LARP_AMBIENT_LIVE", &ambient_live);
    }
    let hang_light = eng.hang_workaround.trim().eq_ignore_ascii_case("light");
    cmd.env("LARP_SHADER_REPLACE", shader_pack(p.vodka_dir.join("shader-replace"), &p.local_root)?)
        .env("SP_CPU", text(&a["cpu"]))
        .env("SP_MESH", text(&a["mesh"]))
        .env("SP_LUID", text(&a["gpu"]["luid"]))
        .env("LARP_LEGACY_BARRIERS", if legacy_gpu { "1" } else { "0" })
        .env("LARP_MESHEMU", if use_meshemu { "1" } else { "0" })
        .env("LARP_AMBIENT_CHROMA_SCRUB", if custom && !eng.ambient_chroma_scrub { "0" } else { "1" })
        .env("LARP_AMBIENT_WHOLE", "1")
        .env("LARP_ADAPTIVE_MIP_LIMITS", "1")
        .env("LARP_ALIAS_TILED_KINDS", "1")
        .env("LARP_MESH_INDEXED", if hang_light { "0" } else { "1" })
        .env("LARP_COMPUTE_CONST_TABLES", "1")
        .env("LARP_ASYNC_COMPUTE", if custom && eng.async_compute && !legacy_gpu && a["arc_safe"] != true { "1" } else { "0" });
    if use_meshemu {
        cmd.env("LARP_MESH_CORNER", "1");
    }
    if a["scale"] != "F10" && (a["arc_safe"] == true || legacy_gpu) {
        // Async compute off alone still creates two direct queues.
        cmd.env("LARP_ONE_QUEUE", "1");
    } else if a["scale"] == "F10" && legacy_gpu {
        cmd.env("LARP_ONE_QUEUE", "1");
    }
    Ok(())
}

pub fn configure(cmd: &mut Command, p: &Paths, plan: &Plan, playing: bool) -> Res<()> {
    let a = &plan.0;
    let use_meshemu = check_mesh_files(&p.vodka_dir, a)?;
    if playing {sync_meshemu_shadows(&p.vodka_dir, &p.settings_ini, use_meshemu);}
    link_selected(p,use_meshemu)?;
    if !p.local_root.join("cache-root.txt").exists() {sync_meshemu_cache(&p.vodka_dir, &p.local_root, &p.game_root, use_meshemu);}
    let legacy_gpu = a["legacy"] == true;
    apply_shader_env(cmd, p, a, use_meshemu, legacy_gpu)?;
    let drawn_floor_mb = number(&a["preload_drawn_floor_mb"]).max(512);
    let is_amd = number(&a["gpu"]["vendor"]) == 0x1002 || a["amd"] == true;
    let is_pascal = !legacy_gpu && number(&a["gpu"]["vendor"]) == 0x10de && a["mesh"] == "emulated" && a["gpu"]["mesh"] == false;
    let ram_mb = number(&a["ram"]);
    let low_ram = (1..=20_000).contains(&ram_mb) || a["driver_cache_trim"] == true;
    if playing {cmd.env("SP_TELEMETRY", p.local_root.join("status.json"));}
    if low_ram {
        cmd.env("LARP_HOST_RAM_FLOOR_MB", "2048")
            .env("LARP_INFLATE_CACHE_MB", "64")
            .env("LARP_PIPELINE_BLOBS_MEMORY_MB", "96");
    }
    cmd
        // Universal v2.0.0 (PascalVice 0.9.22 + SandyPascal) active runtime flags
        .env("LARP_SWAP_BUFFERS", "3")
        .env("LARP_PRESENT_QUEUE", if is_amd { "0" } else { "1" })
        .env("LARP_FG_NO_TEARING", "auto")
        .env("LARP_PIPELINE_WAIT_MS", "8")
        .env("LARP_PIPELINE_BANNER", "startup")
        .env("LARP_PRELOAD_DRAWN_FLOOR_MB", drawn_floor_mb.to_string())
        .env("LARP_TEXTURE_AT_CACHE", "1")
        .env("LARP_PSO_PREBIND", "1")
        .env("LARP_RAGE_WORKERS", "auto")
        .env("LARP_STREAM_SPEED_RULE", "soft")
        .env("LARP_SHED_DXIL", "1")
        .env("LARP_DSTORAGE_ZLIB_RECLAIM", "1")
        .env("LARP_DSTORAGE_STORE_ZLIB", "0")
        .env("LARP_SMOOTH_PRESENTS", "1")
        // Full v1.0.7 / v1.1.4 CPU sync stack (conservative spin budgets keep CPU calm on 8T-16T).
        .env("LARP_USER_SEMAPHORE", "1")
        .env("LARP_USER_EVENT", "1")
        .env("LARP_USEM_SPIN", "48")
        .env("LARP_TC_SPIN_US", "15")
        .env("LARP_TC_TARGET_SPIN_US", "10")
        .env("LARP_HOT_EVT_SPIN_US", "0")
        .env("LARP_SUBMIT_RELEASE_ASYNC", "1")
        .env("LARP_SUBMIT_COALESCE_SIGNALS", "1")
        .env("LARP_SUBMIT_AHEAD_COALESCE_RELEASE", "1");
    if a["scale"] == "F10" {
        if legacy_gpu {
            cmd.env("LARP_ONE_QUEUE", "1")
                .env("LARP_LAZY_PIPELINES", "1")
                .env("LARP_PRELOAD_NO_DEPTH", "drawn")
                .env("LARP_KEPT_MIPS_MB", "64");
        }
        if let Some(r) = ini::parse_settings_ini(&p.settings_ini)
            .into_iter()
            .find(|r| r.key == "resolution" && r.value != "default")
        {
            cmd.env("LARP_RESOLUTION", r.value);
        }
    } else {
        if a["arc_safe"] == true || legacy_gpu {
            // Async compute off alone still creates two direct queues.
            cmd.env("LARP_ONE_QUEUE", "1");
        }
        cmd.env("LARP_KEPT_MIPS_MB", a["kept_mips_mb"].to_string());
        cmd.env("LARP_PRELOAD_NO_DEPTH", text(&a["preload_no_depth"]));
        cmd.env("LARP_SKIP_SHADOW_MESH", if is_pascal || legacy_gpu { "pascal" } else { "off" });
        cmd.env("LARP_PIPELINE_WORKERS", a["workers"].to_string())
            .env("LARP_IN_WORLD_PIPELINE_WORKERS", a["world"].to_string())
            .env("LARP_SUBRENDER_WORKERS", a["subrender"].to_string())
            .env("LARP_SUBRENDER_BOOST_PRIORITY", "normal")
            .env("LARP_THIN_THREADS", a["thin"].to_string())
            .env("LARP_THIN_CHUNK", "2048")
            .env("LARP_THIN_PRIORITY", "demand")
            .env("LARP_SUBMIT_AHEAD", "1")
            .env("LARP_DEFER_LISTS", "1")
            .env("LARP_QUEUE_COALESCE", "1")
            .env("LARP_PRELUDE_UPLOADS", "small")
            .env("LARP_TRANSIENT_TABLE_CACHE", "1")
            .env("LARP_STAND_PREFETCH", "1")
            .env("LARP_DESCRIPTOR_COARSE_STRIPES", "1")
            .env("LARP_SEND_AS_PREPARED", "0")
            .env("LARP_OPT_RELEASE_HELD", "1")
            .env("LARP_TITLE_PRIORITY_MAX", a["title_priority_max"].to_string())
            .env("LARP_AUDIO_PRIORITY", "1")
            .env("LARP_AUDIO_BUFFER_MS", "250")
            .env("LARP_PC_AUDIO_OPT", "1")
            .env("LARP_TRANSIENT_KEEP_ON_STREAM", "1")
            .env("LARP_DRIVER_CACHE_TRIM", if a["driver_cache_trim"] == true { "1" } else { "0" })
            .env("LARP_DISABLE_ECOQOS", "1")
            .env("LARP_HEAP_SCATTER", "0")
            .env("LARP_HEAP_GAP", "4096")
            .env("LARP_ENTRY_BUSY_DIRECT", "1");
        if a["driver_cache_trim"] == true {
            cmd.env("LARP_INFLATE_CACHE_MB", "64")
                .env("LARP_PIPELINE_BLOBS_MEMORY_MB", "96");
        }
        let cache_gb = a["disk"].as_u64().unwrap_or(16).max(24);
        cmd.env("LARP_DSTORAGE_CACHE_GB", cache_gb.to_string());
        let ini_rows = ini::parse_settings_ini(&p.settings_ini);
        let ini_val = |k: &str| {
            ini_rows
                .iter()
                .find(|r| r.key == k && !r.value.eq_ignore_ascii_case("default"))
                .map(|r| r.value.as_str())
        };
        if let Some(res_val) = ini_val("resolution") {
            // Always pass user-selected resolution (including ultrawide 3440x1440)
            // so `mods::unlisted_resolution` activates ultrawide patches cleanly.
            cmd.env("LARP_RESOLUTION", res_val);
        } else {
            cmd.env("LARP_RESOLUTION", text(&a["resolution"]));
        }
        if playing && p.vodka_dir.join("fsr").is_dir() {
            seed_upscaler_defaults(&p.settings_ini, text(&a["scale"]));
        }
    }
    Ok(())
}
pub fn snapshot(p: &Paths) -> Value {
    let f = p.local_root.join("status.json");
    let ids = find_pids("vodka.exe");
    let mut v = json_file(f.clone());
    if v["schema"] == 1
        && v["pid"] == json_file(p.local_root.join("session.json"))
        && ids.contains(&(number(&v["pid"]) as u32))
        && fs::metadata(f)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|d| d < Duration::from_secs(5))
    {
        crate::scene::merge(&mut v,&p.local_root);
        v["game_running"] = json!(true);
        v
    } else {
        let session = json_file(p.local_root.join("session.json"));
        let own = session.as_u64().is_some_and(|pid| ids.contains(&(pid as u32)));
        json!({"game_running":false,"busy":!ids.is_empty(),"starting":own})
    }
}
pub fn close(p: &Paths) -> Res<Value> {
    unsafe extern "system" fn visit(hwnd: windows_sys::Win32::Foundation::HWND, id: isize) -> i32 {
        unsafe {
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == id as u32
                && IsWindowVisible(hwnd) != 0
                && PostMessageW(hwnd, WM_CLOSE, 0, 0) != 0
            {
                return 0;
            }
        }
        1
    }
    let id = number(&snapshot(p)["pid"]);
    if id == 0 {
        return Err("Нет активного сеанса".into());
    }
    if unsafe { EnumWindows(Some(visit), id as isize) } != 0 {
        return Err("Окно не найдено".into());
    }
    Ok(json!({"requested":true}))
}
pub fn clear_dstorage(p: &Paths) -> Res<Value> {
    if !find_pids("vodka.exe").is_empty() {
        return Err("Сначала закройте игру.".into());
    }
    let mut removed = 0usize;
    cache_drive::validate(&p.local_root)?;
    let root = cache(p, &plan(p)?);
    let dst = root.join("dstorage");
    if is_reparse_point(&dst) || is_reparse_point(&root) {return Err("Unexpected junction".into());}
    let targets = [dst].into_iter().filter(|entry|entry.is_dir());
    for dir in targets {
        fs::remove_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        removed += 1;
    }
    Ok(json!({"removed": removed}))
}

#[test]
fn v110_legacy_gpu_profile_is_isolated_and_capability_driven() {
    let c_auto = json!({"mode":"auto","gpu":"auto","cpu":"auto","mesh":"auto"});
    let c_legacy = json!({"mode":"auto","gpu":"auto","cpu":"auto","mesh":"legacy"});
    // Capability-driven legacy D3D12 / Wave64 GPU (e.g., RX 580 2048SP on Windows Adrenalin).
    let legacy_hw = json!({"avx":true,"native":false,"cores":6,"threads":12,"ram":16384,"width":1920,"height":1080,
        "storage":[{"free":80000},{"free":80000}],
        "gpus":[{"id":"polaris","name":"Generic Wave64 GPU","vendor":0x1002,"d3d12_basic":true,"dx12":false,"sm":103,"wave":true,"lanes":64,"max_lanes":64,"mesh":false,"vram":8170,"uma":false}]});
    let lp = derive(&legacy_hw, &c_auto).unwrap();
    assert_eq!(lp["legacy"], true);
    assert_eq!(lp["mesh"], "legacy");
    assert_eq!(lp["resolution"], "1280x720");
    assert_eq!(lp["kept_mips_mb"], 64);
    assert_eq!(lp["workers"], 2);
    assert_eq!(lp["world"], 1);
    assert_eq!(lp["title_priority_max"], 0);

    // Modern GPU MUST remain on Enhanced Barriers / Wave32 in Auto, and only enter legacy if explicitly chosen.
    let modern_hw = json!({"avx":true,"native":false,"cores":8,"threads":16,"ram":16384,"width":1920,"height":1080,
        "storage":[{"free":80000},{"free":80000}],
        "gpus":[{"id":"modern","name":"NVIDIA GeForce GTX 1070 Ti","vendor":0x10de,"d3d12_basic":true,"dx12":true,"sm":104,"wave":true,"lanes":32,"max_lanes":32,"mesh":false,"vram":8059,"uma":false}]});
    let mp = derive(&modern_hw, &c_auto).unwrap();
    assert_eq!(mp["legacy"], false);
    assert_eq!(mp["mesh"], "emulated");
    assert_eq!(mp["title_priority_max"], 0);
    let mp_leg = derive(&modern_hw, &c_legacy).unwrap();
    assert_eq!(mp_leg["legacy"], true);
    assert_eq!(mp_leg["mesh"], "legacy");
}

#[test]
fn modes() {
    for cpu in [true, false] {
        for mesh in [true, false] {
            let h = json!({"avx":true,"native":cpu,"gpus":[{"dx12":true,"wave":true,"lanes":32,"max_lanes":32,"sm":102,"mesh":mesh}]});
            let mut c = json!({"mode":"auto","cpu":"auto","mesh":"auto","gpu":"auto"});
            let a = derive(&h, &c).unwrap();
            assert_eq!(a["cpu"] == "native", cpu);
            assert_eq!(a["mesh"] == "native", mesh);
            c["mesh"] = json!("native");
            assert_eq!(derive(&h, &c).is_ok(), mesh);
            c["cpu"] = json!("native");
            c["mesh"] = json!("emulated");
            assert_eq!(derive(&h, &c).is_ok(), cpu);
        }
    }
}

#[test]
fn rejects_unsupported_choices() {
    let mut h = json!({"native":false,"avx":true,"gpus":[{"id":"a","dx12":true,"wave":true,"lanes":32,"max_lanes":32,"sm":102,"mesh":false,"vram":4096},{"id":"b","dx12":true,"wave":true,"lanes":32,"max_lanes":64,"sm":103,"mesh":true,"vram":8192}]});
    let mut c = json!({"mode":"auto","gpu":"auto","cpu":"auto","mesh":"auto"});
    assert_eq!(derive(&h, &c).unwrap()["gpu"]["id"], "b");
    c["gpu"] = json!("a");
    assert_eq!(derive(&h, &c).unwrap()["mesh"], "emulated");
    c["gpu"] = json!("missing");
    assert!(derive(&h, &c).is_err());
    c["gpu"] = json!("auto");
    h["avx"] = json!(false);
    assert!(derive(&h, &c).is_err());
}

pub fn custom(p:&Paths)->bool{ config(p)["mode"]=="custom" }

#[test]
fn selected_gpu_errors_and_audio_settings_follow_the_actual_plan() {
    let mut h = json!({"native":false,"avx":true,"ram":16384,"gpus":[
        {"id":"amd","name":"Radeon RX 580 2048SP","dx12":false,"lanes":64},
        {"id":"nvidia","name":"GTX 1070 Ti","vendor":4318,"dx12":true,"wave":true,"sm":104,"mesh":false,"lanes":32,"max_lanes":32,"vram":8059}
    ]});
    let mut c = json!({"gpu":"nvidia","cpu":"auto","mode":"custom","mesh":"auto"});
    for (cores,threads) in [(4,4),(4,8),(6,12),(8,16)] {
        h["cores"]=json!(cores);
        h["threads"]=json!(threads);
        for mode in ["auto","custom"] {
            c["mode"]=json!(mode);
            let a=derive(&h,&c).unwrap();
            let mut cmd=Command::new("unused");
            pipeline_plan(&mut cmd,&a);
            let env: std::collections::HashMap<_,_> = cmd.get_envs().map(|(k,v)|
                (k.to_str().unwrap().to_ascii_uppercase(),v.unwrap().to_str().unwrap())).collect();
            assert_eq!(env["LARP_LAZY_PIPELINES"],"1");
            assert_eq!(env["LARP_LAZY_DRAWN_REPLAY"],"1");
        }
    }
    let mut incomplete=h["gpus"][1].clone();
    incomplete["max_lanes"]=Value::Null;
    assert!(!supported(&incomplete));
    incomplete["max_lanes"]=json!(32);
    incomplete["lanes"]=json!(0);
    assert!(!supported(&incomplete));
    h["gpus"][1]["sm"]=json!(101);
    let error=derive(&h,&c).unwrap_err();
    assert!(!error.contains("Polaris") && error.contains("6.6"));
    let absent=std::env::temp_dir().join("sp-absent-mesh-fixture");
    assert!(check_mesh_files(&absent,&json!({"mesh":"emulated"})).is_err());
    assert_eq!(check_mesh_files(&absent,&json!({"mesh":"native"})).unwrap(), false);
}

#[test]
fn profiles_by_vendor_and_capabilities() {
    let c = json!({"mode":"auto","gpu":"auto","cpu":"auto","mesh":"auto"});
    for (vendor, mesh, async_ok, pascal) in [
        (0x1002, false, false, false), (0x1002, true, false, false),
        (0x8086, true, false, false), (0x10de, false, false, true),
        (0x10de, true, false, false), (0, false, false, false)
    ] {
        let mut h = json!({"avx":true,"native":false,"cores":4,"threads":4,"ram":16384,
            "storage":[{"free":40000},{"free":40000}],
            "gpus":[
                {"id":"virt","name":"SudoMaker Virtual Display Adapter","vendor":0,"dx12":true,"sm":102,"wave":true,"lanes":32,"max_lanes":32,"mesh":true,"vram":0,"uma":false},
                {"id":"real","name":"NVIDIA GeForce GTX 1060","vendor":vendor,"dx12":true,"sm":102,"wave":true,"lanes":32,"max_lanes":32,"mesh":mesh,"vram":6144,"uma":false}
            ]});
        let a = derive(&h,&c).unwrap();
        assert_eq!(a["gpu"]["id"], "real");
        assert_eq!(a["async_compute"], async_ok);
        assert_eq!(a["pascal"], pascal);
        assert_eq!(a["low_pascal"], pascal);
        assert_eq!(a["lazy"], true);
        assert_eq!(a["preload_no_depth"], "drawn");
        assert_eq!(a["subrender"], 5);
        assert_eq!(a["thin"], 2);
        assert_eq!(a["world"], 1);
        assert_eq!(a["audio_dedicated_core"], false);
        assert_eq!(a["dsp_mode"], "sync");
        assert_eq!(a["driver_cache_trim"], true);
        assert_eq!(a["mesh_scratch_mb"], 192);
        assert_eq!(a["disk"], 8);
        h["gpus"][1]["lanes"] = json!(64);
        assert!(derive(&h,&c).is_err());
        h["gpus"][1]["lanes"] = json!(16);
        h["gpus"][1]["max_lanes"] = json!(16);
        assert!(derive(&h,&c).is_err());
        h["gpus"][1]["max_lanes"] = json!(32);
        assert!(derive(&h,&c).is_ok());
        h["gpus"][1]["wave"] = json!(false);
        assert!(derive(&h,&c).is_err());
    }
    // Intel Arc A380 + i5-12400F + 16 GB RAM (GitHub Issue #4):
    // must enable lazy startup, drawn-only preload, and cap startup workers to 2.
    let arc = json!({"avx":true,"native":true,"cores":6,"threads":12,"ram":16384,
        "storage":[{"free":80000},{"free":80000}],
        "gpus":[{"id":"arc","name":"Intel(R) Arc(TM) A380 Graphics","vendor":0x8086,"dx12":true,"sm":102,"wave":true,"lanes":32,"max_lanes":32,"mesh":true,"vram":6144,"uma":false}]});
    let arc_plan = derive(&arc, &c).unwrap();
    assert_eq!(arc_plan["arch"], "Alchemist");
    assert_eq!(arc_plan["arc_safe"], true);
    assert_eq!(arc_plan["kept_mips_mb"], 64);
    let mut moved = c.clone();
    moved["gpu"] = json!("10de-1c03-0-0");
    moved["mode"] = json!("performance");
    let recovered = derive(&arc, &moved).unwrap();
    assert_eq!(recovered["gpu"]["id"], "arc");
    assert_eq!(recovered["scale_num"], "0.5");
    assert_eq!(arc_plan["lazy"], true);
    assert_eq!(arc_plan["preload_no_depth"], "drawn");
    assert_eq!(arc_plan["workers"], 2);
    assert_eq!(arc_plan["subrender"], 5);
    assert_eq!(arc_plan["thin"], 5);

    // Ivy Bridge 4C/8T + RTX 5050 8 GB + 16 GB RAM (GitHub Issue #7):
    let ivy = json!({"avx":true,"native":false,"cores":4,"threads":8,"ram":16384,
        "storage":[{"free":80000},{"free":80000}],
        "gpus":[{"id":"rtx5050","name":"NVIDIA GeForce RTX 5050","vendor":0x10de,"dx12":true,"sm":102,"wave":true,"lanes":32,"max_lanes":32,"mesh":true,"vram":8192,"uma":false}]});
    let ivy_plan = derive(&ivy, &c).unwrap();
    assert_eq!(ivy_plan["arch"], "Blackwell");
    assert_eq!(ivy_plan["mesh"], "native");
    assert_eq!(ivy_plan["lazy"], false);
    assert_eq!(ivy_plan["preload_no_depth"], "drawn");
    assert_eq!(ivy_plan["kept_mips_mb"], 128);
    assert_eq!(ivy_plan["workers"], 3);
    assert_eq!(ivy_plan["world"], 2);
    assert_eq!(ivy_plan["thin"], 4);

    // Synthetic Wave32 capability test. No physical Polaris or Proton validation.
    let rx570 = json!({"avx":true,"native":false,"cores":4,"threads":8,"ram":16384,
        "storage":[{"free":80000},{"free":80000}],
        "gpus":[{"id":"rx570","name":"Radeon RX 570 Series","vendor":0x1002,"dx12":true,"sm":102,"wave":true,"lanes":32,"max_lanes":32,"mesh":false,"vram":4096,"uma":false}]});
    let rx570_plan = derive(&rx570, &c).unwrap();
    assert_eq!(rx570_plan["arch"], "Polaris");
    assert_eq!(rx570_plan["mesh"], "emulated");
    assert_eq!(rx570_plan["xma_workers"], 3);
    assert_eq!(rx570_plan["heap_scatter"], 0);

    // AMD Polaris RX 580 2048SP on Windows Adrenalin (dx12:false, lanes:64):
    // must be rejected with a clear Polaris Enhanced Barriers + Wave32 explanation.
    let rx580_win = json!({"avx":true,"native":false,"cores":6,"threads":12,"ram":16384,
        "storage":[{"free":80000},{"free":80000}],
        "gpus":[{"id":"rx580","name":"Radeon RX 580 2048SP","vendor":0x1002,"dx12":false,"sm":103,"wave":true,"lanes":64,"max_lanes":64,"mesh":false,"vram":8192,"uma":false}]});
    let rx580_err = derive(&rx580_win, &c).unwrap_err();
    assert!(rx580_err.contains("Polaris") && rx580_err.contains("Enhanced Barriers"), "got: {rx580_err}");

    // 8C/16T Sandy Bridge Xeon + GTX 1070 Ti 8 GB + 16 GB RAM:
    // Keep two in-world pipeline workers, four XMA decoders and seven translation workers.
    let xeon = json!({"avx":true,"native":false,"cores":8,"threads":16,"ram":16384,
        "storage":[{"free":80000},{"free":80000}],
        "gpus":[{"id":"gtx1070ti","name":"NVIDIA GeForce GTX 1070 Ti","vendor":0x10de,"dx12":true,"sm":102,"wave":true,"lanes":32,"max_lanes":32,"mesh":false,"vram":8192,"uma":false}]});
    let xeon_plan = derive(&xeon, &c).unwrap();
    assert_eq!(xeon_plan["world"], 2);
    assert_eq!(xeon_plan["xma_workers"], 4);
    assert_eq!(xeon_plan["audio_dedicated_core"], false);
    assert_eq!(xeon_plan["heap_scatter"], 0);
    assert_eq!(xeon_plan["kept_mips_mb"], 128);
    assert_eq!(rx570_plan["kept_mips_mb"], 64);

    assert_eq!(tune_threads(4, 4, true), (5, 2));
    assert_eq!(tune_threads(4, 8, true), (5, 4));
    assert_eq!(tune_threads(6, 12, false), (5, 5));
    assert_eq!(tune_threads(8, 16, true), (6, 7));
    assert_eq!(tune_threads(12, 24, false), (7, 8));

    // 21:9 ultrawide monitors auto-select matching 21:9 resolution.
    let uw = json!({"avx":true,"native":false,"cores":8,"threads":16,"ram":16384,"width":3440,"height":1440,
        "storage":[{"free":80000},{"free":80000}],
        "gpus":[{"id":"gtx1070ti","name":"NVIDIA GeForce GTX 1070 Ti","vendor":0x10de,"dx12":true,"sm":102,"wave":true,"lanes":32,"max_lanes":32,"mesh":false,"vram":8192,"uma":false}]});
    assert_eq!(derive(&uw, &c).unwrap()["resolution"], "3440x1440");
    let uw1080 = json!({"avx":true,"native":false,"cores":8,"threads":16,"ram":16384,"width":2560,"height":1080,
        "storage":[{"free":80000},{"free":80000}],
        "gpus":[{"id":"gtx1070ti","name":"NVIDIA GeForce GTX 1070 Ti","vendor":0x10de,"dx12":true,"sm":102,"wave":true,"lanes":32,"max_lanes":32,"mesh":false,"vram":8192,"uma":false}]});
    assert_eq!(derive(&uw1080, &c).unwrap()["resolution"], "2560x1080");
}

#[test]
fn rejects_incomplete_shaders() {
    assert!(verify_shaders(std::path::Path::new("missing-shader-folder")).is_err());
}

#[test]
fn hybrid39_sync_meshemu_shadows_toggles_cleanly() {
    let dir = std::env::temp_dir().join(format!("sp_h39_shadows_{}", std::process::id()));
    let me = dir.join("meshemu");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&me).unwrap();
    let off = me.join("skip-shadows.txt.off");
    let on = me.join("skip-shadows.txt");
    let ini = dir.join("settings.ini");
    fs::write(&on, "shadows off").unwrap();
    fs::write(&ini, "[picture]\nshadow_rendering = off\n").unwrap();
    // Always restores skip-shadows.txt to .off so live F10 shadow switching keeps body shadows intact.
    sync_meshemu_shadows(&dir, &ini, true);
    assert!(off.is_file() && !on.exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn v109_sync_meshemu_cache_links_warm_and_records_hint() {
    let base = std::env::temp_dir().join(format!("sp_meshemu_sync_{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let vodka = base.join("new_release/runtime");
    let local = base.join("SandyPascalEdition");
    let legacy = base.join("Vodka-SandyPascal/cache/meshemu-cache");
    fs::create_dir_all(vodka.join("meshemu/cache")).unwrap();
    fs::create_dir_all(&legacy).unwrap();
    for i in 0..300 {
        fs::write(legacy.join(format!("s{i}.dxil")), b"x").unwrap();
    }
    sync_meshemu_cache(&vodka, &local, &base, true);
    let linked = vodka.join("meshemu/cache");
    assert!(linked.join("s0.dxil").is_file(), "warm cache must be linked into fresh runtime");
    assert!(local.join("meshemu-cache.path").is_file(), "hint file must be written");
    let _ = Command::new("powershell").args(["-NoProfile", "-Command", "if (Test-Path -LiteralPath $env:SP_LINK) { (Get-Item -LiteralPath $env:SP_LINK -Force).Delete() }"]).env("SP_LINK", &linked).creation_flags(CREATE_NO_WINDOW).output();
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn v112_seed_upscaler_defaults_unlocks_f10_and_preserves_user_choices() {
    let dir = std::env::temp_dir().join(format!("sp_seed_upscaler_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let ini_path = dir.join("data/7952987A/settings.ini");

    // Fresh install: seeds `upscaler_mode` from plan without locking `upscaler`.
    seed_upscaler_defaults(&ini_path, "balanced");
    let rows = ini::parse_settings_ini(&ini_path);
    assert_eq!(rows.iter().find(|r| r.key == "upscaler_mode").unwrap().value, "balanced");
    assert_eq!(rows.iter().find(|r| r.key == "upscaler").unwrap().value, "default");

    // Subsequent launch must NEVER overwrite an explicit user choice.
    seed_upscaler_defaults(&ini_path, "performance");
    let rows2 = ini::parse_settings_ini(&ini_path);
    assert_eq!(rows2.iter().find(|r| r.key == "upscaler_mode").unwrap().value, "balanced");

    let _ = fs::remove_dir_all(&dir);
}
#[test]
fn switching_junction_never_removes_cache_files() {
    let home=std::env::temp_dir().join(format!("sp-link-{}",std::process::id()));
    fs::create_dir(&home).unwrap();
    let link=home.join("cache");
    let (a,b)=(home.join("первый"),home.join("second"));
    for path in [&a,&b] {fs::create_dir(path).unwrap();fs::write(path.join("test"),path.to_string_lossy().as_bytes()).unwrap();}
    for target in [&a,&b,&a] {
        assert!(create_junction(&link,target));
        assert_eq!(fs::canonicalize(&link).unwrap(),fs::canonicalize(target).unwrap());
        assert_eq!(fs::read(link.join("test")).unwrap(),target.to_string_lossy().as_bytes());
        assert!(a.join("test").exists() && b.join("test").exists());
    }
    assert!(is_reparse_point(&link));
    fs::remove_dir(&link).unwrap();
    fs::remove_dir_all(home).unwrap();
}
