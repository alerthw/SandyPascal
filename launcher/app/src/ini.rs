use serde::Serialize;
use std::collections::HashMap;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Serialize)]
pub struct F10Option {
    pub label:String,
    pub key: String,
    pub section: String,
    pub value: String,
    pub values: Vec<String>,
    pub comment: String,
    pub env_var: Option<String>,
    pub live: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ControlEntry {
    pub key: String,
    pub value: String,
    pub group: String,
}


#[allow(dead_code)]
#[path="../../../runtime/crates/larp-game/src/settings.rs"]
mod settings;
#[path="../../../runtime/crates/larp-hle/src/settings/menu/values.rs"]
mod presets;
pub const DEFAULTS:&str=include_str!(concat!(env!("OUT_DIR"),"/f10.ini"));
pub fn parse_settings_ini(path:&Path)->Vec<F10Option>{
    let raw=fs::read_to_string(path).unwrap_or_default();
    let saved:HashMap<_,_>=raw.lines().filter_map(|line|{
        let (k,v)=line.split([';', '#']).next()?.split_once('=')?;
        Some((k.trim(),v.trim()))
    }).collect();
    let size=fs::read_to_string(path.with_file_name("resolution.txt")).unwrap_or_default();
    settings::SETTINGS.iter().filter(|s|!s.ini_only()).map(|s|{
        let values:Vec<String>=std::iter::once("default").chain(s.choices.iter().map(|c|c.text)).map(str::to_owned).collect();
        let selected=if s.at_launch(){size.trim()}else{saved.get(s.key).copied().unwrap_or("default")};
        F10Option{
            label:s.label.into(),key:s.key.into(),
            section:match s.page{settings::Page::Picture=>"picture",settings::Page::Untested=>"untested"}.into(),
            value:if values.iter().any(|v|v==selected){selected.into()}else{"default".into()},
            values,comment:s.about.into(),env_var:s.env.map(str::to_owned),
            live:!matches!(s.when,settings::When::Start(_))
        }
    }).collect()
}
pub fn save_settings(path:&Path,mut map:HashMap<String,String>)->Result<(),String>{
    let rows=parse_settings_ini(path);
    for (k,v) in &map {
        if !rows.iter().any(|r| &r.key==k && r.values.contains(v)){return Err(format!("Недопустимое значение {k}"))}
    }
    let mut profile = None;
    if let Some(id) = map.get("graphics_preset").cloned() {
        let snapshot = path.with_file_name("settings-custom.ini");
        let custom = parse_settings_ini(&snapshot);
        let preset = presets::GraphicsPreset::from_id(&id).unwrap_or_default();
        for r in &rows {
            if !presets::is_preset_key(&r.key) { continue; }
            let value = if preset == presets::GraphicsPreset::Custom {
                custom.iter().find(|v|v.key==r.key).map(|v|v.value.as_str()).unwrap_or("default")
            } else { presets::preset_value(preset,&r.key) };
            if r.values.iter().any(|v|v==value) {
                map.entry(r.key.clone()).or_insert_with(||value.into());
            }
        }
        profile = Some(id);
    } else if map.keys().any(|k|presets::is_preset_key(k)) {
        map.insert("graphics_preset".into(),"custom".into());
        profile=Some("custom".to_owned());
    }
    if let Some(size)=map.remove("resolution"){
        fs::write(path.with_file_name("resolution.txt"),size).map_err(|e|e.to_string())?;
    }
    if !map.is_empty(){update_ini_keys(path,&map)?;}
    if let Some(id) = profile {
        if id=="custom" {
            let mut snapshot = String::new();
            for r in parse_settings_ini(path).into_iter().filter(|r|presets::is_preset_key(&r.key)) {
                snapshot.push_str(&format!("{} = {}\n",r.key,r.value));
            }
            fs::write(path.with_file_name("settings-custom.ini"),snapshot).map_err(|e|e.to_string())?;
        }
        fs::write(path.with_file_name("settings-preset.txt"),id).map_err(|e|e.to_string())?;
    }
    Ok(())
}
/// Losslessly updates one or more `key = value` entries inside `settings.ini`,
/// preserving every comment, section header, blank line, and CRLF/LF ending.
pub fn update_ini_keys(path: &Path, updates: &HashMap<String, String>) -> Result<(), String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("Не удалось прочитать {}: {e}", path.display()))?;
    let line_ending = if raw.contains("\r\n") { "\r\n" } else { "\n" };
    let mut applied = HashMap::<String, bool>::new();
    let mut lines: Vec<String> = Vec::new();

    for line in raw.lines() {
        let t = line.trim();
        if !t.is_empty() && !t.starts_with(';') && !t.starts_with('#') && !t.starts_with('[')
            && let Some((k, _)) = t.split_once('=')
        {
            let key = k.trim();
            if let Some(new_val) = updates.get(key) {
                lines.push(format!("{key} = {new_val}"));
                applied.insert(key.to_owned(), true);
                continue;
            }
        }
        lines.push(line.to_owned());
    }
    for (k, v) in updates {
        if !applied.contains_key(k) {
            lines.push(format!("{k} = {v}"));
        }
    }
    let mut out = lines.join(line_ending);
    out.push_str(line_ending);
    let tmp=path.with_extension(format!("ini.{}.new",std::process::id()));
    fs::write(&tmp,out).map_err(|e|e.to_string())?;
    if fs::read_to_string(path).map_err(|e|e.to_string())? != raw {
        return Err("Settings changed during save".into());
    }
    fs::rename(tmp,path).map_err(|e| format!("Не удалось сохранить {}: {e}", path.display()))
}

