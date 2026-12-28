use std::{
    fs,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Mutex,
};
pub const EXE: &str = "game_scarlett_master.exe";
const ARCHIVES: &[&str] = &[
    "anim",
    "appdata0",
    "audio",
    "common",
    "data",
    "levels",
    "movies",
    "navmeshes",
    "packs",
    "script",
    "shaders",
    "textures",
];
#[derive(Default)]
struct Search {
    initialized: bool,
    selected: Option<PathBuf>,
    epoch: u64,
    running: bool,
    found: Vec<PathBuf>,
}
static SEARCH: Mutex<Search> = Mutex::new(Search {
    initialized: false,
    selected: None,
    epoch: 0,
    running: false,
    found: Vec::new(),
});
pub fn input(s: &str) -> PathBuf {
    let p = PathBuf::from(s.trim().trim_matches('"'));
    if p.file_name().is_some_and(|f| f.eq_ignore_ascii_case(EXE)) {
        p.parent().unwrap_or(&p).to_owned()
    } else {
        p
    }
}
pub fn validate(dir: &Path) -> Result<(), String> {
    let mut bad = Vec::new();
    for name in std::iter::once(EXE.to_owned()).chain(ARCHIVES.iter().map(|s| format!("{s}.rpf"))) {
        let f = dir.join(&name);
        if !fs::File::open(&f)
            .and_then(|h| h.metadata())
            .is_ok_and(|m| m.is_file() && m.len() > 0)
        {
            bad.push(match fs::read_link(&f) {
                Ok(target) => format!("{name} → {}", target.display()),
                Err(_) => name,
            });
        }
    }
    let pack = dir.join("pack");
    if !fs::read_dir(&pack)
        .is_ok_and(|mut entries| entries.any(|e| e.is_ok_and(|e| e.path().exists())))
    {
        bad.push(match fs::read_link(&pack) {
            Ok(target) => format!("pack → {}", target.display()),
            Err(_) => "pack".into(),
        });
    }
    if bad.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "В {} отсутствуют, пусты или недоступны файлы игры. Проверьте диски и ссылки.\n{}",
            dir.display(),
            bad.join("\n")
        ))
    }
}
fn valid(path: &Path) -> bool {
    path.is_absolute() && path.join(EXE).is_file() && validate(path).is_ok()
}

fn unique(paths: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut keys = std::collections::HashSet::new();
    paths
        .into_iter()
        .filter(|p| {
            let canonical = fs::canonicalize(p).unwrap_or_else(|_| p.clone());
            keys.insert(canonical.to_string_lossy().to_lowercase())
        })
        .collect()
}

