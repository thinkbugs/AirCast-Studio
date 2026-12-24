//! GitHub Releases as the update source.
//!
//! The release page owns the version list, so this side only reads it: a check
//! asks for `/releases/latest`, a download lands that exact installer file in the
//! temp folder, and installing hands it to Windows and gets out of the way — the
//! app quits, because an installer that has to overwrite a running exe is the
//! one thing it cannot do.

use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::PathBuf;

pub const RELEASES_PAGE: &str = "https://github.com/thinkbugs/AirCast-Studio/releases";
const API_LATEST: &str = "https://api.github.com/repos/thinkbugs/AirCast-Studio/releases/latest";
const USER_AGENT: &str = "AirCast-Studio updater";

#[derive(Debug, Deserialize)]
struct Asset {
    name: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    browser_download_url: String,
}

#[derive(Debug, Deserialize)]
struct Release {
    #[serde(default)]
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    /// The version this running build reports.
    pub current: String,
    /// The newest version on the release page.
    pub latest: String,
    pub has_update: bool,
    pub page_url: String,
    /// Release notes as published; empty when the release has none.
    pub notes: String,
    /// The Windows installer for the latest release, when the release carries one.
    pub installer: Option<Installer>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Installer {
    pub name: String,
    pub size: u64,
    pub download_url: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub downloaded: u64,
    /// 0 when the server did not send a Content-Length.
    pub total: u64,
    pub done: bool,
}

/// Ask GitHub for the newest release and compare it with `current`.
pub fn check(current: &str) -> Result<UpdateInfo, String> {
    let release = latest_release()?;
    let latest = clean_tag(&release.tag_name);
    if latest.is_empty() {
        return Err("最新发布版本号为空，无法比较。".to_string());
    }
    Ok(UpdateInfo {
        current: clean_tag(current),
        latest: latest.clone(),
        has_update: is_newer(&latest, current),
        page_url: if release.html_url.is_empty() {
            RELEASES_PAGE.to_string()
        } else {
            release.html_url
        },
        notes: release.body.trim().to_string(),
        // Only the Windows build can run the NSIS installer this picks. The
        // macOS release is a DMG: the app checks for a newer version and sends
        // the user to the release page, never to a Windows .exe.
        installer: if cfg!(windows) {
            pick_installer(&release.assets)
        } else {
            None
        },
    })
}

fn latest_release() -> Result<Release, String> {
    let response = ureq::get(API_LATEST)
        .header("User-Agent", USER_AGENT)
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| format!("无法连接 GitHub：{e}"))?;
    let status = response.status().as_u16();
    match status {
        200 => response
            .into_body()
            .read_json::<Release>()
            .map_err(|e| format!("更新内容解析失败：{e}")),
        404 => Err("这个仓库还没有发布版本。".to_string()),
        403 | 429 => Err("GitHub 暂时拒绝了请求（访问过于频繁），请稍后再试。".to_string()),
        other => Err(format!("GitHub 返回了 unexpected status {other}。")),
    }
}

/// The NSIS setup is what a double-click installs, so it wins over the MSI; a
/// release with no Windows asset leaves the update as "read the page".
fn pick_installer(assets: &[Asset]) -> Option<Installer> {
    let wanted = |asset: &Asset| asset.name.to_ascii_lowercase().ends_with(".exe");
    let chosen = assets
        .iter()
        .find(|asset| wanted(asset) && asset.name.to_ascii_lowercase().contains("setup"))
        .or_else(|| assets.iter().find(|asset| wanted(asset)))?;
    if chosen.browser_download_url.is_empty() {
        return None;
    }
    Some(Installer {
        name: chosen.name.clone(),
        size: chosen.size,
        download_url: chosen.browser_download_url.clone(),
    })
}

