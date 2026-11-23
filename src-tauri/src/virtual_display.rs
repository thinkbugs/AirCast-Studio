//! Customer-initiated setup of a virtual extended display.
//!
//! Windows cannot mirror a screen that does not exist. The Virtual Display
//! Driver (MttVDD, an IddCx display adapter) is what gives the desktop a second
//! output that no physical cable is attached to; the cast then targets that
//! output by device name, exactly like a real second monitor.
//!
//! Nothing here runs on its own. The user opens Settings, reads what will be
//! installed, and confirms; only then is a single UAC prompt raised. The package
//! is pinned to a release and verified by SHA-256 before it is handed to the
//! elevated installer, and the installer refuses a package whose catalog is not
//! signed by SignPath Foundation (the publisher the upstream project uses).

use crate::capture::monitors::{self, CaptureSource, DisplayMode};
use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::process::Command;

/// The release this build knows how to install.
pub const DRIVER_VERSION: &str = "25.7.23";
/// The driver-only asset named "x86" is the NTamd64 build of this release; the
/// package's DLL is a PE32+ x64 binary and its INF targets NTamd64.
const DRIVER_URL: &str =
    "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/download/25.7.23/VirtualDisplayDriver-x86.Driver.Only.zip";
const DRIVER_SHA256: &str = "e24210692b442b39af763536330ce78b423f19342b7a7792c26de3944e418b3a";

/// nefcon is the devcon-compatible console the upstream installer uses to
/// create the root device node and bind the driver to it.
const NEFCON_VERSION: &str = "v1.17.40";
const NEFCON_URL: &str =
    "https://github.com/nefarius/nefcon/releases/download/v1.17.40/nefcon_v1.17.40.zip";
const NEFCON_SHA256: &str = "812bae7ed7dfb7d6d2284bc7de2f8ccebc92ed2a0b1ae893c53b337096e50c1a";

pub const INSTALL_DIR: &str = r"C:\VirtualDisplayDriver";
const HARDWARE_ID: &str = r"Root\MttVDD";
const TRUSTED_SIGNER: &str = "SignPath Foundation";

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const OP_TIMEOUT: Duration = Duration::from_secs(300);

static BUSY: AtomicBool = AtomicBool::new(false);

/// What Settings needs to draw the 扩展屏 card, including whether the display
/// is actually attached (installed but disabled contributes no output).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VirtualDisplayStatus {
    pub installed: bool,
    pub enabled: bool,
    pub attached: bool,
    /// Raw PnP status (`OK`, `Error`, `Unknown`, …).
    pub device_status: String,
    /// Non-zero device problem code, e.g. 22 disabled, 14 restart required.
    pub problem_code: Option<u32>,
    pub needs_restart: bool,
    /// The VDD output among the attached displays, when it is on the desktop.
    pub display: Option<CaptureSource>,
    pub install_dir: String,
    pub driver_version: String,
    pub busy: bool,
}

struct PnpDevice {
    status: String,
    problem: Option<u32>,
}

/// The only output that belongs to MttVDD. A different virtual adapter (for
/// example a game-streaming one) may also be attached and must not be reported
/// as the extended screen this page manages.
fn is_vdd_output(source: &CaptureSource) -> bool {
    let haystack = format!("{} {}", source.adapter, source.driver).to_ascii_lowercase();
    haystack.contains("virtual display driver") || haystack.contains("mttvdd")
}

/// Read the device state without elevation. An empty list means the driver is
/// not installed at all; that is a valid answer, not an error. `.Problem` is an
/// enum whose `ToString` is a name, so it is cast to its number: 14 (restart
/// required) and 22 (disabled) are what the UI branches on.
const STATUS_SCRIPT: &str = r#"$devices = @(Get-PnpDevice -Class Display -ErrorAction SilentlyContinue | Where-Object { @($_.HardwareID) -contains 'Root\MttVDD' }); if ($devices.Count -eq 0) { Write-Output 'NONE' } else { foreach ($d in $devices) { Write-Output ('DEVICE|' + $d.Status + '|' + [int]$d.Problem + '|' + $d.InstanceId) } }"#;

