#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#[path="../../scene.rs"] mod scene;

mod ini;
mod portable;
mod cache_drive;
mod mesh_check;
mod discovery;
mod language;
mod updater;
mod saves;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::platform::windows::WindowExtWindows;
use tao::window::WindowBuilder;
use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DwmSetWindowAttribute,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use wry::http::{Response, header::CONTENT_TYPE};
use wry::{WebViewBuilder, WebViewBuilderExtWindows};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DETACHED_PROCESS: u32 = 0x0000_0008;

const HTML_INDEX: &[u8] = include_bytes!("../../ui/index.html");
const CSS_STYLES: &[u8] = include_bytes!("../../ui/styles.css");
const JS_APP: &[u8] = include_bytes!("../../ui/app.js");
const IMG_LOGO: &[u8] = include_bytes!("../../assets/sunset-mark.png");
const IMG_BACKDROP: &[u8] = include_bytes!("../../assets/sunset.png");

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
struct EngineConfig {
    close_on_launch: bool,
    async_compute: bool,
    submit_ahead: bool,
    defer_lists: bool,
    thin_submit_ahead: bool,
    heap_scatter: bool,
    smart_barriers: bool,
    pingpong_scratch: bool,
    audio_lock: bool,
    tick_hold: bool,
    wasapi_device_ms: u32,
    audio_buffer_ms: u32,
    xma_hold_ms: u32,
    dsp_mode: String,
    title_priority_max: i32,
    disable_ecoqos: bool,
    skip_shadow_mesh: String,
    pipeline_precompile: String,
    mouse_smooth_ms: u32,
    prompts: String,
    rain_fix: bool,
    ambient: String,
    ambient_chroma_scrub: bool,
    driver_cache_trim: bool,
    hang_workaround: String,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            close_on_launch: false,
            async_compute: false,
            submit_ahead: true,
            defer_lists: true,
            thin_submit_ahead: true,
            heap_scatter: false,
            smart_barriers: true,
            pingpong_scratch: true,
            audio_lock: false,
            tick_hold: true,
            wasapi_device_ms: 100,
            audio_buffer_ms: 250,
            xma_hold_ms: 900,
            dsp_mode: "async".to_owned(),
            title_priority_max: 0,
            disable_ecoqos: true,
            skip_shadow_mesh: "off".to_owned(),
            pipeline_precompile: "auto".to_owned(),
            mouse_smooth_ms: 12,
            prompts: "auto".to_owned(),
            rain_fix: true,
            ambient: "0.60".to_owned(),
            ambient_chroma_scrub: true,
            driver_cache_trim: true,
            hang_workaround: "off".to_owned(),
        }
    }
}

#[derive(Clone)]
struct Paths {
    game_root: PathBuf,
    vodka_dir: PathBuf,
    local_root: PathBuf,
    settings_ini: PathBuf,
    bindings_ini: PathBuf,
    latest_log: PathBuf,
    engine_cfg: PathBuf,
}

impl Paths {
    fn active(&self,refresh:bool)->Self {
        let save=if refresh {saves::refresh(&self.local_root)} else {saves::read(&self.local_root)};
        let title=saves::data(&self.local_root,&save).join("7952987A");
        let mut p=self.clone();
        p.settings_ini=title.join("settings.ini");
        p.bindings_ini=title.join("bindings-gtav.ini");
        p
    }
    fn data_dir(&self)->PathBuf{
        self.settings_ini.parent().unwrap().parent().unwrap().to_owned()
    }
    fn detect() -> Self {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from("."));

        let game_root = exe_dir.clone();
        let vodka_dir = exe_dir.join("runtime");
        let local_root = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
            .join("SandyPascalEdition");
        let title_data = local_root.join("data").join("7952987A");


        Self {
            game_root,
            vodka_dir,
            settings_ini: title_data.join("settings.ini"),
            bindings_ini: title_data.join("bindings-gtav.ini"),
            latest_log: local_root.join("logs").join("latest.log"),
            engine_cfg: local_root.join(format!("engine-{}",portable::machine())),
            local_root,
        }
    }
}

fn load_engine(paths: &Paths) -> EngineConfig {
    fs::read_to_string(&paths.engine_cfg)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn find_pids(exe_name: &str) -> Vec<u32> {
    let target = exe_name.to_ascii_lowercase();
    let mut pids = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return pids;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                let end = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..end]).to_ascii_lowercase();
                if name == target {
                    pids.push(entry.th32ProcessID);
                }
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
    }
    pids
}

fn read_snapshot(paths:&Paths)->Value {
    let mut v=portable::snapshot(paths);
    if v["game_running"] != true {
        v["save"]=saves::read(&paths.local_root);
    }
    v["runtime_present"]=json!(paths.vodka_dir.join("vodka.exe").is_file()&&paths.vodka_dir.join("D3D12/D3D12Core.dll").is_file()&&paths.vodka_dir.join("shader-replace").is_dir());
    let dir=portable::game(paths);
    v["game_present"]=json!(dir.join(discovery::EXE).is_file());
    v["game_path"]=json!(dir);
    v["search"]=discovery::status();
    v["attached"]=json!(portable::attached(paths));

    v
}