// A previously selected path wins. Only consider the closest bundle with a complete game.
fn nearby(root: &Path, manual: &str) -> Vec<PathBuf> {
    let pinned = input(manual);
    if valid(&pinned) {
        return vec![pinned];
    }
    for parent in root.ancestors().take(3).chain(
        std::env::var_os("SP_BUNDLE_DIR")
            .as_deref()
            .map(Path::new)
            .into_iter()
            .flat_map(|p| p.ancestors().take(3)),
    ) {
        let hits = unique(
            [parent.join("Game"), parent.to_owned()]
                .into_iter()
                .filter(|p| valid(p)),
        );
        if !hits.is_empty() {
            return hits;
        }
    }
    vec![]
}
fn single(found: &[PathBuf]) -> Option<PathBuf> {
    if let [dir] = found {
        Some(dir.clone())
    } else {
        None
    }
}
pub fn resolve(root: &Path, manual: &str) -> PathBuf {
    let state = SEARCH.lock().unwrap();
    if state.initialized {
        return state.selected.clone().unwrap_or_else(|| root.join("Game"));
    }
    drop(state);
    single(&nearby(root, manual)).unwrap_or_else(|| root.join("Game"))
}
pub fn attached() -> bool {
    let path = SEARCH.lock().unwrap().selected.clone();
    path.is_some_and(|p| p.join(EXE).is_file())
}
pub fn select(path: PathBuf) {
    let mut state = SEARCH.lock().unwrap();
    state.epoch += 1;
    state.initialized = true;
    state.running = false;
    state.selected = Some(path.clone());
    state.found = vec![path];
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetLogicalDrives() -> u32;
    fn GetDriveTypeW(root: *const u16) -> u32;
}
fn disks() -> Vec<PathBuf> {
    let mask = unsafe { GetLogicalDrives() };
    (0..26)
        .filter_map(|i| {
            if mask & (1 << i) == 0 {
                return None;
            }
            let path = format!("{}:\\", (b'A' + i) as char);
            let w: Vec<u16> = path.encode_utf16().chain([0]).collect();
            (unsafe { GetDriveTypeW(w.as_ptr()) } == 3).then(|| PathBuf::from(path))
        })
        .collect()
}
fn scan(roots: Vec<PathBuf>, mut report: impl FnMut(PathBuf), active: impl Fn() -> bool) {
    let mut queue = std::collections::VecDeque::from(roots);
    let mut count = 0;
    while let Some(dir) = queue.pop_front() {
        count += 1;
        if count % 64 == 0 {
            if !active() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(8))
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut dirs = Vec::new();
        let mut candidate = false;
        for e in entries.flatten() {
            let name = e.file_name();
            if name.eq_ignore_ascii_case(EXE) {
                candidate = true;
                continue;
            }
            let Ok(m) = e.metadata() else { continue };
            if !m.is_dir() {
                continue;
            }
            let key = name.to_string_lossy().to_ascii_lowercase();
            if matches!(
                key.as_str(),
                "windows"
                    | "appdata"
                    | "$recycle.bin"
                    | "system volume information"
                    | ".git"
                    | "node_modules"
                    | "winsxs"
                    | "windowsapps"
            ) {
                continue;
            }
            if m.file_attributes() & 0x400 != 0 {
                if key == "game" && e.path().join(EXE).is_file() && validate(&e.path()).is_ok() {
                    report(e.path())
                }
                continue;
            }
            dirs.push(e.path());
        }
        if candidate && validate(&dir).is_ok() {
            report(dir);
            continue;
        }
        for p in dirs {
            let key = p
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase();
            if key == "game"
                || key.contains("gta")
                || key.contains("grand theft")
                || key.contains("sandypascal")
            {
                queue.push_front(p)
            } else {
                queue.push_back(p)
            }
        }
    }
}
// Inspect likely library directories before the recursive fallback. Never follow
// arbitrary junctions. A Game link is checked as a leaf, as in the original scanner.
fn libraries(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut hits = vec![];
    for disk in roots {
        for sub in [
            "Games",
            "Игры",
            "SteamLibrary/steamapps/common",
            "XboxGames",
            "Program Files (x86)/Steam/steamapps/common",
            "Program Files/Epic Games",
            "",
        ] {
            let base = disk.join(sub);
            if valid(&base) {
                hits.push(base.clone());
            }
            if valid(&base.join("Game")) {
                hits.push(base.join("Game"))
            }
            let Ok(entries) = fs::read_dir(&base) else {
                continue;
            };
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().to_lowercase();
                if !["gta", "grand theft", "sandypascal", "vodka", "recomp"]
                    .iter()
                    .any(|s| name.contains(s))
                {
                    continue;
                }
                if !e
                    .metadata()
                    .is_ok_and(|m| m.is_dir() && m.file_attributes() & 0x400 == 0)
                {
                    continue;
                }
                for p in [e.path(), e.path().join("Game"), e.path().join("Content")] {
                    if valid(&p) {
                        hits.push(p)
                    }
                }
            }
        }
    }
    unique(hits)
}