async fn pnp_devices() -> Result<Vec<PnpDevice>> {
    let output = powershell(STATUS_SCRIPT, Duration::from_secs(25)).await?;
    if !output.status.success() {
        bail!(
            "查询扩展屏设备失败：{}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut devices = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if line.eq_ignore_ascii_case("NONE") {
            continue;
        }
        let mut parts = line.split('|');
        if parts.next() != Some("DEVICE") {
            continue;
        }
        let status = parts.next().unwrap_or_default().to_string();
        let problem = parts
            .next()
            .and_then(|value| value.trim().parse::<u32>().ok());
        devices.push(PnpDevice { status, problem });
    }
    Ok(devices)
}

pub async fn status() -> Result<VirtualDisplayStatus> {
    let devices = pnp_devices().await?;
    let enabled = devices.iter().any(|d| d.status.eq_ignore_ascii_case("OK"));
    let problem_code = devices
        .iter()
        .find_map(|d| d.problem.filter(|code| *code != 0));
    let display = vdd_display();
    Ok(VirtualDisplayStatus {
        installed: !devices.is_empty(),
        enabled,
        attached: display.is_some(),
        device_status: devices
            .first()
            .map(|d| d.status.clone())
            .unwrap_or_else(|| "NotPresent".to_string()),
        problem_code,
        needs_restart: problem_code == Some(14),
        display,
        install_dir: INSTALL_DIR.to_string(),
        driver_version: DRIVER_VERSION.to_string(),
        busy: BUSY.load(Ordering::SeqCst),
    })
}

/// The extended screen this page manages, when it is on the desktop at all.
fn vdd_display() -> Option<CaptureSource> {
    monitors::list()
        .ok()
        .and_then(|sources| sources.into_iter().find(is_vdd_output))
}

/// Resolutions the extended screen offers. A virtual adapter advertises only
/// what its own configuration lists, so this is the real menu, not a guess.
pub fn modes() -> Result<Vec<DisplayMode>> {
    let display = vdd_display().ok_or_else(|| anyhow!("扩展屏当前没有连接，先启用再改分辨率"))?;
    Ok(monitors::modes(&display.id))
}

/// Drive the extended screen at one of its own modes; the choice is persisted so
/// the screen comes back at that size after the driver is re-enabled.
pub fn set_resolution(width: u32, height: u32) -> Result<DisplayMode> {
    let display = vdd_display().ok_or_else(|| anyhow!("扩展屏当前没有连接，先启用再改分辨率"))?;
    monitors::set_resolution(&display.id, width, height)
}

/// One elevated operation at a time. The guard is released on every exit path,
/// including a panic in the installer download.
struct BusyGuard;

impl BusyGuard {
    fn acquire() -> Result<Self> {
        BUSY.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .map_err(|_| anyhow!("已有扩展屏驱动操作在进行，请稍候"))?;
        Ok(Self)
    }
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::SeqCst);
    }
}

/// Install the pinned package, or a package the user picked themselves.
///
/// The picked path is a *driver package zip*, not an installer executable: it
/// still has to contain MttVDD.inf plus a validly signed driver catalog before
/// the elevated script touches the machine.
pub async fn install(package: Option<PathBuf>) -> Result<VirtualDisplayStatus> {
    let guard = BusyGuard::acquire()?;
    if !pnp_devices().await?.is_empty() {
        bail!("扩展屏驱动已经安装，无需重复安装");
    }

    let work = work_dir("install")?;
    let result = install_in(&work, package).await;
    let _ = tokio::fs::remove_dir_all(&work).await;
    result?;
    drop(guard);
    status().await
}