pub fn parse_bindings_ini(path: &Path) -> Vec<ControlEntry> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') || t.starts_with(';') {
            continue;
        }
        if let Some((k, v)) = t.split_once('=') {
            let key = k.trim().to_owned();
            let value = v.trim().to_owned();
            let group = match key.as_str() {
                "Enabled" | "Sensitivity" | "NativeAim" | "AimSensitivity" | "InvertY"
                | "MenuMouse" | "Prompts" | "AutoPadLayout" | "LmbMelee" | "KeyboardDriving"
                | "VehicleAutoCenter" | "NativeActions" | "WheelWeaponSwitch" | "SprintMode" => {
                    "general"
                }
                "Headlights" | "Horn" | "VehicleRadio" | "CameraNext" | "Handbrake" | "VehicleAim"
                | "AircraftYawLeft" | "AircraftYawRight" | "AircraftPitchForward"
                | "AircraftPitchBack" | "AircraftRollLeft" | "AircraftRollRight"
                | "AircraftGear" => "vehicle",
                "MoveUp" | "MoveDown" | "MoveLeft" | "MoveRight" | "Sprint" | "Dive"
                | "QuickThrow" | "SwitchShoulder" | "Focus" | "RightStickMouse"
                | "LeftStickMouse" => "onfoot",
                _ => "gamepad",
            }
            .to_owned();
            out.push(ControlEntry { key, value, group });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lossless_ini_update_preserves_comments_and_other_keys() {
        let tmp = std::env::temp_dir().join(format!("sp-ini-test-{}.ini", std::process::id()));
        let sample = "; comment line\r\n[picture]\r\n; Values: default, off, on.\r\nhdr = default\r\nupscaler = fsr\r\n";
        fs::write(&tmp, sample).unwrap();
        let mut map = HashMap::new();
        map.insert("upscaler".to_owned(), "dlss".to_owned());
        update_ini_keys(&tmp, &map).unwrap();
        let after = fs::read_to_string(&tmp).unwrap();
        let _ = fs::remove_file(&tmp);
        assert!(after.contains("; comment line"));
        assert!(after.contains("hdr = default"));
        assert!(after.contains("upscaler = dlss"));
    }
}

#[test]
fn first_run_f10(){
    let rows=parse_settings_ini(Path::new("missing-first-run.ini"));
    assert!(rows.len()>90);
    assert!(rows.iter().any(|r|r.key=="resolution"&&r.values.iter().any(|v|v=="1920x1080")));
    println!("F10 count {}",rows.len());
}

#[test]
fn roundtrip(){
 let d=std::env::temp_dir().join(format!("sp-f10-test-{}",std::process::id()));
 fs::create_dir(&d).unwrap();
 let p=d.join("settings.ini");
 fs::write(&p,DEFAULTS).unwrap();
 save_settings(&p,HashMap::from([("resolution".into(),"1920x1080".into()),("upscaler".into(),"fsr".into())])).unwrap();
 assert!(!fs::read_to_string(&p).unwrap().contains("resolution = 1920x1080"));
 let opts=parse_settings_ini(&p);
 assert!(opts.iter().any(|r|r.key=="resolution" && r.value=="1920x1080"));
 assert!(opts.iter().any(|r|r.key=="upscaler" && r.value=="fsr"));
 assert!(save_settings(&p,HashMap::from([("resolution".into(),"bad".into())])).is_err());
 fs::remove_file(p).unwrap();fs::remove_file(d.join("resolution.txt")).unwrap();fs::remove_dir(d).unwrap();
}

#[test]
fn profile_roundtrip_with_live_preset_table() {
    let tmp=std::env::temp_dir().join(format!("sp-preset-test-{}",std::process::id()));
    fs::create_dir_all(&tmp).unwrap();
    let ini=tmp.join("settings.ini");
    fs::write(&ini,"; original\n").unwrap();
    let set=|key:&str,value:&str|save_settings(&ini,HashMap::from([(key.to_string(),value.to_string())])).unwrap();
    let get=|key:&str|parse_settings_ini(&ini).into_iter().find(|r|r.key==key).unwrap().value;
    set("draw_scale","30%");
    set("graphics_preset","sandypascal_boost");
    assert_eq!(get("draw_scale"),"20%");
    assert_eq!(get("shadow_rendering"),"close");
    set("graphics_preset","custom");
    assert_eq!(get("draw_scale"),"30%");
    for file in ["settings.ini","settings-preset.txt","settings-custom.ini"] {fs::remove_file(tmp.join(file)).unwrap();}
    fs::remove_dir(tmp).unwrap();
}

#[test]
fn every_studio_preset_matches_the_live_f10_choices() {
    let rows = parse_settings_ini(Path::new("missing-default-settings.ini"));
    let mut checked = 0;
    let mut invalid = Vec::new();
    for id in &rows.iter().find(|r|r.key=="graphics_preset").unwrap().values {
        let Some(profile) = presets::GraphicsPreset::from_id(id) else {continue};
        checked += 1;
        for &key in presets::PRESET_KEYS {
            let text=presets::preset_value(profile,key);
            if !rows.iter().any(|r|r.key==key && r.values.iter().any(|v| v==text)) {
                invalid.push((id,key,text));
            }
        }
    }
    assert_eq!(checked,10);
    assert!(invalid.is_empty(),"{invalid:?}");
}
