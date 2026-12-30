//! Pick the profile holding the latest complete SARC save. Snapshot before the first launch.
#[allow(dead_code)]
#[path = "../../../runtime/crates/larp-hle/src/modules/xgamesave/layout.rs"]
mod layout;

fn held_retry<T>(_op: &str, mut f: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    f()
}
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant, UNIX_EPOCH},
};

fn folders(root: &Path) -> Vec<PathBuf> {
    let Ok(list) = fs::read_dir(root) else {
        return vec![];
    };
    list.flatten()
        .filter(|d| d.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink()))
        .map(|d| d.path())
        .take(256)
        .collect()
}
fn title(header: &[u8], size: u64) -> Option<String> {
    if header.len() != 296
        || header[..4] != 6u32.to_le_bytes()
        || u32::from_le_bytes(header[4..8].try_into().ok()?) as u64 != size
        || size == 0
    {
        return None;
    }
    let units: Vec<u16> = header[36..]
        .chunks_exact(2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .take_while(|&u| u != 0)
        .collect();
    let text = String::from_utf16(&units).ok()?;
    let text = text.trim();
    (!text.is_empty() && !text.chars().any(char::is_control)).then(|| text.to_owned())
}
fn slot(dir: PathBuf) -> Option<(Duration, String)> {
    let name = dir.file_name()?.to_str()?.split('~').next()?;
    if name.len() != 8
        || !name.starts_with("SARC")
        || !name[4..].bytes().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let mut revisions: Vec<_> = folders(&dir)
        .into_iter()
        .filter_map(|v| Some((layout::version_number(v.file_name()?.to_str()?)?, v)))
        .collect();
    revisions.sort_unstable_by_key(|(n, _)| std::cmp::Reverse(*n));
    for (_, v) in revisions {
        let Ok(Some(m)) = layout::complete_manifest(&v) else {
            continue;
        };
        if m.name != name || m.blob_sizes.len() != 2 || m.blob_sizes[1] != 296 {
            continue;
        }
        let path = v.join("1");
        let Ok(header)=fs::read(&path) else {continue};
        let Some(text)=title(&header,m.blob_sizes[0]) else {continue};
        let date = fs::metadata(path)
            .ok()?
            .modified()
            .ok()?
            .duration_since(UNIX_EPOCH)
            .ok()?;
        // SARC v6 carries Unix seconds in the header. Copying or unpacking a
        // save can touch the file without changing its in-game creation time.
        let recorded=u64::from_le_bytes(header[16..24].try_into().ok()?);
        let timestamp=if (946684800..=4102444799).contains(&recorded) {
            Duration::from_secs(recorded)
        } else {date};
        return Some((timestamp,text));
    }
    None
}
fn latest(root: &Path) -> Option<(Duration, String)> {
    folders(&root.join("data/7952987A/saves"))
        .into_iter()
        .flat_map(|u| folders(&u))
        .flat_map(|g| folders(&g))
        .filter_map(slot)
        .max_by_key(|(stamp, _)| *stamp)
}
fn preview(root: &Path) -> Value {
    let gui = latest(root);
    let cmd = root
        .parent()
        .and_then(|p| latest(&p.join("Vodka-SandyPascal")));
    // Prefer GUI on a genuine tie.
    let use_cmd = cmd.as_ref().map(|s| s.0) > gui.as_ref().map(|s| s.0);
    let selected = if use_cmd { cmd } else { gui };
    selected
        .map(|(at, title)| json!({"title":title,"cmd":use_cmd,"date":at.as_secs()}))
        .unwrap_or_default()
}
pub fn data(root: &Path, save: &Value) -> PathBuf {
    if save["cmd"] == true {
        root.with_file_name("Vodka-SandyPascal").join("data")
    } else {
        root.join("data")
    }
}
pub fn read(root: &Path) -> Value {
    lookup(root, false)
}
pub fn refresh(root: &Path) -> Value {
    lookup(root, true)
}
fn lookup(root: &Path, force: bool) -> Value {
    static CACHE: Mutex<Option<(Instant, PathBuf, Value)>> = Mutex::new(None);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, dir, v)) = &*cache {
        if !force && dir == root && at.elapsed() < Duration::from_secs(3) {
            return v.clone();
        }
    }
    let v = preview(root);
    *cache = Some((Instant::now(), root.to_owned(), v.clone()));
    v
}
fn duplicate(from: &Path, to: &Path, depth: usize) -> std::io::Result<()> {
    use std::{io, os::windows::fs::MetadataExt};
    let meta = fs::symlink_metadata(from)?;
    if meta.file_attributes() & 0x400 != 0 || depth > 16 {
        return Err(io::Error::other(format!(
            "Unexpected link or depth: {}",
            from.display()
        )));
    }
    if meta.is_dir() {
        fs::create_dir(to)?;
        for e in fs::read_dir(from)? {
            let e = e?;
            duplicate(&e.path(), &to.join(e.file_name()), depth + 1)?;
        }
    } else if meta.is_file() {
        use std::io::Read;
        let mut input = fs::File::open(from)?;
        let mut out = fs::File::create_new(to)?;
        if io::copy(&mut input, &mut out)? != meta.len() {
            return Err(io::Error::other("Incomplete backup"));
        }
        out.set_modified(meta.modified()?)?;
        out.sync_all()?;
        drop(out);
        let mut input = fs::File::open(from)?;
        let mut copy = fs::File::open(to)?;
        let (mut a, mut b) = ([0; 8192], [0; 8192]);
        loop {
            let n = input.read(&mut a)?;
            if n == 0 {
                break;
            }
            copy.read_exact(&mut b[..n])?;
            if a[..n] != b[..n] {
                return Err(io::Error::other("Save changed during backup"));
            }
        }
        if copy.read(&mut b)? != 0 {
            return Err(io::Error::other("Save changed during backup"));
        }
    }
    Ok(())
}
pub fn backup(local: &Path, data_dir: &Path) -> std::io::Result<()> {
    let source = data_dir.join("7952987A/saves");
    if !source.try_exists()? {
        return Ok(());
    }
    let folder = local.join("backups");
    let tag = if data_dir == local.join("data") {
        "before-studio-gui"
    } else {
        "before-studio-cmd"
    };
    let dest = folder.join(tag);
    if dest.join("complete.txt").is_file() {
        return Ok(());
    }
    if fs::read_dir(&source)?.next().is_none() {
        return Ok(());
    }
    fs::create_dir_all(&folder)?;
    let stage = folder.join(format!(
        "{}-{}-{}",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    fs::create_dir(&stage)?;
    duplicate(&source, &stage.join("saves"), 0)?;
    fs::write(
        stage.join("complete.txt"),
        source.to_string_lossy().as_bytes(),
    )?;
    fs::rename(stage, dest)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn saves_are_profile_specific() {
        let tmp = std::env::temp_dir().join(format!(
            "sp-save-preview-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let gui = tmp.join("SandyPascalEdition");
        let cmd = tmp.join("Vodka-SandyPascal");
        let fixture = |base: &Path, text: &str| {
            let root =
                layout::container_dir(&base.join("data/7952987A/saves/user/title"), "SARC0001")
                    .join("v2");
            fs::create_dir_all(&root).unwrap();
            let mut h = [0u8; 296];
            h[0] = 6;
            h[4] = 1;
            for (i, c) in text.encode_utf16().enumerate() {
                h[36 + i * 2..38 + i * 2].copy_from_slice(&c.to_le_bytes())
            }
            fs::write(
                root.join("manifest"),
                layout::manifest("SARC0001", "", &["data", "header"]),
            )
            .unwrap();
            fs::write(root.join("blobs"), 2u32.to_le_bytes()).unwrap();
            fs::write(root.join("0"), [1]).unwrap();
            fs::write(root.join("1"), h).unwrap();
        };
        assert!(preview(&gui).is_null());
        fixture(&cmd, "Миссия");
        assert_eq!(preview(&gui)["title"], "Миссия");
        assert_eq!(preview(&gui)["cmd"], true);
        fixture(&gui, "Launch");
        assert_eq!(preview(&gui)["title"], "Launch");
        assert_eq!(preview(&gui)["cmd"], false);
        let blob = |base: &Path| {
            layout::container_dir(&base.join("data/7952987A/saves/user/title"), "SARC0001")
                .join("v2/1")
        };
        let set_time = |base: &Path, secs| {
            fs::OpenOptions::new()
                .write(true)
                .open(blob(base))
                .unwrap()
                .set_modified(UNIX_EPOCH + Duration::from_secs(secs))
                .unwrap()
        };
        set_time(&gui, 100);
        set_time(&cmd, 101);
        assert_eq!(data(&gui, &refresh(&gui)), cmd.join("data"));
        backup(&gui, &cmd.join("data")).unwrap();
        let original = fs::read(blob(&cmd)).unwrap();
        let saved = gui.join("backups/before-studio-cmd/saves").join(
            blob(&cmd)
                .strip_prefix(cmd.join("data/7952987A/saves"))
                .unwrap(),
        );
        assert_eq!(fs::read(&saved).unwrap(), original);
        set_time(&gui, 101);
        assert_eq!(data(&gui, &refresh(&gui)), gui.join("data"));
        set_time(&gui, 102);
        assert_eq!(preview(&gui)["title"], "Launch");
        fs::write(blob(&gui), [1]).unwrap();
        assert_eq!(preview(&gui)["title"], "Миссия");
        fs::write(blob(&cmd), [0]).unwrap();
        backup(&gui, &cmd.join("data")).unwrap();
        assert_eq!(fs::read(saved).unwrap(), original);
        fixture(&gui,"Old copy");
        fixture(&cmd,"New save");
        for (path,recorded,touched) in [(&gui,1700000000u64,1800000000),(&cmd,1750000000,1750000000)]{
            let mut bytes=fs::read(blob(path)).unwrap();
            bytes[16..24].copy_from_slice(&recorded.to_le_bytes());
            fs::write(blob(path),bytes).unwrap();
            set_time(path,touched);
        }
        assert_eq!(preview(&gui)["title"],"New save");
        assert_eq!(preview(&gui)["date"],1750000000);
        assert!(title(&[0; 296], 12).is_none());
        assert!(title(&[6; 40], 12).is_none());
        fs::remove_dir_all(tmp).unwrap();
    }
}
