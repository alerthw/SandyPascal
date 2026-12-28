use super::*;
use std::path::Path;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const REPO: &str = "alerthw/SandyPascal";
const RELEASES_API: &str = "https://api.github.com/repos/alerthw/SandyPascal/releases/latest";
const ALLOWED_PREFIX: &str = "https://github.com/alerthw/SandyPascal/releases/download/";

fn parse_ver(s: &str) -> Option<(u64,u64,u64)> {
    let mut parts=s.strip_prefix(['v','V']).unwrap_or(s).split('.');
    let mut next=|| parts.next().filter(|p| p.bytes().all(|b|b.is_ascii_digit()))?.parse::<u64>().ok();
    let v=(next()?,next()?,next()?);
    parts.next().is_none().then_some(v)
}

pub fn check_latest() -> Result<Value, String> {
    let script = format!(
        "$ErrorActionPreference='Stop'; [Console]::OutputEncoding=[Text.UTF8Encoding]::new($false); [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12; \
         $h = @{{ 'User-Agent' = 'SandyPascal-Launcher/{CURRENT_VERSION}'; 'Accept' = 'application/vnd.github+json' }}; \
         $r = Invoke-RestMethod -Uri '{RELEASES_API}' -Headers $h -TimeoutSec 12; \
         $r | ConvertTo-Json -Depth 5 -Compress"
    );
    let out = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Не удалось проверить обновления: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(if err.is_empty() {
            "GitHub API недоступен".to_owned()
        } else {
            format!("Ошибка проверки обновлений: {err}")
        });
    }
    let data: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("Некорректный ответ GitHub API: {e}"))?;
    release_info(&data)
}

fn release_info(data:&Value) -> Result<Value,String> {
    let tag = data["tag_name"].as_str().unwrap_or("").to_owned();
    let html_url = data["html_url"].as_str().unwrap_or("").to_owned();
    let notes = data["body"].as_str().unwrap_or("").to_owned();
    let asset_url = data["assets"]
        .as_array()
        .and_then(|arr| {
            arr.iter().find_map(|a| {
                let name = a["name"].as_str().unwrap_or("").to_ascii_lowercase();
                let url = a["browser_download_url"].as_str().unwrap_or("");
                if name == format!("sandypascal-{}-win64.zip", tag.to_ascii_lowercase())
                    && url == format!("{ALLOWED_PREFIX}{tag}/{}", a["name"].as_str()?) {
                    Some(json!({
                        "name": a["name"],
                        "url": url,
                        "size": a["size"], "digest": a["digest"]
                    }))
                } else {
                    None
                }
            })
        });
    let latest=parse_ver(&tag).ok_or("Некорректная версия релиза.")?;
    if data["draft"]==true || data["prerelease"]==true {return Err("Недоступен стабильный релиз.".into())}
    let has_update = latest > parse_ver(CURRENT_VERSION).ok_or("Некорректная локальная версия.")?;
    Ok(json!({
        "current": CURRENT_VERSION,
        "latest": tag,
        "has_update": has_update,
        "url": html_url,
        "notes": notes,
        "asset": asset_url,
        "repo": REPO
    }))
}

pub fn open_release(url: Option<&str>) -> Result<Value, String> {
    let target = url
        .filter(|u| u.starts_with("https://github.com/alerthw/SandyPascal/"))
        .unwrap_or("https://github.com/alerthw/SandyPascal/releases/latest");
    Command::new("explorer.exe")
        .arg(target)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(json!({ "ok": true }))
}

fn find_payload_root(dir: &Path) -> Option<PathBuf> {
    let mut candidates=[dir.to_owned(),dir.join("SandyPascal")].into_iter().filter(|root|
        ["SandyPascal.exe","runtime/vodka.exe","runtime/D3D12/D3D12Core.dll",
         "runtime/SDL3.dll","sp-probe.exe"].iter().all(|p| root.join(p).is_file())
         && root.join("runtime/shader-replace").is_dir());
    let result=candidates.next()?;
    candidates.next().is_none().then_some(result)
}

