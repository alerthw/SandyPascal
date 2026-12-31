//! Cache drive choice. Copy into a fresh directory and switch only after verification.
//! Never move game data, saves, or the previous cache.
use super::*;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::os::windows::fs::MetadataExt;
use std::sync::atomic::{AtomicBool, Ordering};

static BUSY: AtomicBool = AtomicBool::new(false);
static PROGRESS: Mutex<String> = Mutex::new(String::new());
fn report(s: String) {
    *PROGRESS.lock().unwrap_or_else(|e| e.into_inner()) = s;
}
pub fn idle() -> Result<(), String> {
    if BUSY.load(Ordering::Acquire) {
        Err("Cache copy in progress / Идёт копирование кэша".into())
    } else {
        Ok(())
    }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetDriveTypeW(path: *const u16) -> u32;
    fn GetDiskFreeSpaceExW(
        path: *const u16,
        free: *mut u64,
        total: *mut u64,
        unused: *mut u64,
    ) -> i32;
}

fn space(d: char) -> Option<(u64, u64)> {
    if !d.is_ascii_uppercase() {
        return None;
    }
    let path = [d as u16, 58, 92, 0];
    let (mut free, mut total) = (0, 0);
    // SAFETY: NUL-terminated drive root and two writable u64s.
    unsafe {
        if GetDriveTypeW(path.as_ptr()) != 3
            || GetDiskFreeSpaceExW(path.as_ptr(), &mut free, &mut total, std::ptr::null_mut()) == 0
        {
            return None;
        }
    }
    Some((free, total))
}
fn config(local: &Path) -> PathBuf {
    local.join("cache-root.txt")
}
fn disk_path(d: char) -> PathBuf {
    PathBuf::from(format!("{d}:\\SandyPascalCache"))
}
fn parse_root(s: &str) -> Option<PathBuf> {
    let path = PathBuf::from(s.trim());
    let d = s.chars().next()?;
    if !d.is_ascii_uppercase() || path.parent()? != disk_path(d) {
        return None;
    }
    let n = path.file_name()?.to_str()?.strip_prefix("studio-")?;
    if n.is_empty() || !n.bytes().all(|v| v.is_ascii_digit()) {
        return None;
    }
    Some(path)
}
pub fn root(local: &Path) -> Option<PathBuf> {
    let s = fs::read_to_string(config(local)).ok()?;
    let p = parse_root(&s)?;
    if p.is_dir() && space(s.chars().next()?).is_some() {
        Some(p)
    } else {
        None
    }
}
pub fn validate(local: &Path) -> Result<(), String> {
    idle()?;
    validate_source(local)
}

pub fn status(p: &Paths, drives: bool) -> Result<Value, String> {
    let mut info = json!({"busy":BUSY.load(Ordering::Acquire),"message":PROGRESS.lock().unwrap_or_else(|e|e.into_inner()).clone()});
    if drives {
        let fixed: Vec<_> = ('A'..='Z')
            .filter_map(|d| space(d).map(|v| (d, v)))
            .collect();
        let probe = Command::new(p.game_root.join("sp-probe.exe"))
            .args(fixed.iter().map(|(d, _)| format!("{d}:\\")))
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .ok()
            .and_then(|o| serde_json::from_slice::<Value>(&o.stdout).ok())
            .unwrap_or_default();
        info["drives"] = json!(
            fixed
                .iter()
                .enumerate()
                .map(|(i, (d, (free, total)))| json!({
                    "id":d,"free":free,"total":total,"kind":probe["storage"][i]["type"]
                }))
                .collect::<Vec<_>>()
        );
        info["current"] =
            json!(fs::read_to_string(config(&p.local_root)).unwrap_or_else(|_| "auto".into()));
        info["path"] = json!(portable::cache(p, &portable::plan(p)?));
    }
    Ok(info)
}