/// Download the installer into `%TEMP%\AirCast Studio\` and report each chunk.
pub fn download(installer: &Installer, mut on_progress: impl FnMut(Progress)) -> Result<PathBuf, String> {
    let directory = std::env::temp_dir().join("AirCast Studio");
    std::fs::create_dir_all(&directory)
        .map_err(|e| format!("无法创建下载目录：{e}"))?;
    let path = directory.join(sanitize_file_name(&installer.name));
    let mut response = ureq::get(&installer.download_url)
        .header("User-Agent", USER_AGENT)
        .call()
        .map_err(|e| format!("下载失败：{e}"))?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(format!("下载失败：GitHub 返回了 {status}。"));
    }
    let total = response.body().content_length().unwrap_or(0);
    let name = installer.name.clone();
    let mut file =
        std::fs::File::create(&path).map_err(|e| format!("无法写入 {name}：{e}"))?;
    let mut reader = response.body_mut().as_reader();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut downloaded = 0u64;
    loop {
        let read = reader.read(&mut buffer).map_err(|e| format!("下载中断：{e}"))?;
        if read == 0 {
            break;
        }
        std::io::Write::write_all(&mut file, &buffer[..read])
            .map_err(|e| format!("写入失败：{e}"))?;
        downloaded += read as u64;
        on_progress(Progress {
            downloaded,
            total,
            done: false,
        });
    }
    std::io::Write::flush(&mut file).map_err(|e| format!("写入失败：{e}"))?;
    if total > 0 && downloaded != total {
        return Err(format!("下载不完整：期望 {total} 字节，实际 {downloaded} 字节。"));
    }
    on_progress(Progress {
        downloaded,
        total,
        done: true,
    });
    Ok(path)
}

/// Hand the installer to Windows and leave.
///
/// `cmd` waits about two seconds before launching it, which is how long this
/// process needs to exit and release the executable the installer replaces.
#[cfg(windows)]
pub fn install(path: &std::path::Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let quoted = path.display().to_string();
    std::process::Command::new("cmd")
        .args(["/C", &format!("ping -n 3 127.0.0.1 >nul && start \"\" \"{quoted}\"")])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("无法启动安装程序：{e}"))?;
    Ok(())
}

/// macOS updates are a manual DMG download from the release page.
#[cfg(not(windows))]
pub fn install(_path: &std::path::Path) -> Result<(), String> {
    Err("macOS 版请从发布页下载 DMG，把 AirCast Studio 拖进「应用程序」完成更新。".to_string())
}

fn sanitize_file_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            other => other,
        })
        .collect();
    if cleaned.is_empty() {
        return "AirCast-Studio-setup.exe".to_string();
    }
    cleaned
}

/// "v1.2.3" and "1.2.3" are the same version; GitHub tags carry both styles.
fn clean_tag(tag: &str) -> String {
    tag.trim().trim_start_matches('v').trim_start_matches('V').to_string()
}

/// Whether `latest` is ahead of `current`, component by component.
///
/// Release tags are free text, so a non-numeric tail ("1.0-rc1", "1.0 (win)") is
/// read as the numbers that lead it; a tag we cannot read at all is never an
/// update — worse for the user to lose the update button than to wait for it.
pub fn is_newer(latest: &str, current: &str) -> bool {
    let (Some(latest), Some(current)) = (parse_version(latest), parse_version(current)) else {
        return false;
    };
    let width = latest.len().max(current.len());
    for index in 0..width {
        let left = *latest.get(index).unwrap_or(&0);
        let right = *current.get(index).unwrap_or(&0);
        if left != right {
            return left > right;
        }
    }
    false
}

