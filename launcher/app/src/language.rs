use super::{HTML_INDEX, JS_APP, Paths};
use serde_json::{Value, json};
use std::{fs, path::Path, sync::OnceLock};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetUserDefaultUILanguage() -> u16;
}

fn mode(root: &Path) -> String {
    fs::read_to_string(root.join("language.txt"))
        .ok()
        .filter(|s| matches!(s.as_str(), "ru" | "en"))
        .unwrap_or_else(|| "auto".into())
}
fn english(choice: &str, id: u16) -> bool {
    match choice {
        "ru" => false,
        "en" => true,
        _ => id & 0x3ff != 0x19,
    }
}
pub fn save(p: &Paths, data: &Value) -> Result<Value, String> {
    let choice = data["mode"].as_str().unwrap_or("");
    if !matches!(choice, "auto" | "ru" | "en") {
        return Err("Invalid language".into());
    }
    fs::write(p.local_root.join("language.txt"), choice).map_err(|e| e.to_string())?;
    Ok(json!(true))
}
// Match the longest UI phrase first. Never translate user-provided paths, logs or bindings.
fn translate(text: &str) -> String {
    static PAIRS: OnceLock<Vec<(String, String)>> = OnceLock::new();
    let pairs = PAIRS.get_or_init(|| {
        let map: std::collections::HashMap<String, String> =
            serde_json::from_str(include_str!("../../ui/en.json")).unwrap();
        let mut list: Vec<_> = map.into_iter().collect();
        list.sort_by_key(|p| std::cmp::Reverse(p.0.len()));
        list
    });
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if !c.is_ascii()
            && let Some((ru, en)) = pairs.iter().find(|(ru, _)| rest.starts_with(ru.as_str()))
        {
            out.push_str(en);
            rest = &rest[ru.len()..];
        } else {
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    out
}
fn render(path: &str, choice: &str, en: bool) -> String {
    match path {
        "/" | "/index.html" => {
            let html = std::str::from_utf8(HTML_INDEX).unwrap();
            let html = if en { translate(html) } else { html.to_owned() };
            html.replace(
                "<html lang=\"ru\">",
                &format!(
                    "<html lang=\"{}\" data-language=\"{}\">",
                    if en { "en" } else { "ru" },
                    choice
                ),
            )
        }
        "/app.js" => {
            let js = std::str::from_utf8(JS_APP).unwrap();
            if !en {
                return js.into();
            }
            // F10 labels and descriptions come from native English setting metadata.
            let (meta, body) = js.split_once("const RU_VAL").unwrap();
            format!("{meta}const RU_VAL{}", translate(body))
        }
        _ => String::new(),
    }
}
pub fn is_english(root: &Path) -> bool {
    english(&mode(root), unsafe { GetUserDefaultUILanguage() })
}

pub fn asset(root: &Path, path: &str) -> String {
    let choice = mode(root);
    render(
        path,
        &choice,
        english(&choice, unsafe { GetUserDefaultUILanguage() }),
    )
}
pub fn localized(root: &Path, cmd: &str, result: Result<Value, String>) -> Result<Value, String> {
    if !english(&mode(root), unsafe { GetUserDefaultUILanguage() }) {
        return result;
    }
    let mut v = result.map_err(|s| translate(&s))?;
    let status = if cmd == "get_status" {
        Some(&mut v)
    } else {
        v.get_mut("status")
    };
    if let Some(st) = status {
        for key in ["stage", "character"] {
            if let Some(s) = st[key].as_str() {
                st[key] = json!(translate(s));
            }
        }
    }
    if matches!(cmd, "platform" | "profile") {
        if let Some(s) = v["error"].as_str() {
            v["error"] = json!(translate(s))
        }
        if let Some(s) = v["plan"]["limit"].as_str() {
            v["plan"]["limit"] = json!(translate(s))
        }
    }
    Ok(v)
}
#[test]
fn locales() {
    assert!(!english("auto", 0x419));
    assert!(english("auto", 0x409));
    assert!(english("auto", 0x407));
    assert!(english("en", 0x419));
    assert!(!english("ru", 0x409));
    for en in [true, false] {
        let html = render("/", "auto", en);
        let js = render("/app.js", "auto", en);
        assert!(html.contains(if en {
            "Choose file"
        } else {
            "Выбрать файл"
        }));
        if let Some(dir) = std::env::var_os("SP_TEST_UI") {
            let base = Path::new(&dir).join(if en { "en" } else { "ru" });
            fs::create_dir_all(&base).unwrap();
            fs::write(base.join("index.html"), html).unwrap();
            fs::write(base.join("app.js"), js).unwrap();
        }
    }
}