fn read_log_tail(path: &Path, max_lines: usize) -> Vec<String> {
    let Ok(mut f) = File::open(path) else {
        return vec!["Лог пока пуст. Запустите игру, чтобы увидеть события.".into()];
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(48 * 1024);
    let _ = f.seek(SeekFrom::Start(start));
    let mut buf = Vec::new();
    if f.read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&buf);
    let all: Vec<String> = text.lines().map(|l| l.to_owned()).collect();
    let skip = all.len().saturating_sub(max_lines);
    all.into_iter().skip(skip).collect()
}

// Use the same adapter and translation environment for Play, preflight and both preparation paths.
fn configure_profile(cmd:&mut Command, paths:&Paths, plan:&portable::Plan, eng:&EngineConfig, playing:bool) -> Result<(),String> {
    let b = |v: bool| if v { "1" } else { "0" };
    cmd.env("LARP_LANG", if language::is_english(&paths.local_root) { "en" } else { "ru" })
        .env("LARP_FSR_PATH", paths.vodka_dir.join("fsr"))
        .env("LARP_ASYNC_COMPUTE", b(eng.async_compute))
        .env("LARP_SUBMIT_AHEAD", b(eng.submit_ahead))
        .env("LARP_DEFER_LISTS", b(eng.defer_lists))
        .env("LARP_HEAP_SCATTER", b(eng.heap_scatter))
        .env("LARP_AUDIO_PRIORITY", "1")
        .env("LARP_AUDIO_REALTIME", "1")
        .env("SP_AUDIO_LOCK", b(eng.audio_lock))
        .env("LARP_TICK_HOLD", b(eng.tick_hold))
        .env("LARP_AUDIO_BUFFER_MS", eng.audio_buffer_ms.min(500).to_string())
        .env("LARP_PC_AUDIO_OPT", "1")
        .env("LARP_TITLE_PRIORITY_MAX", eng.title_priority_max.to_string())
        .env("LARP_DISABLE_ECOQOS", b(eng.disable_ecoqos))
        .env("LARP_DRIVER_CACHE_TRIM", b(eng.driver_cache_trim))
        .env("LARP_SKIP_SHADOW_MESH", if eng.skip_shadow_mesh=="pascal" {"far"} else {&eng.skip_shadow_mesh})
        .env("LARP_MNK", "1")
        .env("LARP_MNK_BINDINGS", &paths.bindings_ini)
        .env("LARP_AMBIENT", &eng.ambient)
        .env("LARP_AMBIENT_CHROMA_SCRUB", b(eng.ambient_chroma_scrub))
        .env("LARP_RAIN_FIX", b(eng.rain_fix));
    let prompts = eng.prompts.trim().to_ascii_lowercase();
    if matches!(prompts.as_str(), "keys" | "xbox" | "playstation") {
        cmd.env("LARP_PROMPTS", prompts);
    } else {
        cmd.env_remove("LARP_PROMPTS");
    }
    if !portable::custom(paths) {
        for key in ["LARP_ASYNC_COMPUTE","LARP_SUBMIT_AHEAD","LARP_DEFER_LISTS","LARP_HEAP_SCATTER","LARP_TITLE_PRIORITY_MAX","LARP_DISABLE_ECOQOS","LARP_SKIP_SHADOW_MESH","LARP_AMBIENT","LARP_DRIVER_CACHE_TRIM"]{
            cmd.env_remove(key);
        }
    }
    cmd.env("LARP_RECOMP_TUPDATE_OPT", "0")
        .env("LARP_ANIM_LPT_PRIO", "0")
        .env("LARP_HEAP_GAP", "4096")
        .env("LARP_ENTRY_BUSY_DIRECT", "1");
    portable::configure(cmd,paths,plan,playing)?;
    match eng.pipeline_precompile.trim().to_ascii_lowercase().as_str() {
        "full" => {
            cmd.env("LARP_LAZY_PIPELINES", "0")
                .env("LARP_PRELOAD_NO_DEPTH", "auto");
        }
        "lazy" => {
            cmd.env("LARP_LAZY_PIPELINES", "1")
                .env("LARP_PRELOAD_NO_DEPTH", "drawn");
        }
        _ => {}
    }
    Ok(())
}