pub fn install_latest(paths: &Paths, approved:&Value) -> Result<Value, String> {
    if !find_pids("vodka.exe").is_empty() {
        return Err("Сначала закройте игру (vodka.exe), чтобы установить обновление.".into());
    }
    let info = check_latest()?;
    if info["has_update"] != true {
        return Ok(json!({ "updated": false, "message": "У вас уже установлена последняя версия." }));
    }
    if approved["version"] != info["latest"] || approved["digest"] != info["asset"]["digest"] {
        return Err("Релиз изменился. Повторите проверку.".into());
    }
    let asset = info
        .get("asset")
        .and_then(|v| v.as_object())
        .ok_or("В релизе не найден ZIP-архив для автообновления. Откройте страницу релиза вручную.")?;
    let url = asset["url"].as_str().unwrap_or("");
    if !url.starts_with(ALLOWED_PREFIX) {
        return Err("Недопустимый URL обновления.".into());
    }

    let digest = asset.get("digest").and_then(Value::as_str)
        .and_then(|d| d.strip_prefix("sha256:"))
        .filter(|d| d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("GitHub не вернул SHA-256 архива. Скачайте релиз вручную.")?;
    let upd_dir = paths.local_root.join("update").join(format!("{}-{}", std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos()));
    let zip_path = upd_dir.join("release.zip");
    let stage_dir = upd_dir.join("staging");
    fs::create_dir_all(&stage_dir).map_err(|e| e.to_string())?;

    let dl_script = format!(
        "$ErrorActionPreference='Stop'; [Console]::OutputEncoding=[Text.UTF8Encoding]::new($false); [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12; \
         $ProgressPreference='SilentlyContinue'; Invoke-WebRequest -Uri '{}' -OutFile '{}' -UseBasicParsing -TimeoutSec 180; \
         if ((Get-FileHash -LiteralPath '{}' -Algorithm SHA256).Hash -ne '{digest}') {{ throw 'SHA256 mismatch' }}; \
         Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
        url.replace('\'', "''"),
        zip_path.to_string_lossy().replace('\'', "''"),
        zip_path.to_string_lossy().replace('\'', "''"),
        zip_path.to_string_lossy().replace('\'', "''"),
        stage_dir.to_string_lossy().replace('\'', "''"),
    );
    let out = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &dl_script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Ошибка загрузки обновления: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "Не удалось скачать/распаковать обновление: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    let src_root = find_payload_root(&stage_dir)
        .ok_or("В архиве не найдены SandyPascal.exe или runtime.")?;
    let dst_root = paths.game_root.clone();
    // Pass paths via Unicode environment variables, never interpolated shell commands.
    let apply = include_str!("apply-update.ps1");
    Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", apply])
        .env("SP_PARENT", std::process::id().to_string())
        .env("SP_WORK", &upd_dir)
        .env("SP_SRC", &src_root)
        .env("SP_DEST", &dst_root)
        .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
        .spawn()
        .map_err(|e| format!("Не удалось запустить установщик обновления: {e}"))?;

    Ok(json!({
        "updated": true,
        "restart": true,
        "version": info["latest"],
        "message": "Обновление скачано. Лаунчер перезапустится для установки."
    }))
}

#[cfg(test)]
mod update_tests {
    use super::*;
    #[test]
    fn release_rules() {
        assert!(parse_ver("v1.10.0")>parse_ver("v1.9.9"));
        for tag in ["", "1.2", "2.3.4b","V3.0.0-beta","0.5.4.2","v1.2.3/../"] {
            assert!(release_info(&json!({"tag_name":tag})).is_err());
        }
        let tag="v9.9.9";
        let file="SandyPascal-v9.9.9-win64.zip";
        let mut data=json!({"tag_name":tag,"assets":[{"name":file,"browser_download_url":format!("{ALLOWED_PREFIX}{tag}/{file}")}]});
        assert_eq!(release_info(&data).unwrap()["asset"]["name"],file);
        data["assets"][0]["browser_download_url"]=json!("https://example.org/a.zip");
        assert!(release_info(&data).unwrap()["asset"].is_null());
        data["prerelease"]=json!(true);
        assert!(release_info(&data).is_err());
    }
    #[test]
    fn package_layouts() {
        let tmp=std::env::temp_dir().join(format!("sp-layout-{}-{:?}",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir(&tmp).unwrap();
        let nested=tmp.join("SandyPascal");
        for root in [&nested,&tmp] {
            fs::create_dir_all(root.join("runtime/D3D12")).unwrap();
            for file in ["SandyPascal.exe","runtime/vodka.exe","runtime/D3D12/D3D12Core.dll","runtime/SDL3.dll","sp-probe.exe"] {
                fs::write(root.join(file),b"fixture").unwrap();
            }
            assert!(find_payload_root(root).is_none() || root==&tmp);
            fs::create_dir_all(root.join("runtime/shader-replace")).unwrap();
            if root==&nested {assert_eq!(find_payload_root(&tmp),Some(nested.clone()));}
        }
        assert_eq!(find_payload_root(&tmp),None);
        fs::remove_file(nested.join("runtime/SDL3.dll")).unwrap();
        assert_eq!(find_payload_root(&tmp),Some(tmp.clone()));
        fs::remove_dir_all(tmp).unwrap();
        if let Some(real)=std::env::var_os("SP_TEST_RELEASE") {
            let path=PathBuf::from(real);
            assert_eq!(find_payload_root(&path),Some(path));
        }
    }
}