async fn install_in(work: &Path, package: Option<PathBuf>) -> Result<()> {
    let zip = match package {
        Some(path) => {
            if !path.is_file() {
                bail!("找不到驱动包：{}", path.display());
            }
            path
        }
        None => {
            let zip = work.join("driver.zip");
            download(DRIVER_URL, &zip).await.context(
                "下载扩展屏驱动失败；网络受限时可点「选择本地驱动包」使用已下载的 zip",
            )?;
            verify_sha256(&zip, DRIVER_SHA256).await?;
            zip
        }
    };

    let extracted = work.join("driver");
    extract_zip(&zip, &extracted).await?;
    let package_dir = find_file(&extracted, "MttVDD.inf")
        .and_then(|inf| inf.parent().map(Path::to_path_buf))
        .ok_or_else(|| anyhow!("驱动包里没有 MttVDD.inf"))?;
    if !package_dir.join("MttVDD.dll").is_file() || !package_dir.join("mttvdd.cat").is_file() {
        bail!("驱动包不完整：需要 MttVDD.dll 与 mttvdd.cat");
    }

    let nefcon = ensure_nefcon().await?;
    let body = install_body(&package_dir, &nefcon);
    run_elevated(work, &body).await
}

async fn set_enabled(enabled: bool) -> Result<()> {
    let _guard = BusyGuard::acquire()?;
    if pnp_devices().await?.is_empty() {
        bail!("还没有安装扩展屏驱动");
    }
    let work = work_dir("toggle")?;
    let body = toggle_body(enabled);
    let result = run_elevated(&work, &body).await;
    let _ = tokio::fs::remove_dir_all(&work).await;
    result
}

pub async fn enable() -> Result<VirtualDisplayStatus> {
    set_enabled(true).await?;
    status().await
}

pub async fn disable() -> Result<VirtualDisplayStatus> {
    set_enabled(false).await?;
    status().await
}

pub async fn uninstall() -> Result<VirtualDisplayStatus> {
    let guard = BusyGuard::acquire()?;
    if pnp_devices().await?.is_empty() {
        bail!("扩展屏驱动没有安装");
    }
    let work = work_dir("uninstall")?;
    let result = run_elevated(&work, &uninstall_body()).await;
    let _ = tokio::fs::remove_dir_all(&work).await;
    result?;
    drop(guard);
    status().await
}

// ---------------------------------------------------------------------------
// Downloads and unpacking (no elevation: UAC is raised only for the install)
// ---------------------------------------------------------------------------

fn work_dir(kind: &str) -> Result<PathBuf> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let dir = std::env::temp_dir().join(format!("aerosend-vdd-{kind}-{stamp}"));
    std::fs::create_dir_all(&dir).with_context(|| format!("创建 {}", dir.display()))?;
    Ok(dir)
}

async fn download(url: &str, destination: &Path) -> Result<()> {
    let script = format!(
        "$ProgressPreference = 'SilentlyContinue'; Invoke-WebRequest -UseBasicParsing -Uri '{}' -OutFile '{}'",
        ps_quote(url),
        ps_quote(destination)
    );
    let output = powershell(&script, OP_TIMEOUT).await?;
    if !output.status.success() || !destination.is_file() {
        bail!(
            "{}",
            first_line(&String::from_utf8_lossy(&output.stderr))
                .unwrap_or_else(|| "下载没有完成".to_string())
        );
    }
    Ok(())
}

async fn verify_sha256(path: &Path, expected: &str) -> Result<()> {
    let bytes = tokio::fs::read(path)
        .await
        .with_context(|| format!("读取 {}", path.display()))?;
    let actual = format!("{:x}", Sha256::digest(&bytes));
    if !actual.eq_ignore_ascii_case(expected) {
        bail!(
            "驱动包校验失败（期望 {expected}，实际 {actual}）；已停止安装"
        );
    }
    Ok(())
}