fn launch_game(paths: &Paths) -> Result<Value, String> {
    if !find_pids("vodka.exe").is_empty() {
        return Err("Игра уже запущена.".to_owned());
    }
    if !portable::attached(paths){return Err("Подтвердите папку игры в профиле".into())}
    let dir=portable::game(paths);
    discovery::validate(&dir)?;
    let plan=portable::plan(paths)?;
    let vodka_exe=paths.vodka_dir.join("vodka.exe");
    if !vodka_exe.exists() {
        return Err(format!("Не найден бинарь: {}", vodka_exe.display()));
    }
    let title_exe = dir.join(discovery::EXE);
    if !title_exe.exists() {
        return Err(format!("Не найден образ игры: {}", title_exe.display()));
    }
    cache_drive::validate(&paths.local_root)?;
    if prepare_state().lock().unwrap_or_else(|e| e.into_inner()).running || !find_pids("meshemu-conv.exe").is_empty() {return Err("Preparation in progress / Идёт подготовка кэша".into());}
    let cache_dir = portable::cache(paths,&plan);
    let data_dir=paths.data_dir();
    saves::backup(&paths.local_root,&data_dir).map_err(|e|format!("Не удалось создать копию сохранений. {e}"))?;
    if !find_pids("vodka.exe").is_empty(){return Err("Игра уже запущена.".into())}
    portable::init(paths);
    let logs_dir = paths.local_root.join("logs");
    for d in [&cache_dir, &data_dir, &logs_dir] {
        fs::create_dir_all(d).map_err(|e| format!("Cannot create {}: {e}", d.display()))?;
    }

    let eng = load_engine(paths);

    // Preserve one prior run, including crashes. Never kill helpers by image name.
    if paths.latest_log.is_file() {
        let previous = paths.latest_log.with_file_name("previous.log");
        fs::rename(&paths.latest_log, previous)
            .map_err(|e| format!("Не удалось сохранить предыдущий лог. Проверьте, завершился ли предыдущий запуск. {e}"))?;
    }
    let log_file = File::create_new(&paths.latest_log)
        .map_err(|e| format!("Не удалось создать latest.log: {e}"))?;
    let log_err = log_file.try_clone().map_err(|e| e.to_string())?;

    let mut cmd = Command::new(&vodka_exe);
    cmd.current_dir(&paths.vodka_dir)
        .args(["run"])
        .arg(&title_exe)
        .args(["--execute", "--console", "series-s"])
        .env("LARP_GAME_DIR", &dir)
        .env("LARP_CACHE_DIR", &cache_dir)
        .env("LARP_DATA_DIR", &data_dir)
        .env("VODKA_LOG_DIR", &logs_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(log_err))
        .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);

    configure_profile(&mut cmd, paths, &plan, &eng, true)?;
    let child=cmd.spawn().map_err(|e| format!("Ошибка запуска vodka.exe: {e}"))?;
    fs::write(paths.local_root.join("session.json"),child.id().to_string()).map_err(|e|e.to_string())?;
    Ok(json!({ "launched": true, "close_on_launch": eng.close_on_launch }))
}

#[derive(Default)]
struct PrepareState {
    running: bool,
    pid: Option<u32>,
    mode: String,
    ok: Option<bool>,
    lines: Vec<String>,
    summary: String,
}

fn prepare_state() -> &'static Arc<Mutex<PrepareState>> {
    static STATE: OnceLock<Arc<Mutex<PrepareState>>> = OnceLock::new();
    STATE.get_or_init(|| Arc::new(Mutex::new(PrepareState::default())))
}

fn normalize_prepare_mode(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "fast" => "fast",
        "full" => "full",
        _ => "balanced",
    }
}