fn regular(path: &Path) -> Result<fs::Metadata, String> {
    let m = fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if m.file_attributes() & 0x400 != 0 {
        return Err(format!("Reparse point: {}", path.display()));
    }
    Ok(m)
}
fn scan(
    path: &Path,
    relative: &Path,
    files: &mut Vec<(PathBuf, PathBuf, u64)>,
) -> Result<(), String> {
    let meta = regular(path)?;
    if meta.is_dir() {
        for item in fs::read_dir(path).map_err(|e| e.to_string())? {
            let item = item.map_err(|e| e.to_string())?;
            scan(&item.path(), &relative.join(item.file_name()), files)?;
        }
    } else if meta.is_file() {
        files.push((path.to_owned(), relative.to_owned(), meta.len()));
    }
    Ok(())
}
fn digest(p: &Path) -> Result<[u8; 32], String> {
    let mut h = Sha256::new();
    let mut f = File::open(p).map_err(|e| e.to_string())?;
    let mut buf = [0u8; 65536];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().into())
}
fn publish(local: &Path, choice: &str) -> Result<(), String> {
    let temp = local.join(format!("cache-root-{}.tmp", std::process::id()));
    let mut f = File::create_new(&temp).map_err(|e| e.to_string())?;
    f.write_all(choice.as_bytes())
        .and_then(|_| f.sync_all())
        .map_err(|e| e.to_string())?;
    drop(f);
    fs::rename(temp, config(local)).map_err(|e| e.to_string())
}
fn validate_source(local: &Path) -> Result<(), String> {
    if config(local).exists()
        && root(local).is_none()
        && fs::read_to_string(config(local)).unwrap_or_default().trim() != "auto"
    {
        return Err("Cache drive unavailable. Select Auto in Tools / Диск кэша недоступен. Выберите Авто в инструментах.".into());
    }
    Ok(())
}
fn migrate(p: Paths, d: char) -> Result<String, String> {
    validate_source(&p.local_root)?;
    let from = portable::cache(&p, &portable::plan(&p)?);
    let mut files = Vec::new();
    for name in [
        "pipelines",
        "shaders",
        "images",
        "dstorage",
        "meshemu-cache",
        "meshemu-dump",
    ] {
        let mut source = from.join(name);
        if let Some(kind) = name.strip_prefix("meshemu-") {
            let actual = p.vodka_dir.join("meshemu").join(kind);
            if actual.is_dir() {
                source = fs::canonicalize(actual).map_err(|e| e.to_string())?;
            }
        }
        if source.try_exists().map_err(|e| e.to_string())? {
            scan(&source, Path::new(name), &mut files)?;
        }
    }
    report(format!("{} files / файлов", files.len()));
    let bytes = files.iter().map(|v| v.2).sum::<u64>();
    if space(d).ok_or("Disk unavailable")?.0 < bytes + (1 << 30) {
        return Err(format!(
            "Недостаточно места / Need {:.1} GiB",
            bytes as f64 / 1073741824.0 + 1.0
        ));
    }
    let base = disk_path(d);
    fs::create_dir_all(&base).map_err(|e| e.to_string())?;
    regular(&base)?;
    let root = base.join(format!(
        "studio-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
    ));
    fs::create_dir(&root).map_err(|e| e.to_string())?;
    copy_checked(&root, &files, bytes)?;
    if !find_pids("vodka.exe").is_empty() || !find_pids("meshemu-conv.exe").is_empty() {
        return Err("Game or converter started during migration".into());
    }
    publish(&p.local_root, &root.to_string_lossy())?;
    Ok(format!(
        "✓ {}  ·  {:.1} GiB",
        files.len(),
        bytes as f64 / 1073741824.0
    ))
}
pub fn start(p: &Paths, selection: &str) -> Result<Value, String> {
    idle()?;
    if prepare_state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .running
        || !find_pids("vodka.exe").is_empty()
        || !find_pids("meshemu-conv.exe").is_empty()
    {
        return Err("Close game and converter / Закройте игру и конвертер".into());
    }
    if selection == "auto" {
        publish(&p.local_root, "auto")?;
        report("Auto".into());
        return status(p, true);
    }
    if root(&p.local_root)
        .is_some_and(|path| path.to_string_lossy().starts_with(selection) && selection.len() == 1)
    {
        report("Already selected / Диск уже выбран".into());
        return status(p, true);
    }
    let d = selection
        .chars()
        .next()
        .filter(|_| selection.len() == 1)
        .ok_or("Invalid drive")?;
    space(d).ok_or("Drive unavailable")?;
    let p = p.clone();
    if BUSY.swap(true, Ordering::AcqRel) {
        return Err("Busy".into());
    }
    report("Scanning / Подсчёт файлов…".into());
    std::thread::Builder::new()
        .name("sp-cache-copy".into())
        .spawn(move || {
            let result = migrate(p, d);
            report(result.unwrap_or_else(|e| format!("✗ {e}")));
            BUSY.store(false, Ordering::Release);
        })
        .map_err(|e| {
            BUSY.store(false, Ordering::Release);
            e.to_string()
        })?;
    Ok(json!({"busy":true}))
}
#[test]
fn reject_arbitrary_paths() {
    assert!(parse_root(r"D:\SandyPascalCache\studio-100").is_some());
    for s in [
        r"D:\",
        r"..\studio-1",
        r"D:\games\studio-1",
        r"D:\SandyPascalCache\studio-..\save",
        r"D:\SandyPascalCache\studio-2\..\studio-3",
    ] {
        assert!(parse_root(s).is_none());
    }
}

fn copy_checked(root: &Path, files: &[(PathBuf, PathBuf, u64)], bytes: u64) -> Result<(), String> {
    for (i, (src, rel, len)) in files.iter().enumerate() {
        if i % 128 == 0 {
            report(format!(
                "{}/{}  ·  {:.1} GiB",
                i,
                files.len(),
                bytes as f64 / 1073741824.0
            ));
        }
        let dst = root.join(rel);
        fs::create_dir_all(dst.parent().unwrap()).map_err(|e| e.to_string())?;
        if fs::copy(src, &dst).map_err(|e| format!("{}: {e}", rel.display()))? != *len
            || digest(src)? != digest(&dst)?
        {
            return Err(format!("Verification failed: {}", rel.display()));
        }
    }
    Ok(())
}

#[test]
fn copy_verify_switch_and_recover() {
    let home = std::env::temp_dir().join(format!("sp-drive-test-{}", std::process::id()));
    fs::create_dir(&home).unwrap();
    let src = home.join("исходный");
    let dst = home.join("новый");
    let dir = Path::new("shaders").join("ab");
    fs::create_dir_all(src.join(&dir)).unwrap();
    fs::create_dir(&dst).unwrap();
    let leaf = dir.join("sample.bin");
    fs::write(src.join(&leaf), b"first").unwrap();
    let mut files = vec![];
    scan(&src, Path::new(""), &mut files).unwrap();
    assert_eq!(files.len(), 1);
    copy_checked(&dst, &files, 5).unwrap();
    assert_eq!(fs::read(dst.join(&leaf)).unwrap(), b"first");
    assert_eq!(fs::read(src.join(&leaf)).unwrap(), b"first");
    publish(&home, "auto").unwrap();
    fs::write(src.join(&leaf), b"changed").unwrap();
    assert!(copy_checked(&home.join("failed"), &files, 5).is_err());
    assert_eq!(fs::read_to_string(config(&home)).unwrap(), "auto");
    publish(&home, "bad-path").unwrap();
    assert!(validate_source(&home).is_err());
    publish(&home, "auto").unwrap();
    assert!(validate_source(&home).is_ok());
    fs::remove_dir_all(home).unwrap();
}