async fn extract_zip(zip: &Path, destination: &Path) -> Result<()> {
    tokio::fs::create_dir_all(destination).await?;
    let script = format!(
        "Expand-Archive -Force -LiteralPath '{}' -DestinationPath '{}'",
        ps_quote(zip),
        ps_quote(destination)
    );
    let output = powershell(&script, Duration::from_secs(120)).await?;
    if !output.status.success() {
        bail!(
            "解压驱动包失败：{}",
            first_line(&String::from_utf8_lossy(&output.stderr))
                .unwrap_or_else(|| "Expand-Archive 返回错误".to_string())
        );
    }
    Ok(())
}

/// Download and unpack nefcon once and reuse the console binary.
async fn ensure_nefcon() -> Result<PathBuf> {
    let cache = std::env::temp_dir()
        .join("aerosend-vdd-cache")
        .join(format!("nefcon-{NEFCON_VERSION}"));
    let cached = cache.join("x64").join("nefconc.exe");
    if cached.is_file() {
        return Ok(cached);
    }

    tokio::fs::create_dir_all(&cache).await?;
    let zip = cache.join("nefcon.zip");
    download(NEFCON_URL, &zip).await.context("下载 nefcon 失败")?;
    verify_sha256(&zip, NEFCON_SHA256).await?;
    extract_zip(&zip, &cache).await?;
    let _ = tokio::fs::remove_file(&zip).await;
    if !cached.is_file() {
        bail!("nefcon 包里没有 x64/nefconc.exe");
    }
    Ok(cached)
}

