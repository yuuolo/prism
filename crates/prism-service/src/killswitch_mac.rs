//! macOS kill switch: pf rules in the `com.apple/100.PrismKillSwitch` anchor.
//!
//! While it is on, traffic may only leave through loopback, Prism's utun,
//! the cores' own TCP/UDP sockets (the service runs them with the
//! `_prismcore` group, which pf matches), DHCP, the subnets of the attached
//! interfaces and link-local/multicast. DNS (port 53) to anywhere else,
//! the router included, is blocked. The name sorts first under `com.apple`,
//! so no other anchor's `pass quick` is evaluated before it.
//!
//! pf has no rule that lives and dies with a process, unlike a WFP dynamic
//! session. So the service records that the switch is on (with the boot
//! time): restarted within the same boot it rebuilds the rules, after a
//! reboot it clears them. A graceful stop always clears them.

use std::ffi::{CStr, CString};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};

pub const ANCHOR: &str = "com.apple/100.PrismKillSwitch";
/// The group the cores run with; pf lets its sockets out.
pub const GROUP: &str = "_prismcore";
const PFCTL: &str = "/sbin/pfctl";
/// The addresses the cores give their TUN (same as the Windows kill switch).
const TUN_V4: [Ipv4Addr; 2] = [Ipv4Addr::new(172, 19, 0, 1), Ipv4Addr::new(198, 18, 0, 1)];
const TUN_V6: Ipv6Addr = Ipv6Addr::new(0xfdfe, 0xdcba, 0x9876, 0, 0, 0, 0, 1);

/// The interfaces the rules name: Prism's utun and the physical uplinks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Links {
    pub tun: Option<String>,
    pub uplinks: Vec<String>,
}

/// The anchor's rules. `quick` everywhere: the first match decides.
pub fn rules(gid: u32, links: &Links) -> String {
    let mut r = vec!["pass out quick on lo0 all no state".to_string()];
    if let Some(tun) = &links.tun {
        r.push(format!("pass out quick on {tun} all no state"));
    }
    r.push(format!("pass out quick proto {{ tcp, udp }} from any to any group {gid} flags any keep state"));
    r.push("block drop out quick proto { tcp, udp } from any to any port 53".into());
    r.push("pass out quick proto udp from any port 68 to any port 67 keep state".into());
    r.push("pass out quick inet6 proto udp from any port 546 to any port 547 keep state".into());
    for uplink in &links.uplinks {
        r.push(format!("pass out quick to ({uplink}:network) flags any keep state"));
    }
    r.push("pass out quick inet to { 169.254.0.0/16, 224.0.0.0/24, 239.255.255.250, 255.255.255.255 } flags any keep state".into());
    r.push("pass out quick inet6 to { fe80::/10, ff02::/16 } flags any keep state".into());
    r.push("block drop out quick all".into());
    r.join("\n") + "\n"
}

/// Interfaces that are up, with their addresses.
fn interfaces() -> Vec<(String, IpAddr)> {
    let mut out = Vec::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return out;
    }
    let mut p = head;
    while !p.is_null() {
        let ifa = unsafe { &*p };
        p = ifa.ifa_next;
        if ifa.ifa_addr.is_null() || ifa.ifa_flags & libc::IFF_UP as u32 == 0 {
            continue;
        }
        let name = unsafe { CStr::from_ptr(ifa.ifa_name) }.to_string_lossy().into_owned();
        let addr = match unsafe { (*ifa.ifa_addr).sa_family } as i32 {
            libc::AF_INET => {
                let sa = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
                IpAddr::V4(Ipv4Addr::from(u32::from_be(sa.sin_addr.s_addr)))
            }
            libc::AF_INET6 => {
                let sa = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in6) };
                IpAddr::V6(Ipv6Addr::from(sa.sin6_addr.s6_addr))
            }
            _ => continue,
        };
        out.push((name, addr));
    }
    unsafe { libc::freeifaddrs(head) };
    out
}

/// Picks Prism's utun (by its address, so another VPN's utun isn't let
/// through) and the uplinks (`en*`: Wi-Fi, Ethernet, USB tethering).
pub fn links_from(ifaces: &[(String, IpAddr)]) -> Links {
    let mut links = Links::default();
    for (name, addr) in ifaces {
        let ours = match addr {
            IpAddr::V4(a) => TUN_V4.contains(a),
            IpAddr::V6(a) => *a == TUN_V6,
        };
        if name.starts_with("utun") && ours {
            links.tun.get_or_insert_with(|| name.clone());
        } else if name.starts_with("en") && name[2..].chars().all(|c| c.is_ascii_digit()) && !links.uplinks.contains(name) {
            links.uplinks.push(name.clone());
        }
    }
    links.uplinks.sort();
    links
}

