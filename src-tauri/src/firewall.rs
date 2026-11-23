//! Windows Defender Firewall rule for LAN discovery.
//!
//! mDNS browsing is an outbound multicast query followed by an answer that also
//! arrives as multicast, which Windows does not track as a reply to the query.
//! With no inbound allow rule for this exe the answer is dropped, so a fresh
//! install on another machine sees every receiver on the LAN as absent and the
//! device page reads 正在扫描 forever - while a dev box that once answered the
//! allow prompt works. SSDP for the DLNA renderers has the same shape (UDP 1900).
//!
//! AeroSend installs per-user, so the installer never runs elevated and cannot
//! create the rule itself.

/// ASCII on purpose: `netsh` takes its arguments through the console codepage,
/// and a Chinese rule name does not survive that round trip.
pub const RULE_NAME: &str = "AeroSend LAN Discovery";

/// The `netsh` arguments that open inbound LAN discovery for this executable.
///
/// Built separately from the call so the exact rule text is testable: a rule
/// that silently misses `dir=in` looks like a rule and fixes nothing.
pub fn add_rule_params(exe: &str) -> String {
    format!(
        "advfirewall firewall add rule name=\"{RULE_NAME}\" dir=in action=allow \
         program=\"{exe}\" enable=yes profile=any"
    )
}

/// `netsh` is a console program and AeroSend is not: without this flag every
/// status check flashes a terminal window.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(windows)]
mod imp {
    use super::{CREATE_NO_WINDOW, RULE_NAME};
    use std::process::Command;
    use std::thread::sleep;
    use std::time::Duration;

    use windows::core::HSTRING;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

    /// ShellExecuteW hands back a Win32 error number when it refused, and
    /// `ERROR_CANCELLED` is the user pressing No on the UAC prompt.
    const ERROR_CANCELLED: isize = 1223;

    /// `netsh` exits non-zero when no rule matches, which is exactly the
    /// not-allowed case. Reading the rule store needs no elevation.
    pub fn is_allowed() -> bool {
        use std::os::windows::process::CommandExt;
        Command::new("netsh")
            .args([
                "advfirewall",
                "firewall",
                "show",
                "rule",
                &format!("name={RULE_NAME}"),
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false)
    }

    /// Asks for elevation and then confirms the rule really appeared.
    ///
    /// The exit code of an elevated `netsh` cannot be read back here - only
    /// `ShellExecuteEx` returns a process handle, and the `windows` build this
    /// crate pins does not expose it - so the rule store is the proof. It is also
    /// the proof a user cares about: the question is whether discovery can hear
    /// answers now, not whether a command happened to exit 0.
    pub fn allow() -> Result<(), String> {
        let exe = std::env::current_exe().map_err(|error| format!("无法定位程序路径：{error}"))?;
        let params = super::add_rule_params(&exe.to_string_lossy());
        let verb = HSTRING::from("runas");
        let file = HSTRING::from("netsh.exe");
        let params = HSTRING::from(params);

        let returned = unsafe {
            ShellExecuteW(
                None,
                &verb,
                &file,
                &params,
                None,
                // A hidden window: a console that flashes for half a second is
                // how this used to look on every scan.
                SW_HIDE,
            )
        };
        let code = returned.0 as isize;
        if code == ERROR_CANCELLED {
            return Err("已取消管理员授权，放行规则没有添加".to_string());
        }
        if code <= 32 {
            return Err(format!("无法请求管理员权限（ShellExecute 返回 {code}）"));
        }

        for _ in 0..20 {
            if is_allowed() {
                return Ok(());
            }
            sleep(Duration::from_millis(500));
        }
        Err("授权完成，但没有读到这条放行规则".to_string())
    }
}

#[cfg(not(windows))]
mod imp {
    /// Non-Windows builds have no firewall store to read and nothing to open.
    pub fn is_allowed() -> bool {
        true
    }

    pub fn allow() -> Result<(), String> {
        Ok(())
    }
}

pub fn is_allowed() -> bool {
    imp::is_allowed()
}

pub fn allow() -> Result<(), String> {
    imp::allow()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rule_opens_inbound_traffic_for_this_program_on_every_profile() {
        let params = add_rule_params(r"C:\Users\me\AppData\Local\AeroSend\aerosend.exe");
        assert!(params.contains("dir=in"), "{params}");
        assert!(params.contains("action=allow"), "{params}");
        assert!(params.contains("profile=any"), "{params}");
        // The path arrives quoted: it carries a space in the per-user profile.
        assert!(
            params.contains("program=\"C:\\Users\\me\\AppData\\Local\\AeroSend\\aerosend.exe\""),
            "{params}"
        );
    }

    #[test]
    fn the_rule_name_survives_the_console_codepage() {
        assert!(
            RULE_NAME
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b' '),
            "netsh reads its arguments through the OEM codepage: {RULE_NAME}"
        );
    }
}