fn find_file(root: &Path, name: &str) -> Option<PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir).ok()?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path
                .file_name()
                .map(|n| n.eq_ignore_ascii_case(name))
                .unwrap_or(false)
            {
                return Some(path);
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Elevated scripts
// ---------------------------------------------------------------------------

fn install_body(package_dir: &Path, nefcon: &Path) -> String {
    format!(
        r#"$result = @{{ ok = $false; message = ''; detail = '' }}
try {{
  $pkg = '{pkg}'
  $inf = Join-Path $pkg 'MttVDD.inf'
  $cat = Join-Path $pkg 'mttvdd.cat'
  $nefcon = '{nefcon}'
  if (-not (Test-Path -LiteralPath $inf)) {{ throw '驱动包中缺少 MttVDD.inf' }}
  if (-not (Test-Path -LiteralPath $cat)) {{ throw '驱动包中缺少 mttvdd.cat' }}

  # A driver catalog is what Windows validates at install time. Trust its
  # publisher certificates in the machine store, but refuse an unsigned or
  # foreign package instead of trusting whatever it carries.
  $sig = Get-AuthenticodeSignature -LiteralPath $cat
  if ($sig.Status -ne 'Valid') {{ throw ('驱动目录签名无效：' + $sig.Status) }}
  if (-not $sig.SignerCertificate -or $sig.SignerCertificate.Subject -notmatch '{signer}') {{
    throw ('驱动签名者不是 {signer}：' + $sig.SignerCertificate.Subject)
  }}
  $certs = New-Object System.Security.Cryptography.X509Certificates.X509Certificate2Collection
  $certs.Import([IO.File]::ReadAllBytes($cat))
  $store = New-Object System.Security.Cryptography.X509Certificates.X509Store('TrustedPublisher', 'LocalMachine')
  $store.Open('ReadWrite')
  foreach ($cert in $certs) {{ $store.Add($cert) }}
  $store.Close()

  $base = '{install_dir}'
  New-Item -ItemType Directory -Force -Path $base | Out-Null
  foreach ($file in Get-ChildItem -File -LiteralPath $pkg) {{
    $target = Join-Path $base $file.Name
    if ($file.Name -eq 'vdd_settings.xml' -and (Test-Path -LiteralPath $target)) {{ continue }}
    Copy-Item -Force -LiteralPath $file.FullName -Destination $target
  }}
  New-Item -Path 'HKLM:\SOFTWARE\MikeTheTech\VirtualDisplayDriver' -Force | Out-Null
  Set-ItemProperty -Path 'HKLM:\SOFTWARE\MikeTheTech\VirtualDisplayDriver' -Name 'VDDPATH' -Value $base -Force

  if (-not (Test-Path -LiteralPath $nefcon)) {{ throw '缺少 nefcon 安装工具' }}
  $out = & $nefcon install $inf '{hardware_id}' --no-duplicates --remove-duplicates 2>&1 | Out-String
  $rc = $LASTEXITCODE
  $result.detail = $out.Trim()
  if ($rc -ne 0 -and $rc -ne 3010) {{ throw ('nefcon 安装失败（退出码 ' + $rc + '）') }}

  Start-Sleep -Seconds 3
  $dev = @(Get-PnpDevice -Class Display -ErrorAction SilentlyContinue | Where-Object {{ @($_.HardwareID) -contains '{hardware_id}' }})
  if ($dev.Count -eq 0) {{ throw '安装后没有出现扩展屏设备节点' }}
  $state = ($dev | ForEach-Object {{ $_.Status }}) -join ', '
  if ($rc -eq 3010) {{ $result.message = '扩展屏驱动已安装，Windows 要求重启后生效' }}
  elseif ($state -eq 'OK') {{ $result.message = '扩展屏驱动已安装并启用' }}
  else {{ $result.message = '扩展屏驱动已安装，设备状态：' + $state }}
  $result.ok = $true
}} catch {{
  $result.ok = $false
  $result.message = $_.Exception.Message
}}
[IO.File]::WriteAllText('__RESULT_PATH__', ($result | ConvertTo-Json -Compress), (New-Object System.Text.UTF8Encoding($false)))
if ($result.ok) {{ exit 0 }} else {{ exit 1 }}"#,
        pkg = ps_quote(package_dir),
        nefcon = ps_quote(nefcon),
        install_dir = ps_quote(Path::new(INSTALL_DIR)),
        signer = TRUSTED_SIGNER,
        hardware_id = HARDWARE_ID,
    )
}

fn toggle_body(enable: bool) -> String {
    let verb = if enable { "Enable-PnpDevice" } else { "Disable-PnpDevice" };
    let message = if enable {
        "扩展屏已启用"
    } else {
        "扩展屏已禁用，投屏不再列出它"
    };
    format!(
        r#"$result = @{{ ok = $false; message = ''; detail = '' }}
try {{
  $devices = @(Get-PnpDevice -Class Display -ErrorAction SilentlyContinue | Where-Object {{ @($_.HardwareID) -contains '{hardware_id}' }})
  if ($devices.Count -eq 0) {{ throw '未找到扩展屏设备' }}
  foreach ($d in $devices) {{
    {verb} -InstanceId $d.InstanceId -Confirm:$false -ErrorAction Stop | Out-Null
  }}
  Start-Sleep -Seconds 3
  $after = @(Get-PnpDevice -Class Display -ErrorAction SilentlyContinue | Where-Object {{ @($_.HardwareID) -contains '{hardware_id}' }})
  $state = ($after | ForEach-Object {{ $_.Status }}) -join ', '
  $result.detail = 'status: ' + $state
  $result.message = '{message}（设备状态：' + $state + '）'
  $result.ok = $true
}} catch {{
  $result.ok = $false
  $result.message = $_.Exception.Message
}}
[IO.File]::WriteAllText('__RESULT_PATH__', ($result | ConvertTo-Json -Compress), (New-Object System.Text.UTF8Encoding($false)))
if ($result.ok) {{ exit 0 }} else {{ exit 1 }}"#,
        hardware_id = HARDWARE_ID,
        verb = verb,
        message = message,
    )
}

fn uninstall_body() -> String {
    format!(
        r#"$result = @{{ ok = $false; message = ''; detail = '' }}
try {{
  $devices = @(Get-PnpDevice -Class Display -ErrorAction SilentlyContinue | Where-Object {{ @($_.HardwareID) -contains '{hardware_id}' }})
  $out = ''
  foreach ($d in $devices) {{
    $out += (pnputil /remove-device $d.InstanceId | Out-String)
    if ($LASTEXITCODE -ne 0) {{ throw ('移除设备失败（退出码 ' + $LASTEXITCODE + '）：' + $d.InstanceId) }}
  }}

  # Sweep the staged package(s) out of the driver store as well, otherwise a
  # reinstall silently binds the old build.
  $enum = pnputil /enum-drivers | Out-String
  foreach ($block in ($enum -split '(?=Published Name)')) {{
    if ($block -match 'MttVDD\.inf' -and $block -match 'Published Name\s*:\s*(oem\d+\.inf)') {{
      $oem = $Matches[1]
      $out += (pnputil /delete-driver $oem /uninstall /force | Out-String)
    }}
  }}
  $result.detail = $out.Trim()
  $result.message = '扩展屏驱动已卸载；配置文件保留在 {install_dir}'
  $result.ok = $true
}} catch {{
  $result.ok = $false
  $result.message = $_.Exception.Message
}}
[IO.File]::WriteAllText('__RESULT_PATH__', ($result | ConvertTo-Json -Compress), (New-Object System.Text.UTF8Encoding($false)))
if ($result.ok) {{ exit 0 }} else {{ exit 1 }}"#,
        hardware_id = HARDWARE_ID,
        install_dir = INSTALL_DIR,
    )
}

#[derive(Deserialize)]
struct ScriptResult {
    ok: bool,
    message: String,
    #[serde(default)]
    detail: String,
}

/// Write the operation script, run it elevated through one UAC prompt, and read
/// the JSON result the script leaves behind. `-Wait -PassThru` gives us the
/// elevated process' exit code; the result file carries the message because
/// stdout of an elevated process is not attached to this one.
async fn run_elevated(work: &Path, body: &str) -> Result<()> {
    let script_path = work.join("op.ps1");
    let result_path = work.join("result.json");
    let _ = std::fs::remove_file(&result_path);
    let body = body.replace("__RESULT_PATH__", &ps_quote(&result_path));

    write_script(&script_path, &body)?;
    let launcher = format!(
        "$ErrorActionPreference = 'Stop'; $p = Start-Process -FilePath 'powershell.exe' -Verb RunAs -Wait -PassThru -WindowStyle Hidden -ArgumentList @('-NoProfile','-ExecutionPolicy','Bypass','-File','{}'); exit $p.ExitCode",
        ps_quote(&script_path)
    );

    let output = powershell(&launcher, OP_TIMEOUT)
        .await
        .context("启动管理员授权失败")?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);

    match read_result(&result_path) {
        Ok(result) if result.ok => {
            tracing::info!("Virtual display operation succeeded: {}", result.message);
            Ok(())
        }
        Ok(result) => Err(anyhow!(
            "{}{}",
            result.message,
            if result.detail.is_empty() {
                String::new()
            } else {
                format!("\n{}", tail(&result.detail, 1200))
            }
        )),
        Err(_) if is_cancelled(&stderr) || is_cancelled(&stdout) => {
            bail!("已取消管理员授权，未对系统做任何更改")
        }
        Err(_) => Err(anyhow!(
            "管理员操作没有返回结果（退出码 {:?}）{}",
            output.status.code(),
            first_line(&stderr)
                .or_else(|| first_line(&stdout))
                .map(|line| format!("：{line}"))
                .unwrap_or_default()
        )),
    }
}