fn start_prepare_shaders(paths: &Paths, raw_mode: &str) -> Result<Value, String> {
    if !find_pids("vodka.exe").is_empty() {
        return Err("Сначала закройте игру (vodka.exe) или дождитесь завершения прекомпиляции.".into());
    }
    {
        let st = prepare_state().lock().unwrap_or_else(|e| e.into_inner());
        if st.running {
            return Err("Прекомпиляция шейдеров уже выполняется.".into());
        }
    }
    if !portable::attached(paths) {
        return Err("Подтвердите папку игры в профиле".into());
    }
    let dir = portable::game(paths);
    discovery::validate(&dir)?;
    let plan = portable::plan(paths)?;
    let vodka_exe = paths.vodka_dir.join("vodka.exe");
    if !vodka_exe.is_file() {
        return Err(format!("Не найден бинарь: {}", vodka_exe.display()));
    }
    let cache_dir = portable::cache(paths, &plan);
    let data_dir = paths.data_dir();
    let logs_dir = paths.local_root.join("logs");
    for d in [&cache_dir, &data_dir, &logs_dir] {
        fs::create_dir_all(d).map_err(|e| format!("Cannot create {}: {e}", d.display()))?;
    }
    cache_drive::validate(&paths.local_root)?;
    let mode = normalize_prepare_mode(raw_mode);
    let log_path = logs_dir.join("prepare-shaders.log");

    let mut cmd = Command::new(&vodka_exe);
    cmd.current_dir(&paths.vodka_dir)
        .args(["prepare-shaders", "--console", "series-s", "--prepare-mode", mode])
        .arg(&dir)
        .env("LARP_GAME_DIR", &dir)
        .env("LARP_CACHE_DIR", &cache_dir)
        .env("LARP_DATA_DIR", &data_dir)
        .env("VODKA_LOG_DIR", &logs_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);
    configure_profile(&mut cmd,paths,&plan,&load_engine(paths),false)?;

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Ошибка запуска prepare-shaders: {e}"))?;
    let pid = child.id();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    {
        let mut st = prepare_state().lock().unwrap_or_else(|e| e.into_inner());
        st.running = true;
        st.pid = Some(pid);
        st.mode = mode.to_owned();
        st.ok = None;
        st.lines.clear();
        st.lines.push(format!("Запуск оффлайн-прекомпиляции (режим: {mode})…"));
        st.summary = format!("Выполняется прекомпиляция ({mode})…");
    }

    let state = Arc::clone(prepare_state());
    let log_file = Arc::new(Mutex::new(File::create(&log_path).ok()));
    let push_line = |state: &Arc<Mutex<PrepareState>>, log_file: &Arc<Mutex<Option<File>>>, line: String| {
        if let Ok(mut guard) = log_file.lock()
            && let Some(ref mut f) = *guard
        {
            let _ = writeln!(f, "{line}");
        }
        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
        if !line.trim().is_empty() {
            st.summary = line.clone();
        }
        st.lines.push(line);
        if st.lines.len() > 160 {
            let drain = st.lines.len() - 160;
            st.lines.drain(..drain);
        }
    };

    if let Some(err_stream) = stderr {
        let st_err = Arc::clone(&state);
        let lf_err = Arc::clone(&log_file);
        std::thread::spawn(move || {
            for line in BufReader::new(err_stream).lines().map_while(Result::ok) {
                push_line(&st_err, &lf_err, line);
            }
        });
    }

    let meshemu_stage = portable::meshemu_conv_paths(paths, &plan);
    let meshemu_jobs = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 16))
        .unwrap_or(4);
    let vodka_dir_bg = paths.vodka_dir.clone();
    let cache_version_file = paths.local_root.join("cache-version.txt");

    std::thread::spawn(move || {
        if let Some(out_stream) = stdout {
            for line in BufReader::new(out_stream).lines().map_while(Result::ok) {
                push_line(&state, &log_file, line);
            }
        }
        let status = child.wait();
        let stage1_ok = matches!(&status, Ok(s) if s.success());
        if !stage1_ok {
            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
            st.running = false;
            st.pid = None;
            let msg = match status {
                Ok(s) => format!("Прекомпиляция остановлена (код: {}).", s.code().unwrap_or(-1)),
                Err(e) => format!("Ошибка ожидания процесса: {e}"),
            };
            st.ok = Some(false);
            st.summary = msg.clone();
            st.lines.push(msg);
            return;
        }

        // Stage 2: Convert all dumped mesh shaders to meshemu v12 + corner VS offline on SSD
        if let Some((conv_exe, dump_dir, cache_dir)) = meshemu_stage {
            push_line(
                &state,
                &log_file,
                format!(
                    "Этап 2/2: конвертация меш-шейдеров meshemu v12 ({meshemu_jobs} потоков)..."
                ),
            );
            let mut conv_cmd = Command::new(&conv_exe);
            conv_cmd
                .current_dir(&vodka_dir_bg)
                .args(["convert"])
                .arg(&dump_dir)
                .arg(&cache_dir)
                .args(["--jobs", &meshemu_jobs.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .creation_flags(CREATE_NO_WINDOW);
            match conv_cmd.spawn() {
                Ok(mut c2) => {
                    let pid2 = c2.id();
                    {
                        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                        st.pid = Some(pid2);
                    }
                    if let Some(err2) = c2.stderr.take() {
                        let st_e = Arc::clone(&state);
                        let lf_e = Arc::clone(&log_file);
                        std::thread::spawn(move || {
                            for line in BufReader::new(err2).lines().map_while(Result::ok) {
                                push_line(&st_e, &lf_e, line);
                            }
                        });
                    }
                    if let Some(out2) = c2.stdout.take() {
                        for line in BufReader::new(out2).lines().map_while(Result::ok) {
                            push_line(&state, &log_file, line);
                        }
                    }
                    let s2 = c2.wait();
                    let report = mesh_check::verify(&dump_dir,&cache_dir);
                    push_line(&state, &log_file, report.as_ref().unwrap_or_else(|e|e).clone());
                    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                    st.running = false;
                    st.pid = None;
                    match s2 {
                        Ok(s) if s.success() => {
                            let ok = report.is_ok();
                            if ok {
                                let _ = fs::write(&cache_version_file, updater::CURRENT_VERSION);
                            }
                            st.ok = Some(ok);
                            let msg = report.unwrap_or_else(|e|e);
                            st.summary = msg.clone();
                            st.lines.push(msg);
                        }
                        Ok(s) => {
                            let msg = format!("Конвертация meshemu остановлена (код: {}).", s.code().unwrap_or(-1));
                            st.ok = Some(false);
                            st.summary = msg.clone();
                            st.lines.push(msg);
                        }
                        Err(e) => {
                            let msg = format!("Ошибка ожидания meshemu-conv: {e}");
                            st.ok = Some(false);
                            st.summary = msg.clone();
                            st.lines.push(msg);
                        }
                    }
                    return;
                }
                Err(e) => {
                    let msg = format!("Не удалось запустить meshemu-conv: {e}");
                    push_line(&state, &log_file, msg.clone());
                    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                    st.running = false;
                    st.pid = None;
                    st.ok = Some(false);
                    st.summary = msg;
                    return;
                }
            }
        }

        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
        let _ = fs::write(&cache_version_file, updater::CURRENT_VERSION);
        st.running = false;
        st.pid = None;
        let msg = "Подготовка шейдеров завершена. Этап meshemu пропущен (не требуется или нет дампов).".to_owned();
        st.ok = Some(true);
        st.summary = msg.clone();
        st.lines.push(msg);
    });

    Ok(json!({ "started": true, "mode": mode, "pid": pid }))
}

fn read_prepare_status() -> Value {
    let st = prepare_state().lock().unwrap_or_else(|e| e.into_inner());
    json!({
        "running": st.running,
        "mode": st.mode,
        "ok": st.ok,
        "summary": st.summary,
        "lines": st.lines,
    })
}

fn cancel_prepare_shaders() -> Result<Value, String> {
    let pid = {
        let st = prepare_state().lock().unwrap_or_else(|e| e.into_inner());
        if !st.running {
            return Ok(json!({ "cancelled": false }));
        }
        st.pid
    };
    if let Some(pid) = pid {
        use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
        // SAFETY: terminates only the launcher-spawned prepare-shaders child PID.
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if !h.is_null() {
                let _ = TerminateProcess(h, 1);
                CloseHandle(h);
            }
        }
    }
    Ok(json!({ "cancelled": true }))
}