fn pfctl(args: &[&str], input: Option<&str>) -> Result<(String, String)> {
    use std::io::Write;
    let mut child = Command::new(PFCTL)
        .args(args)
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("run pfctl")?;
    if let Some(text) = input {
        child.stdin.take().unwrap().write_all(text.as_bytes())?;
    }
    let out = child.wait_with_output()?;
    let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned());
    if !out.status.success() {
        bail!("pfctl {}: {}", args.join(" "), stderr.trim());
    }
    Ok((stdout, stderr))
}

/// `pfctl -E` output carries the reference token: "Token : 1234".
pub fn parse_token(text: &str) -> Option<String> {
    text.lines().find_map(|l| l.trim().strip_prefix("Token :").map(|t| t.trim().to_string())).filter(|t| !t.is_empty() && t.chars().all(|c| c.is_ascii_digit()))
}

/// The main ruleset still evaluates `com.apple/*` (something that replaced
/// it, Internet Sharing or a VPN, may have dropped it).
fn anchor_point_present() -> bool {
    pfctl(&["-sr"], None).is_ok_and(|(out, _)| out.lines().any(|l| l.trim_start().starts_with("anchor \"com.apple/*\"")))
}

fn pf_enabled() -> bool {
    pfctl(&["-s", "info"], None).is_ok_and(|(out, _)| out.lines().any(|l| l.starts_with("Status: Enabled")))
}

fn enable_pf() -> Result<String> {
    let (out, err) = pfctl(&["-E"], None)?;
    parse_token(&format!("{out}\n{err}")).context("pfctl -E gave no token")
}

fn release(token: &str) {
    let _ = pfctl(&["-X", token], None);
}

/// The anchor's rules as pf lists them.
fn loaded() -> Result<String> {
    Ok(pfctl(&["-a", ANCHOR, "-sr"], None)?.0)
}

/// Removes every rule from the anchor.
pub fn flush() -> Result<()> {
    pfctl(&["-a", ANCHOR, "-F", "all"], None).map(|_| ())
}

pub fn anchor_empty() -> bool {
    loaded().is_ok_and(|r| r.trim().is_empty())
}

/// The core group's id, if the group exists.
pub fn core_gid() -> Option<u32> {
    let name = CString::new(GROUP).ok()?;
    let g = unsafe { libc::getgrnam(name.as_ptr()) };
    (!g.is_null()).then(|| unsafe { (*g).gr_gid })
}

fn dscl(args: &[&str]) -> Result<()> {
    let ok = Command::new("/usr/bin/dscl").arg(".").args(args).stdout(Stdio::null()).status()?.success();
    ensure!(ok, "dscl {} failed", args.join(" "));
    Ok(())
}

/// Creates the core group with a free system gid (installer, as root).
pub fn ensure_group() -> Result<u32> {
    if let Some(gid) = core_gid() {
        return Ok(gid);
    }
    let gid = (400..500).find(|g| unsafe { libc::getgrgid(*g) }.is_null()).context("no free system group id in 400-499")?;
    let path = format!("/Groups/{GROUP}");
    dscl(&["-create", &path])?;
    dscl(&["-create", &path, "PrimaryGroupID", &gid.to_string()])?;
    dscl(&["-create", &path, "RealName", "Prism proxy cores"])?;
    dscl(&["-create", &path, "Password", "*"])?;
    let _ = Command::new("/usr/bin/dscacheutil").arg("-flushcache").status();
    ensure!(core_gid() == Some(gid), "group {GROUP} was not created");
    Ok(gid)
}

pub fn delete_group() {
    if core_gid().is_some() {
        let _ = dscl(&["-delete", &format!("/Groups/{GROUP}")]);
        let _ = Command::new("/usr/bin/dscacheutil").arg("-flushcache").status();
    }
}

fn boot_time() -> u64 {
    let mut tv = libc::timeval { tv_sec: 0, tv_usec: 0 };
    let mut len = std::mem::size_of::<libc::timeval>();
    let name = CString::new("kern.boottime").unwrap();
    let r = unsafe { libc::sysctlbyname(name.as_ptr(), &mut tv as *mut _ as *mut _, &mut len, std::ptr::null_mut(), 0) };
    if r == 0 { tv.tv_sec as u64 } else { 0 }
}