fn read_result(path: &Path) -> Result<ScriptResult> {
    let text = std::fs::read_to_string(path).context("读取操作结果")?;
    let text = text.trim_start_matches('\u{feff}');
    serde_json::from_str(text).context("解析操作结果")
}

fn is_cancelled(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower.contains("cancel") || text.contains("取消") || text.contains("拒绝")
}

/// UTF-8 with BOM: Windows PowerShell 5.1 otherwise reads a script with Chinese
/// messages as ANSI and turns them into mojibake.
fn write_script(path: &Path, body: &str) -> Result<()> {
    let wrapped = format!(
        "$ErrorActionPreference = 'Stop'\r\n$ProgressPreference = 'SilentlyContinue'\r\n{body}\r\n"
    );
    let mut file = std::fs::File::create(path)
        .with_context(|| format!("写入 {}", path.display()))?;
    file.write_all(&[0xEF, 0xBB, 0xBF])?;
    file.write_all(wrapped.as_bytes())?;
    Ok(())
}

/// Single-quote a path for PowerShell: the only escape inside a literal string
/// is doubling the quote itself.
fn ps_quote(value: impl AsRef<Path>) -> String {
    value
        .as_ref()
        .to_string_lossy()
        .replace('\'', "''")
}

async fn powershell(script: &str, timeout: Duration) -> Result<std::process::Output> {
    let mut command = Command::new("powershell.exe");
    command
        .creation_flags(CREATE_NO_WINDOW)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            script,
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    match tokio::time::timeout(timeout, command.output()).await {
        Err(_) => bail!("PowerShell 在 {} 秒内没有返回", timeout.as_secs()),
        Ok(Err(e)) => Err(e).context("无法启动 PowerShell"),
        Ok(Ok(output)) => Ok(output),
    }
}