fn parse_version(text: &str) -> Option<Vec<u64>> {
    let text = clean_tag(text);
    if !text.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(
        text.split('.')
            .map(|part| {
                part.chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<String>()
                    .parse::<u64>()
                    .unwrap_or(0)
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_newer_tag_is_an_update_and_an_equal_one_is_not() {
        assert!(is_newer("1.0", "0.1.0"));
        assert!(is_newer("1.0.1", "1.0.0"));
        assert!(is_newer("2.0", "1.9.9"));
        assert!(!is_newer("1.0", "1.0.0"));
        assert!(!is_newer("0.9", "1.0"));
        // The tag style must not decide the answer on its own.
        assert!(is_newer("v1.1", "v1.0.2"));
    }

    #[test]
    fn a_tag_we_cannot_read_is_never_an_update() {
        assert!(!is_newer("nightly", "1.0"));
        assert!(!is_newer("", "1.0"));
        // Numbers leading a suffix still compare.
        assert!(is_newer("1.1-rc1", "1.0"));
    }

    #[test]
    fn the_setup_exe_wins_over_the_msi() {
        let assets = vec![
            asset("AirCast Studio_1.0_x64.msi", 10),
            asset("AirCast.Studio_1.0_x64-setup.exe", 20),
        ];
        let chosen = pick_installer(&assets).expect("an installer");
        assert_eq!(chosen.name, "AirCast.Studio_1.0_x64-setup.exe");
        assert_eq!(chosen.size, 20);
    }

    #[test]
    fn an_asset_without_a_download_url_is_not_offered() {
        let mut setup = asset("AirCast.Studio_1.0_x64-setup.exe", 20);
        setup.browser_download_url = String::new();
        assert!(pick_installer(&[setup]).is_none());
        assert!(pick_installer(&[asset("notes.txt", 1)]).is_none());
    }

    #[test]
    fn a_download_name_cannot_escape_the_temp_folder() {
        assert_eq!(sanitize_file_name("../../evil.exe"), ".._.._evil.exe");
        assert_eq!(sanitize_file_name(""), "AirCast-Studio-setup.exe");
    }

    fn asset(name: &str, size: u64) -> Asset {
        Asset {
            name: name.to_string(),
            size,
            browser_download_url: format!("https://example.test/{name}"),
        }
    }

    /// The live GitHub path, kept off the default run because CI and offline
    /// machines cannot answer it. Run with
    /// `cargo test --lib update -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn the_real_release_page_answers() {
        let info = check("0.1.0").expect("the release page should answer");
        assert!(!info.latest.is_empty(), "a tag we cannot read");
        assert!(info.page_url.starts_with("https://github.com/"));
        // The installed 0.1.0 build is behind every published tag.
        assert!(info.has_update, "{info:?}");
        let installer = info
            .installer
            .as_ref()
            .unwrap_or_else(|| panic!("no Windows installer in {info:?}"));
        assert!(installer.download_url.starts_with("https://"));
        assert!(installer.name.to_ascii_lowercase().ends_with(".exe"));
        println!("{info:?}");
    }

    /// Streams the published installer and checks it against the size GitHub
    /// declared for it — the redirect, the TLS chain and the progress count all
    /// have to work for that number to line up.
    #[test]
    #[ignore]
    fn the_installer_downloads_whole() {
        let info = check("0.1.0").expect("the release page should answer");
        let installer = info.installer.expect("a Windows installer asset");
        let mut last = None;
        let path = download(&installer, |progress| last = Some(progress))
            .expect("the download should finish");
        let reported = last.expect("at least one progress message");
        assert!(reported.done);
        assert_eq!(reported.downloaded, installer.size);
        assert_eq!(
            std::fs::metadata(&path).expect("the file we wrote").len(),
            installer.size
        );
        assert!(path.parent().unwrap().ends_with("AirCast Studio"));
        std::fs::remove_file(&path).ok();
        println!("downloaded {} bytes to {}", reported.downloaded, path.display());
    }

    /// The launch is a delayed `start`, so the app has time to exit and stop
    /// holding the files the installer replaces. A stand-in target proves the
    /// quoting and the delay without installing anything over this build.
    #[test]
    #[ignore]
    fn the_install_command_reaches_its_target() {
        let directory = std::env::temp_dir().join("AirCast Studio");
        std::fs::create_dir_all(&directory).expect("temp dir");
        let marker = directory.join("install-launch-probe.txt");
        std::fs::remove_file(&marker).ok();
        let script = directory.join("install-launch-probe.cmd");
        std::fs::write(
            &script,
            format!("@echo launched> \"{}\"\r\n", marker.display()),
        )
        .expect("probe script");
        install(&script).expect("the launch should be handed to cmd");
        for _ in 0..40 {
            if marker.is_file() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        panic!("{} never ran", script.display());
    }
}