fn run_check(paths: &Paths) -> Result<Value, String> {
    let dir=portable::game(paths);
    discovery::validate(&dir)?;
    let plan = portable::plan(paths)?;
    let vodka_exe = paths.vodka_dir.join("vodka.exe");
    let out = Command::new(&vodka_exe)
        .arg("config")
        .current_dir(&paths.vodka_dir)
        .env("LARP_GAME_DIR", &dir)
        .env("LARP_CACHE_DIR", portable::cache(paths,&plan))
        .env("LARP_DATA_DIR", paths.data_dir())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| e.to_string())?;
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(json!({ "ok": out.status.success(), "output": text.trim() }))
}

fn open_target(paths: &Paths, target: &str) -> Result<(), String> {
    let arg = match target {
        "discord" => "https://discord.gg/47FNPnnfDa".to_owned(),
        "logs" => paths.local_root.join("logs").to_string_lossy().into_owned(),
        "saves" => paths.data_dir().join("7952987A").join("saves").to_string_lossy().into_owned(),
        "data" => paths.data_dir().join("7952987A").to_string_lossy().into_owned(),
        "game" => portable::game(paths).to_string_lossy().into_owned(),
        _ => return Err("Неизвестная цель".into()),
    };
    Command::new("explorer.exe")
        .arg(&arg)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[derive(Debug)]
enum UserEvent {
    Ipc(String),
    Reveal,
    AsyncDone(u64, &'static str, Result<Value, String>),
    UpdateDone(u64, &'static str, Result<Value, String>),
}

fn handle_api(
    cmd: &str,
    payload: &Value,
    paths: &Paths,
    window: &tao::window::Window,
    control_flow: &mut ControlFlow,
) -> Result<Value, String> {
    let selected;
    let paths = if matches!(cmd,"get_bootstrap"|"save_f10"|"save_binding"|"open_path"|"run_check"|"launch_game"|"prepare_shaders") {
        selected=paths.active(matches!(cmd,"get_bootstrap"|"run_check"|"launch_game"|"open_path"|"prepare_shaders"));
        &selected
    } else {paths};
    match cmd {
        "cache_status" => cache_drive::status(paths,payload["drives"]==true),
        "cache_select" => cache_drive::start(paths,payload["drive"].as_str().ok_or("Drive")?),
        "language" => language::save(paths,payload),
        "pick_game" => {
            use windows_sys::Win32::UI::Controls::Dialogs::*;
            use std::os::windows::ffi::OsStringExt;
            let mut buf=vec![0u16;32768];
            let filter:Vec<u16>="Title Executable\0game_scarlett_master.exe\0\0".encode_utf16().collect();
            let mut dlg=OPENFILENAMEW::default();
            dlg.lStructSize=std::mem::size_of::<OPENFILENAMEW>() as u32;
            dlg.hwndOwner=window.hwnd() as _;
            dlg.lpstrFilter=filter.as_ptr();dlg.lpstrFile=buf.as_mut_ptr();dlg.nMaxFile=buf.len() as u32;
            dlg.Flags=OFN_FILEMUSTEXIST|OFN_PATHMUSTEXIST|OFN_NOCHANGEDIR|OFN_EXPLORER;
            if unsafe{GetOpenFileNameW(&mut dlg)}==0{return Ok(Value::Null)}
            let end=buf.iter().position(|c|*c==0).unwrap_or(buf.len());
            let file=PathBuf::from(std::ffi::OsString::from_wide(&buf[..end]));
            if !file.file_name().is_some_and(|n|n.eq_ignore_ascii_case(discovery::EXE)){return Err("Выберите game_scarlett_master.exe".into())}
            Ok(json!(file.parent()))
        },
        "search_game" => {portable::discover(paths,true);Ok(discovery::status())},
        "platform" => portable::platform(paths),
        "profile" => portable::save(paths,payload),
        "window_max" => {window.set_maximized(!window.is_maximized());Ok(json!(true))}
        "window_minimize" => {
            window.set_minimized(true);
            Ok(json!({ "ok": true }))
        }
        "window_close" => {
            cache_drive::idle()?;
            *control_flow = ControlFlow::Exit;
            Ok(json!({ "ok": true }))
        }
        "window_drag" => {
            let _ = window.drag_window();
            Ok(json!({ "ok": true }))
        }
        "get_bootstrap" => {
            let f10 = ini::parse_settings_ini(&paths.settings_ini);
            let bindings = ini::parse_bindings_ini(&paths.bindings_ini);
            let engine = load_engine(paths);

            let status = read_snapshot(paths);
            let cache_ver = fs::read_to_string(paths.local_root.join("cache-version.txt"))
                .unwrap_or_default();
            let cache_needs_v2_rebuild = !cache_ver.trim().starts_with("2.");
            Ok(json!({
                "version": updater::CURRENT_VERSION,
                "cache_needs_v2_rebuild": cache_needs_v2_rebuild,
                "update_error": fs::read_to_string(paths.local_root.join("update/last-error.txt")).unwrap_or_default(),
                "f10": f10,
                "bindings": bindings,
                "engine": engine,

                "status": status,
                "paths": {
                    "settings_ini": paths.settings_ini,
                    "bindings_ini": paths.bindings_ini,
                    "latest_log": paths.latest_log,
                    "vodka_exists": paths.vodka_dir.join("vodka.exe").exists(),
                }
            }))
        }
        "open_discord" => open_target(paths,"discord").map(|_|json!(true)),
        "open_release" => {
            let url = payload.get("url").and_then(|v| v.as_str());
            updater::open_release(url)
        }
        "get_status" => Ok(read_snapshot(paths)),
        "get_logs" => Ok(json!({
            "lines": read_log_tail(&paths.latest_log, 140),
            "status": read_snapshot(paths),
        })),
        "save_f10" => {
            let updates = payload
                .get("updates")
                .and_then(|v| v.as_object())
                .ok_or("Некорректный формат updates")?;
            let mut map = HashMap::new();
            for (k, v) in updates {
                if let Some(s) = v.as_str() {
                    map.insert(k.clone(), s.to_owned());
                }
            }
            let count=map.len();ini::save_settings(&paths.settings_ini,map)?;
            Ok(json!({ "saved": count, "f10": ini::parse_settings_ini(&paths.settings_ini) }))
        }
        "save_binding" => {
            let key = payload.get("key").and_then(|v| v.as_str()).ok_or("Нет key")?;
            let value = payload.get("value").and_then(|v| v.as_str()).ok_or("Нет value")?;
            let mut map = HashMap::new();
            map.insert(key.to_owned(), value.to_owned());
            ini::update_ini_keys(&paths.bindings_ini, &map)?;
            Ok(json!({ "ok": true }))
        }
        "save_engine" => {
            let prev = load_engine(paths);
            let cfg: EngineConfig =
                serde_json::from_value(payload.clone()).map_err(|e| e.to_string())?;
            let _ = fs::create_dir_all(&paths.local_root);
            let json_str = serde_json::to_string_pretty(&cfg).map_err(|e| e.to_string())?;
            let pending = paths.engine_cfg.with_extension("json.tmp");
            fs::write(&pending, json_str)
                .and_then(|_| fs::rename(&pending, &paths.engine_cfg))
                .map_err(|e| e.to_string())?;
            let next_prompts = cfg.prompts.trim().to_ascii_lowercase();
            if next_prompts != prev.prompts.trim().to_ascii_lowercase()
                && matches!(next_prompts.as_str(), "auto" | "keys" | "xbox" | "playstation")
            {
                let active = paths.active(false);
                let mut map = HashMap::new();
                map.insert("Prompts".to_owned(), next_prompts);
                let _ = ini::update_ini_keys(&active.bindings_ini, &map);
            }
            Ok(json!({ "ok": true }))
        }
        "launch_game" => launch_game(paths),
        "stop_game" => {
            portable::close(paths)
        }
        "run_check" => run_check(paths),
        "prepare_shaders" => {
            let mode = payload.get("mode").and_then(|v| v.as_str()).unwrap_or("balanced");
            start_prepare_shaders(paths, mode)
        }
        "prepare_status" => Ok(read_prepare_status()),
        "cancel_prepare" => cancel_prepare_shaders(),
        "clear_dstorage" => portable::clear_dstorage(paths),
        "open_path" => {
            let target = payload.get("target").and_then(|v| v.as_str()).unwrap_or("");
            open_target(paths, target)?;
            Ok(json!({ "ok": true }))
        }
        _ => Err(format!("Неизвестная команда: {cmd}")),
    }
}

fn apply_win11_obsidian_frame(window: &tao::window::Window) {
    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn CreateSolidBrush(color: u32) -> isize;
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetClassLongPtrW(hwnd: windows_sys::Win32::Foundation::HWND, index: i32, value: isize) -> isize;
    }
    const GCLP_HBRBACKGROUND: i32 = -10;
    // Exact BGR for #100c20 matching WebView2's background color (16, 12, 32)
    // so Win32 never flashes a white background brush before WebView2 commits.
    const OBSIDIAN_BGR: u32 = 0x0020_0C10;
    let hwnd = window.hwnd() as windows_sys::Win32::Foundation::HWND;
    let dark: i32 = 1;
    let round_corners: i32 = 2; // DWMWCP_ROUND
    unsafe {
        let brush = CreateSolidBrush(OBSIDIAN_BGR);
        if brush != 0 {
            SetClassLongPtrW(hwnd, GCLP_HBRBACKGROUND, brush);
        }
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&dark as *const i32).cast(),
            std::mem::size_of::<i32>() as u32,
        );
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            (&round_corners as *const i32).cast(),
            std::mem::size_of::<i32>() as u32,
        );
    }
}