fn first_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_string)
}

fn tail(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut start = text.len() - max;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &text[start..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quoted_path_keeps_apostrophes_literal() {
        assert_eq!(ps_quote(Path::new(r"C:\O'Brien\vdd.zip")), r"C:\O''Brien\vdd.zip");
    }

    #[test]
    fn the_result_file_tolerates_a_bom() {
        let dir = std::env::temp_dir().join(format!("aerosend-vdd-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("result.json");
        std::fs::write(
            &path,
            "\u{feff}{\"ok\":true,\"message\":\"已安装\",\"detail\":\"\"}",
        )
        .unwrap();
        let result = read_result(&path).unwrap();
        assert!(result.ok);
        assert_eq!(result.message, "已安装");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_outputs_from_the_vdd_adapter_are_ours() {
        let source = CaptureSource {
            id: r"\\.\DISPLAY3".into(),
            label: "DISPLAY3".into(),
            adapter: "Virtual Display Driver".into(),
            width: 1920,
            height: 1080,
            x: 1920,
            y: 0,
            primary: false,
            rotation: 1,
            driver: "Virtual Display Driver".into(),
            virtual_display: true,
        };
        assert!(is_vdd_output(&source));
        let other = CaptureSource {
            adapter: "GameViewer Virtual Display Adapter".into(),
            driver: "GameViewer Virtual Display Adapter".into(),
            ..source
        };
        assert!(!is_vdd_output(&other));
    }

    /// A broken elevated script only surfaces after the user has accepted the
    /// UAC prompt, so the syntax is checked here instead.
    #[test]
    fn generated_powerShell_scripts_parse() {
        let scripts = [
            ("status", STATUS_SCRIPT.to_string()),
            (
                "install",
                install_body(Path::new(r"C:\vdd\pkg"), Path::new(r"C:\vdd\nefconc.exe")),
            ),
            ("enable", toggle_body(true)),
            ("disable", toggle_body(false)),
            ("uninstall", uninstall_body()),
        ];
        let dir = std::env::temp_dir().join(format!("aerosend-vdd-parse-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, body) in scripts {
            let path = dir.join(format!("{name}.ps1"));
            write_script(&path, &body).unwrap();
            let output = std::process::Command::new("powershell.exe")
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    "$e = $null; [void][System.Management.Automation.Language.Parser]::ParseFile($env:VDD_PARSE_SCRIPT, [ref]$null, [ref]$e); if ($e.Count) { $e | ForEach-Object { $_.Message }; exit 1 }",
                ])
                .env("VDD_PARSE_SCRIPT", &path)
                .output()
                .expect("PowerShell should be available to parse the generated scripts");
            assert!(
                output.status.success(),
                "{name}.ps1 did not parse: {}",
                String::from_utf8_lossy(&output.stdout)
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