/// What the service records while the switch is on.
#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct Saved {
    boot: u64,
    token: String,
}

fn read_saved(file: &Path) -> Option<Saved> {
    serde_json::from_slice(&std::fs::read(file).ok()?).ok()
}

fn write_saved(file: &Path, saved: &Saved) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = file.with_extension("tmp");
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
    f.write_all(&serde_json::to_vec(saved)?)?;
    f.sync_all()?;
    std::fs::rename(&tmp, file)?;
    Ok(())
}

/// Kill switch rules while this value lives; dropping it lifts them.
pub struct KillSwitch {
    file: PathBuf,
    gid: u32,
    token: String,
    links: Links,
    /// `pfctl -sr` of the anchor right after loading, to spot changes.
    expected: String,
    error: Option<String>,
}

impl KillSwitch {
    /// Turns the rules on. `file` records that they are on.
    pub fn enable(file: &Path) -> Result<Self> {
        let gid = core_gid().with_context(|| format!("系统里没有 {GROUP} 组，请在 Prism 中更新 TUN 服务"))?;
        ensure!(anchor_point_present(), "pf 主规则集里没有 com.apple/* 挂载点（可能被其他软件替换），无法启用断网保护");
        let token = enable_pf().context("启用 pf 失败")?;
        // Recorded before the rules load: a crash right after still clears them.
        let mut ks = KillSwitch { file: file.into(), gid, token, links: Links::default(), expected: String::new(), error: None };
        write_saved(file, &Saved { boot: boot_time(), token: ks.token.clone() })?;
        ks.apply(links_from(&interfaces()))?;
        Ok(ks)
    }

    /// Loads the rules for `links`; they count as applied only once loaded,
    /// so a failed load is retried on the next tick.
    fn apply(&mut self, links: Links) -> Result<()> {
        pfctl(&["-a", ANCHOR, "-f", "-"], Some(&rules(self.gid, &links)))?;
        self.expected = loaded()?;
        self.links = links;
        Ok(())
    }

    /// Every second: follows interface changes and keeps pf on. With
    /// `verify`, also checks pf still evaluates our rules, repairing what it
    /// can. Returns the new error state when it changed.
    pub fn tick(&mut self, verify: bool) -> Option<Option<String>> {
        let links = links_from(&interfaces());
        let mut result = if links != self.links { self.apply(links) } else { Ok(()) };
        if result.is_ok() {
            result = self.keep_enabled();
        }
        if verify && result.is_ok() {
            result = self.repair();
        }
        let error = result.err().map(|e| format!("{e:#}"));
        (error != self.error).then(|| {
            self.error = error.clone();
            error
        })
    }

    fn keep_enabled(&mut self) -> Result<()> {
        if !pf_enabled() {
            // Someone ran `pfctl -d`, which ignores references: take a new one.
            let old = std::mem::replace(&mut self.token, enable_pf()?);
            release(&old);
            write_saved(&self.file, &Saved { boot: boot_time(), token: self.token.clone() })?;
        }
        Ok(())
    }

    fn repair(&mut self) -> Result<()> {
        ensure!(anchor_point_present(), "pf 主规则集里的 com.apple/* 挂载点不见了（可能被其他软件替换），断网保护失效");
        if loaded()? != self.expected {
            self.apply(self.links.clone())?;
        }
        Ok(())
    }

    pub fn error(&self) -> Option<String> {
        self.error.clone()
    }
}

impl Drop for KillSwitch {
    /// If the rules won't flush they stay on, and so do pf and the record
    /// (the caller checks [`anchor_empty`] and reports it).
    fn drop(&mut self) {
        if flush().is_ok() {
            release(&self.token);
            let _ = std::fs::remove_file(&self.file);
        }
    }
}

/// At service start. Restarted within the same boot (it crashed or was
/// killed) with the switch on: the rules come back. Otherwise whatever is
/// left over is cleared.
pub fn restore(file: &Path) -> Result<Option<KillSwitch>> {
    let saved = read_saved(file);
    match saved {
        Some(old) if old.boot == boot_time() && old.boot != 0 => {
            let ks = KillSwitch::enable(file)?;
            release(&old.token);
            Ok(Some(ks))
        }
        _ => {
            clear(file);
            Ok(None)
        }
    }
}