fn main() {
    if std::env::args_os().nth(1).as_deref()==Some(std::ffi::OsStr::new("--find-game")){
        let p=Paths::detect();
        let start=std::time::Instant::now();
        portable::discover(&p,false);
        while discovery::status()["running"]==true {std::thread::sleep(std::time::Duration::from_millis(1))}
        println!("{}",json!({"ms":start.elapsed().as_millis(),"attached":portable::attached(&p),"search":discovery::status()}));
        return;
    }
    if std::env::args_os().nth(1).as_deref()==Some(std::ffi::OsStr::new("--save-preview")) {
        println!("{}",saves::read(&Paths::detect().local_root)); return;
    }
    if std::env::args_os().nth(1).as_deref()==Some(std::ffi::OsStr::new("--check-updates")) {
        match updater::check_latest() {
            Ok(v)=>println!("{v}"),
            Err(e)=>{eprintln!("{e}");std::process::exit(1)}
        }
        return;
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--preflight")) {
        let p = Paths::detect().active(true);
        let mut cmd = Command::new(p.vodka_dir.join("vodka.exe"));
        cmd.env("LARP_DATA_DIR",p.data_dir()).env("LARP_MNK_BINDINGS",&p.bindings_ini);
        match portable::plan(&p).and_then(|plan| {
            cmd.env("LARP_CACHE_DIR",portable::cache(&p,&plan));
            configure_profile(&mut cmd,&p,&plan,&load_engine(&p),false)
        }) {
            Ok(()) => {
                for (key, value) in cmd.get_envs() {
                    if let Some(v) = value {
                        println!("{}={}", key.to_string_lossy(), v.to_string_lossy());
                    }
                }
            }
            Err(e) => { eprintln!("{e}"); std::process::exit(1); }
        }
        return;
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--prepare-shaders")) {
        let mode = std::env::args().nth(2).unwrap_or_else(|| "balanced".into());
        let mode = normalize_prepare_mode(&mode);
        let p = Paths::detect().active(true);
        let dir = portable::game(&p);
        let run = discovery::validate(&dir).and_then(|()| {
            cache_drive::validate(&p.local_root)?;
            if !find_pids("vodka.exe").is_empty() || !find_pids("meshemu-conv.exe").is_empty(){ return Err("Game or converter active".to_string()); }
            let plan = portable::plan(&p)?;
            let cache_dir = portable::cache(&p, &plan);
            let data_dir = p.data_dir();
            let logs_dir = p.local_root.join("logs");
            for d in [&cache_dir, &data_dir, &logs_dir] {
                fs::create_dir_all(d).map_err(|e| e.to_string())?;
            }
            let mut cmd = Command::new(p.vodka_dir.join("vodka.exe"));
            cmd.current_dir(&p.vodka_dir)
                .args(["prepare-shaders", "--console", "series-s", "--prepare-mode", mode])
                .arg(&dir)
                .env("LARP_GAME_DIR", &dir)
                .env("LARP_CACHE_DIR", &cache_dir)
                .env("LARP_DATA_DIR", &data_dir)
                .env("VODKA_LOG_DIR", &logs_dir);
            configure_profile(&mut cmd,&p,&plan,&load_engine(&p),false)?;
            let status = cmd.status().map_err(|e| e.to_string())?;
            if !status.success() {
                return Err(format!("prepare-shaders exited with {status}"));
            }
            if let Some((conv_exe, dump_dir, cache_dir)) = portable::meshemu_conv_paths(&p, &plan) {
                let jobs = std::thread::available_parallelism()
                    .map(|n| n.get().clamp(2, 16))
                    .unwrap_or(4);
                println!("Stage 2/2: meshemu-conv convert ({jobs} threads)...");
                let s2 = Command::new(&conv_exe)
                    .current_dir(&p.vodka_dir)
                    .args(["convert"])
                    .arg(&dump_dir)
                    .arg(&cache_dir)
                    .args(["--jobs", &jobs.to_string()])
                    .status()
                    .map_err(|e| e.to_string())?;
                if !s2.success() {
                    return Err(format!("meshemu-conv exited with {s2}"));
                }
                println!("{}",mesh_check::verify(&dump_dir,&cache_dir)?);
            }
            Ok(())
        });
        if let Err(e) = run {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }
    if std::env::args_os().nth(1).as_deref()==Some(std::ffi::OsStr::new("--inspect")) {
        let p=Paths::detect();
        match portable::platform(&p) {
            Ok(v)=>println!("{v}"),
            Err(e)=>{eprintln!("{e}");std::process::exit(1)}
        }
        return
    }
    let paths = Paths::detect();
    portable::init(&paths);
    portable::discover(&paths,false);

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let window = WindowBuilder::new()
        .with_title("SandyPascal Studio")
        .with_inner_size({let screen=event_loop.primary_monitor();let k=screen.map_or(0.70,|m|{let d=m.size().to_logical::<f64>(m.scale_factor());(d.width*0.90/1563.0).min(d.height*0.83/1006.0).clamp(0.42,0.70)});LogicalSize::new(1563.0*k,1006.0*k)})
        .with_min_inner_size(LogicalSize::new(650.0, 418.0))
        .with_visible(false)
        .with_decorations(false)
        .with_resizable(true)
        .build(&event_loop)
        .expect("window");

    apply_win11_obsidian_frame(&window);

    let ui_root=paths.local_root.clone();
    // Use software compositing in a dedicated WebView2 data directory:
    // 1) Prevents RTSS / MSI Afterburner (`RTSSHooks64.dll`) and other D3D11/DXGI
    //    overlays from crashing the WebView2 GPU process (`0xc0000005` -> blank
    //    black/white launcher window, especially when launching `vodka.exe`).
    // 2) Keeps launcher VRAM usage at 0 MiB so the game gets all GPU memory.
    let webview_dir = paths.local_root.join("webview-sw");
    let _ = fs::create_dir_all(&webview_dir);
    let mut web_context = wry::WebContext::new(Some(webview_dir));
    let webview = WebViewBuilder::with_web_context(&mut web_context)
        .with_additional_browser_args(
            "--disable-gpu --disable-gpu-compositing --disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection",
        )
        .with_background_color((16, 12, 32, 255))
        .with_custom_protocol("sandypascal".into(), move |_id, request| {
            let path = request.uri().path();
            let localized=language::asset(&ui_root,path);
            let (mime, body): (&str, &[u8]) = match path {
                "/" | "/index.html" => ("text/html; charset=utf-8", localized.as_bytes()),
                "/styles.css" => ("text/css; charset=utf-8", CSS_STYLES),
                "/app.js" => ("application/javascript; charset=utf-8", localized.as_bytes()),
                "/mark.png" => ("image/png", IMG_LOGO),
                "/backdrop.jpg" => ("image/png", IMG_BACKDROP),
                _ => ("text/plain; charset=utf-8", b"Not Found"),
            };
            Response::builder()
                .header("Cache-Control","no-store")
                .header(CONTENT_TYPE, mime)
                .body(body.to_vec().into())
                .unwrap()
        })
        .with_ipc_handler(move |msg| {
            let _ = proxy.send_event(UserEvent::Ipc(msg.into_body()));
        })
        .with_url("sandypascal://localhost/index.html")
        .build(&window)
        .expect("webview");

    let updates = event_loop.create_proxy();
    // WebView2 can paint the native window white before navigation. Reveal it once,
    // with a fallback if the web UI fails to initialize.
    let fallback=updates.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(2500));
        let _=fallback.send_event(UserEvent::Reveal);
    });
    let mut shown=false;
    let mut active = None;
    event_loop.run(move |event, _, control_flow| {
        let _keep_context = &web_context;
        *control_flow = ControlFlow::Wait;
        let reply = |id:u64,cmd:&str,result| {
            let response = match language::localized(&paths.local_root,cmd,result) {
                Ok(data) => json!({ "id": id, "ok": true, "data": data }),
                Err(err) => json!({ "id": id, "ok": false, "error": err }),
            };
            let _=webview.evaluate_script(&format!("window.__spResolve && window.__spResolve({response});"));
        };
        let reveal_now = |shown: &mut bool| {
            if !*shown {
                *shown = true;
                window.set_visible(true);
                let _ = webview.set_visible(true);
                let size = window.inner_size();
                if size.width > 0 && size.height > 0 {
                    let _ = webview.set_bounds(wry::Rect {
                        position: wry::dpi::PhysicalPosition::new(0, 0).into(),
                        size: wry::dpi::PhysicalSize::new(size.width, size.height).into(),
                    });
                }
                window.set_focus();
                let _ = webview.focus();
                // Wake WebView2's Chromium compositor after hidden->visible transition
                // and re-sync the CSS canvas scale to the revealed client rect.
                let _ = webview.evaluate_script(
                    "window.dispatchEvent(new Event('resize')); requestAnimationFrame(()=>{});"
                );
            }
        };
        match event {
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => {
                if active != Some("install_update") { *control_flow = ControlFlow::Exit; }
            }
            Event::UserEvent(UserEvent::Reveal) => {
                reveal_now(&mut shown);
            }
            Event::UserEvent(UserEvent::AsyncDone(id,cmd,result)) => {
                reply(id,cmd,result);
            }
            Event::UserEvent(UserEvent::UpdateDone(id,cmd,result)) => {
                active=None;
                if result.as_ref().is_ok_and(|v| v["restart"]==true) { *control_flow=ControlFlow::Exit; }
                reply(id,cmd,result);
            }
            Event::UserEvent(UserEvent::Ipc(raw)) => {
                if let Ok(req) = serde_json::from_str::<Value>(&raw) {
                    let id = req["id"].as_u64().unwrap_or(0);
                    let cmd = req["cmd"].as_str().unwrap_or("");
                    let payload = &req["payload"];
                    if cmd=="ui_ready" {
                        reveal_now(&mut shown);
                        reply(id,cmd,Ok(json!(true)));
                    } else if matches!(cmd,"platform"|"run_check") {
                        // Run sp-probe / vodka config off the UI thread so WM_PAINT
                        // and WebView2 navigation never freeze on startup.
                        let job: &'static str = if cmd == "platform" { "platform" } else { "run_check" };
                        let proxy = updates.clone();
                        let p = paths.clone();
                        match std::thread::Builder::new().spawn(move || {
                            let r = if job == "platform" {
                                portable::platform(&p)
                            } else {
                                let active_p = p.active(true);
                                run_check(&active_p)
                            };
                            let _ = proxy.send_event(UserEvent::AsyncDone(id, job, r));
                        }) {
                            Ok(_) => {}
                            Err(e) => reply(id, cmd, Err(e.to_string())),
                        }
                    } else if matches!(cmd,"check_update"|"install_update") {
                        if active.is_some() {
                            reply(id,cmd,Err("Дождитесь завершения обновления.".into()));
                            return;
                        }
                        let job=if cmd=="install_update" {"install_update"} else {"check_update"};
                        let approved=payload.clone();
                        let proxy=updates.clone();
                        let p=paths.clone();
                        match std::thread::Builder::new().spawn(move || {
                            let r=if job=="install_update" {updater::install_latest(&p,&approved)} else {updater::check_latest()};
                            let _=proxy.send_event(UserEvent::UpdateDone(id,job,r));
                        }) {
                            Ok(_)=>active=Some(job),
                            Err(e)=>reply(id,cmd,Err(e.to_string())),
                        }
                    } else if active==Some("install_update") && matches!(cmd,"launch_game"|"window_close"|"run_check"|"language") {
                        reply(id,cmd,Err("Дождитесь завершения обновления.".into()));
                    } else {
                        reply(id,cmd,handle_api(cmd,payload,&paths,&window,control_flow));
                    }
                }
            }
            _ => {}
        }
    });
}
