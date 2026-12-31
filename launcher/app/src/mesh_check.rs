//! Validate converter output, including shared mesh conversions and negative corner markers.
use std::{collections::HashSet, fs, io, path::Path};

fn coverage(dump: &Path, cache: &Path, corner: bool) -> io::Result<(usize, usize, usize)> {
    let mut outputs = HashSet::new();
    for entry in fs::read_dir(cache)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".cv11.no")
            || ((name.ends_with("12.dxil")
                || name.ends_with(".meta12")
                || name.ends_with(".meta11")
                || name.ends_with(".cv11.dxil"))
                && entry.metadata()?.len() > 0)
        {
            outputs.insert(name);
        }
    }
    let mut exact = HashSet::new();
    let mut shared = HashSet::new();
    for pair in outputs.iter().filter_map(|s| s.strip_suffix(".vs12.dxil")) {
        if !outputs.contains(&format!("{pair}.cs12.dxil"))
            || !outputs.contains(&format!("{pair}.meta12"))
        {
            continue;
        }
        if corner
            && !outputs.contains(&format!("{pair}.cv11.no"))
            && !(outputs.contains(&format!("{pair}.meta11"))
                && outputs.contains(&format!("{pair}.cv11.dxil")))
        {
            continue;
        }
        let meta = fs::read_to_string(cache.join(format!("{pair}.meta12")))?;
        let Some(own) = meta.split_whitespace().nth(2) else {
            continue;
        };
        exact.insert(pair);
        if own == "0" {
            shared.insert(pair.split('_').next().unwrap_or(""));
        }
    }
    let (mut total, mut reused, mut missing) = (0, 0, 0);
    for entry in fs::read_dir(dump)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(pair) = name.to_str().and_then(|s| s.strip_suffix(".pair")) else {
            continue;
        };
        total += 1;
        if exact.contains(pair) {
            continue;
        }
        if entry.metadata()?.len() == 0
            && !outputs.contains(&format!("{pair}.vs12.dxil"))
            && shared.contains(pair.split('_').next().unwrap_or(""))
        {
            reused += 1;
        } else {
            missing += 1;
        }
    }
    Ok((total, reused, missing))
}

pub fn verify(dump: &Path, cache: &Path) -> Result<String, String> {
    let corner = cache
        .parent()
        .is_some_and(|dir| dir.join("corner.txt").exists())
        || std::env::var("MESHEMU_CORNER").is_ok_and(|s| !s.is_empty() && s != "0");
    let (total, reused, missing) =
        coverage(dump, cache, corner).map_err(|e| format!("meshemu: {e}"))?;
    let msg = format!(
        "meshemu: {} / {total} recorded pairs ready, shared={reused}, missing={missing}, corner={corner}",
        total - missing
    );
    if missing > 0 { Err(msg) } else { Ok(msg) }
}

#[test]
fn shared_or_explicit_and_no_partial_outputs() {
    let tmp = std::env::temp_dir().join(format!("sp-mesh-check-{}", std::process::id()));
    fs::create_dir(&tmp).unwrap();
    for suffix in ["vs12.dxil", "cs12.dxil", "meta12", "meta11"] {
        fs::write(tmp.join(format!("a_b.{suffix}")), "1 1 0").unwrap();
    }
    for (name, text) in [("a_b", ""), ("a_c", ""), ("a_d", "own")] {
        fs::write(tmp.join(format!("{name}.pair")), text).unwrap();
    }
    assert_eq!(coverage(&tmp, &tmp, true).unwrap(), (3, 0, 3));
    assert_eq!(coverage(&tmp, &tmp, false).unwrap(), (3, 1, 1));
    fs::write(tmp.join("a_b.cv11.no"), "").unwrap();
    assert_eq!(coverage(&tmp, &tmp, true).unwrap(), (3, 1, 1));
    fs::write(tmp.join("a_b.cs12.dxil"), "").unwrap();
    assert_eq!(coverage(&tmp, &tmp, true).unwrap(), (3, 0, 3));
    fs::remove_dir_all(tmp).unwrap();
}