/// Lifts the rules and the recorded reference, whatever state they're in.
pub fn clear(file: &Path) {
    let _ = flush();
    if let Some(old) = read_saved(file) {
        if old.boot == boot_time() {
            release(&old.token);
        }
    }
    let _ = std::fs::remove_file(file);
}

/// For error messages: how to lift the rules by hand.
pub fn manual_recovery() -> String {
    format!("sudo pfctl -a {ANCHOR} -F all")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn rules_order_and_content() {
        let links = Links { tun: Some("utun4".into()), uplinks: vec!["en0".into(), "en7".into()] };
        let text = rules(401, &links);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "pass out quick on lo0 all no state");
        assert_eq!(lines[1], "pass out quick on utun4 all no state");
        assert_eq!(lines[2], "pass out quick proto { tcp, udp } from any to any group 401 flags any keep state");
        // DNS is blocked before any LAN pass, after the TUN and the cores.
        assert_eq!(lines[3], "block drop out quick proto { tcp, udp } from any to any port 53");
        let lan = lines.iter().position(|l| l.contains("(en0:network)")).unwrap();
        assert!(lan > 3 && lines[lan + 1].contains("(en7:network)"));
        assert_eq!(*lines.last().unwrap(), "block drop out quick all");
        // No rule passes by the TUN's source address (it can be bound and sent out en0).
        assert!(!text.contains("172.19.0.1") && !text.contains("198.18.0.1"));
        // No private range beyond the attached subnets.
        assert!(!text.contains("10.0.0.0/8") && !text.contains("172.16.0.0/12") && !text.contains("fc00::/7"));
    }

    #[test]
    fn rules_without_tun_block_everything_else() {
        let text = rules(401, &Links::default());
        assert!(!text.contains("utun"));
        assert!(!text.contains(":network"));
        assert!(text.ends_with("block drop out quick all\n"));
    }

    #[test]
    fn picks_our_utun_and_the_uplinks() {
        let ifaces = vec![
            ("lo0".to_string(), ip("127.0.0.1")),
            ("en0".to_string(), ip("192.168.1.5")),
            ("en0".to_string(), ip("fe80::1")),
            ("utun0".to_string(), ip("fe80::2")),          // system utun
            ("utun3".to_string(), ip("100.64.0.7")),       // another VPN
            ("utun5".to_string(), ip("fdfe:dcba:9876::1")), // Prism (IPv6 first)
            ("utun5".to_string(), ip("172.19.0.1")),
            ("en11".to_string(), ip("10.0.0.2")),
            ("bridge0".to_string(), ip("169.254.3.3")),
            ("awdl0".to_string(), ip("fe80::3")),
            ("enx".to_string(), ip("10.1.1.1")),
        ];
        let l = links_from(&ifaces);
        assert_eq!(l.tun.as_deref(), Some("utun5"));
        assert_eq!(l.uplinks, vec!["en0".to_string(), "en11".to_string()]);
        let mihomo = links_from(&[("utun7".to_string(), ip("198.18.0.1"))]);
        assert_eq!(mihomo.tun.as_deref(), Some("utun7"));
    }

    #[test]
    fn token_from_pfctl_output() {
        assert_eq!(parse_token("No ALTQ support in kernel\npf enabled\nToken : 18446744073\n").as_deref(), Some("18446744073"));
        assert_eq!(parse_token("pf already enabled\n\nToken : 42"), Some("42".into()));
        assert_eq!(parse_token("pf enabled\n"), None);
        assert_eq!(parse_token("Token : ;rm -rf /"), None);
    }

    #[test]
    fn saved_state_round_trip() {
        let dir = std::env::temp_dir().join(format!("prism-ks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("killswitch.json");
        let s = Saved { boot: 123, token: "77".into() };
        write_saved(&file, &s).unwrap();
        assert_eq!(read_saved(&file), Some(s));
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        std::fs::write(&file, b"not json").unwrap();
        assert_eq!(read_saved(&file), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn boot_time_is_known() {
        assert!(boot_time() > 1_500_000_000);
    }

    /// Only parses (pfctl -n), loads nothing.
    #[test]
    fn pf_accepts_the_rules() {
        let links = Links { tun: Some("utun4".into()), uplinks: vec!["en0".into()] };
        let mut child = Command::new(PFCTL).args(["-n", "-f", "-"]).stdin(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        use std::io::Write;
        child.stdin.take().unwrap().write_all(rules(20, &links).as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && !err.contains("syntax error"), "{err}");
    }
}