pub fn start(root: &Path, manual: &str, cache: PathBuf, deep: bool) {
    let epoch = {
        let mut state = SEARCH.lock().unwrap();
        if state.running {
            return;
        }
        state.epoch += 1;
        state.initialized = true;
        state.running = true;
        state.found.clear();
        state.epoch
    };
    let root = root.to_owned();
    let manual = manual.to_owned();
    std::thread::spawn(move || {
        let mut hits = nearby(&root, &manual);
        if hits.is_empty() && !deep {
            if let Ok(text) = fs::read_to_string(&cache) {
                let cached = input(&text);
                if valid(&cached) {
                    hits.push(cached)
                }
            }
        }
        let fast = !hits.is_empty();
        if deep || hits.is_empty() {
            let drives = disks();
            hits.extend(libraries(&drives));
            hits = unique(hits);
            if deep || hits.is_empty() {
                {
                    let mut state = SEARCH.lock().unwrap();
                    if state.epoch != epoch {
                        return;
                    }
                    state.found = hits.clone();
                }
                scan(
                    drives,
                    |dir| {
                        hits.push(dir);
                        hits = unique(std::mem::take(&mut hits));
                        let mut state = SEARCH.lock().unwrap();
                        if state.epoch == epoch {
                            state.found = hits.clone()
                        }
                    },
                    || SEARCH.lock().unwrap().epoch == epoch,
                );
            }
        }
        let mut state = SEARCH.lock().unwrap();
        if state.epoch != epoch {
            return;
        }
        if state.selected.as_ref().is_none_or(|p| !hits.contains(p)) {
            state.selected = single(&hits);
        }
        if !fast && let Some(dir) = &state.selected {
            let _ = fs::write(cache, dir.to_string_lossy().as_bytes());
        }
        state.running = false;
        state.found = hits;
    });
}
pub fn status() -> serde_json::Value {
    let state = SEARCH.lock().unwrap();
    serde_json::json!({"running":state.running,"found":state.found})
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_installation() {
        if let Some(root) = std::env::var_os("SP_TEST_GAME_ROOT") {
            let root = PathBuf::from(root);
            let dir = resolve(&root, "");
            assert_eq!(dir, root.ancestors().nth(2).unwrap().join("Game"));
            validate(&dir).unwrap();
        }
    }
    #[test]
    fn layouts() {
        let tmp = std::env::temp_dir().join(format!(
            "sp-layout-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&tmp).unwrap();
        let d = tmp.join("Игры/Новая папка/Title");
        fs::create_dir_all(d.join("pack")).unwrap();
        fs::write(d.join("pack/test"), [1]).unwrap();
        fs::write(d.join(EXE), [1]).unwrap();
        for name in ARCHIVES {
            fs::write(d.join(format!("{name}.rpf")), [1]).unwrap()
        }
        assert_eq!(input(&format!("\"{}\"", d.join(EXE).display())), d);
        assert_eq!(resolve(&tmp, d.to_str().unwrap()), d);
        fs::write(tmp.join(EXE), [1]).unwrap();
        let mut hits = vec![];
        scan(vec![tmp.clone()], |p| hits.push(p), || true);
        assert_eq!(hits, vec![d.clone()]);
        assert_eq!(nearby(&d, tmp.to_str().unwrap()), vec![d.clone()]);
        assert!(single(&[tmp.clone(), d.clone()]).is_none());
        assert_eq!(unique([d.clone(), d.clone()]), vec![d.clone()]);
        let home = tmp.join("Games/GTA VI/Game");
        fs::create_dir_all(home.parent().unwrap()).unwrap();
        fs::rename(&d, &home).unwrap();
        assert_eq!(libraries(&[tmp.clone()]), vec![home.clone()]);
        assert_eq!(
            nearby(&home.parent().unwrap().join("Launcher"), ""),
            vec![home.clone()]
        );
        fs::rename(&home, &d).unwrap();
        fs::write(d.join("levels.rpf"), []).unwrap();
        assert!(validate(&d).unwrap_err().contains("levels.rpf"));
        let b = tmp.join("Другая копия");
        fs::create_dir_all(&b).unwrap();
        fs::write(b.join(EXE), [1]).unwrap();
        let mut remaining = vec![];
        scan(vec![tmp.clone()], |p| remaining.push(p), || true);
        assert!(remaining.is_empty());
        fs::remove_dir_all(tmp).unwrap();
    }
}
