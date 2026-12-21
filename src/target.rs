use std::{
    fmt::{self, Write as _},
    path::Path,
    str::FromStr,
};

use ipnet::{IpNet, Ipv4Net};

use crate::{Error, Result, source::Source};

/// Default metric for exported route directives.
const DEFAULT_METRIC: u32 = 1;

/// Shared header note in generated route scripts.
const SCRIPT_NOTE: &str =
    "Runs one route command per prefix; prefer the chnroutes up/down API for fast batch updates.";

/// Search path used by generated Unix scripts.
const SCRIPT_PATH: &str = "/bin:/sbin:/usr/sbin:/usr/bin";

/// Busybox binary path on Android.
const ANDROID_BUSYBOX: &str = "/system/xbin/busybox";

/// The Targets for exporting scripts, like chnroutes.py do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "bin", derive(clap::ValueEnum))]
pub enum Target {
    #[cfg_attr(feature = "bin", value(name = "openvpn"))]
    OpenVpn,
    Linux,
    Mac,
    Windows,
    Android,
}

impl Target {
    /// Export config string/scripts of the target.
    ///
    /// Exported scripts invoke `route` once per prefix. Prefer [`crate::up`] and
    /// [`crate::down`] for fast batch route updates. Every generated line ends with
    /// a newline so the output can be appended directly to a config file.
    ///
    /// # Returns
    ///
    /// OpenVPN => Append the content to openvpn config file. The config may need
    /// `max-routes` set high enough for the exported route count.
    /// Others => Return two Strings representing the upscript and downscript.
    pub async fn export_str(&self, source: &Source) -> Result<(String, Option<String>)> {
        self.export_str_with_metric(source, DEFAULT_METRIC).await
    }

    /// Export config string/scripts of the target using `metric` for route
    /// directives that accept one.
    ///
    /// The metric applies to OpenVPN and Windows output.
    pub async fn export_str_with_metric(
        &self,
        source: &Source,
        metric: u32,
    ) -> Result<(String, Option<String>)> {
        // Export scripts only speak IPv4 (`route add -net ... netmask ...`),
        // so IPv6 entries are filtered out at the type level.
        let source_ips = filter_ipv4(&source.get_cn_ips().await?);
        match self {
            Self::OpenVpn => Ok((export_openvpn(&source_ips, metric), None)),
            Self::Linux => Ok(export_linux(&source_ips)),
            Self::Mac => Ok(export_mac(&source_ips)),
            Self::Windows => Ok(export_windows(&source_ips, metric)),
            Self::Android => Ok(export_android(&source_ips)),
        }
    }

    /// Write the export script as files into `dir`.
    pub async fn export_file(&self, source: &Source, dir: impl AsRef<Path>) -> Result<()> {
        let dir = dir.as_ref();
        std::fs::create_dir_all(dir)?;
        let (up, down) = self.export_str(source).await?;
        self.write_scripts(dir, &up, down.as_deref())
    }

    fn write_scripts(self, dir: &Path, up: &str, down: Option<&str>) -> Result<()> {
        match self {
            Self::OpenVpn => {
                std::fs::write(dir.join("openvpn_conf.txt"), up)?;
            },
            Self::Windows => {
                std::fs::write(dir.join("up.bat"), to_crlf(up))?;
                if let Some(down) = down {
                    std::fs::write(dir.join("down.bat"), to_crlf(down))?;
                }
            },
            Self::Linux | Self::Mac | Self::Android => {
                write_shell_script(&dir.join("up.sh"), up)?;
                if let Some(down) = down {
                    write_shell_script(&dir.join("down.sh"), down)?;
                }
            },
        }
        Ok(())
    }
}

impl FromStr for Target {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "openvpn" => Ok(Self::OpenVpn),
            "linux" => Ok(Self::Linux),
            "mac" => Ok(Self::Mac),
            "windows" => Ok(Self::Windows),
            "android" => Ok(Self::Android),
            _ => Err(Error::InvalidTarget),
        }
    }
}

/// Collect the IPv4 networks, dropping IPv6 entries.
#[must_use]
pub fn filter_ipv4(ips: &[IpNet]) -> Vec<Ipv4Net> {
    let mut out = Vec::with_capacity(ips.len());
    out.extend(ips.iter().filter_map(|net| match net {
        IpNet::V4(v4) => Some(*v4),
        IpNet::V6(_) => None,
    }));
    out
}

fn to_crlf(content: &str) -> String {
    content.replace('\n', "\r\n")
}

#[cfg(unix)]
fn write_shell_script(path: &Path, content: &str) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    std::fs::write(path, content)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
}

#[cfg(not(unix))]
fn write_shell_script(path: &Path, content: &str) -> std::io::Result<()> {
    std::fs::write(path, content)
}

fn sh_script_header(shebang: &str, set_path: bool) -> String {
    let mut header = String::with_capacity(256);
    write_line(&mut header, format_args!("{shebang}"));
    write_line(&mut header, format_args!("# {SCRIPT_NOTE}"));
    if set_path {
        write_line(&mut header, format_args!("export PATH=\"{SCRIPT_PATH}\""));
    }
    header.push('\n');
    header
}

fn bat_script_header() -> String {
    let mut header = String::with_capacity(256);
    write_line(&mut header, format_args!("@echo off"));
    write_line(&mut header, format_args!("rem {SCRIPT_NOTE}"));
    header.push('\n');
    header
}

fn write_line(out: &mut String, args: fmt::Arguments<'_>) {
    out.write_fmt(args)
        .expect("writing to a String cannot fail");
    out.push('\n');
}

fn push_route_lines(
    out: &mut String,
    ips: &[Ipv4Net],
    mut render: impl FnMut(&mut String, &Ipv4Net) -> fmt::Result,
) {
    out.reserve(ips.len() * 64 + 1);
    for ip in ips {
        render(out, ip).expect("writing to a String cannot fail");
        out.push('\n');
    }
}

fn export_openvpn(ips: &[Ipv4Net], metric: u32) -> String {
    let mut out = String::new();
    push_route_lines(&mut out, ips, |out, ip| {
        write!(
            out,
            "route {} {} net_gateway {metric}",
            ip.addr(),
            ip.netmask()
        )
    });
    out
}

fn export_linux(ips: &[Ipv4Net]) -> (String, Option<String>) {
    let mut up = sh_script_header("#!/bin/bash", true);
    up.push_str(
        r#"OLDGW=$(ip route show | awk '/^default via /{print $3; exit}')

if [ -z "$OLDGW" ]; then
    exit 0
fi

if [ ! -e /tmp/vpn_oldgw ]; then
    echo "$OLDGW" > /tmp/vpn_oldgw
fi

"#,
    );
    push_route_lines(&mut up, ips, |out, ip| {
        write!(
            out,
            "route add -net {} netmask {} gw $OLDGW",
            ip.addr(),
            ip.netmask()
        )
    });

    let mut down = sh_script_header("#!/bin/bash", true);
    push_route_lines(&mut down, ips, |out, ip| {
        write!(out, "route del -net {} netmask {}", ip.addr(), ip.netmask())
    });
    down.push_str("rm -f /tmp/vpn_oldgw\n");
    (up, Some(down))
}

fn export_mac(ips: &[Ipv4Net]) -> (String, Option<String>) {
    let mut up = sh_script_header("#!/bin/sh", true);
    up.push_str(
        r#"OLDGW=$(netstat -nr | awk '$1=="default" && $2 ~ /^[0-9]+\./ {print $2; exit}')

if [ -z "$OLDGW" ]; then
    exit 0
fi

if [ ! -e /tmp/pptp_oldgw ]; then
    echo "$OLDGW" > /tmp/pptp_oldgw
fi

dscacheutil -flushcache

route add 10.0.0.0/8 "$OLDGW"
route add 172.16.0.0/12 "$OLDGW"
route add 192.168.0.0/16 "$OLDGW"

"#,
    );
    push_route_lines(&mut up, ips, |out, ip| {
        write!(out, r#"route add {ip} "${{OLDGW}}""#)
    });

    let mut down = sh_script_header("#!/bin/sh", true);
    down.push_str(
        r#"if [ ! -e /tmp/pptp_oldgw ]; then
    exit 0
fi

OLDGW=$(cat /tmp/pptp_oldgw)

route delete 10.0.0.0/8 "$OLDGW"
route delete 172.16.0.0/12 "$OLDGW"
route delete 192.168.0.0/16 "$OLDGW"

"#,
    );
    push_route_lines(&mut down, ips, |out, ip| {
        write!(out, r"route delete {ip} ${{OLDGW}}")
    });
    down.push_str("rm -f /tmp/pptp_oldgw\n");
    (up, Some(down))
}

fn export_windows(ips: &[Ipv4Net], metric: u32) -> (String, Option<String>) {
    let mut up = bat_script_header();
    up.push_str(
        r#"for /F "tokens=3" %%a in ('route print ^| findstr "\<0.0.0.0\>"') do if not defined gw set "gw=%%a"
if not defined gw (
    echo No default gateway found.
    exit /b 1
)
echo gw=%gw%
ipconfig /flushdns

"#,
    );
    push_route_lines(&mut up, ips, |out, ip| {
        write!(
            out,
            "route add {} mask {} %gw% metric {metric}",
            ip.addr(),
            ip.netmask()
        )
    });

    let mut down = bat_script_header();
    push_route_lines(&mut down, ips, |out, ip| {
        write!(out, "route delete {}", ip.addr())
    });
    (up, Some(down))
}

fn export_android(ips: &[Ipv4Net]) -> (String, Option<String>) {
    let mut up = sh_script_header("#!/bin/sh", false);
    write!(
        &mut up,
        "OLDGW=$({ANDROID_BUSYBOX} netstat -rn | {ANDROID_BUSYBOX} awk '$1 ~ /^0\\.0\\.0\\.0/ \
         {{print $2; exit}}')\n\nif [ -z \"$OLDGW\" ]; then\n    exit 0\nfi\n\n"
    )
    .expect("writing to a String cannot fail");
    push_route_lines(&mut up, ips, |out, ip| {
        write!(
            out,
            "{ANDROID_BUSYBOX} route add -net {} netmask {} gw $OLDGW",
            ip.addr(),
            ip.netmask()
        )
    });

    let mut down = sh_script_header("#!/bin/sh", false);
    push_route_lines(&mut down, ips, |out, ip| {
        write!(
            out,
            "{ANDROID_BUSYBOX} route del -net {} netmask {}",
            ip.addr(),
            ip.netmask()
        )
    });
    (up, Some(down))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_v4() -> Vec<Ipv4Net> {
        vec![Ipv4Net::from_str("1.0.1.0/24").unwrap()]
    }

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("chnroutes-target-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn test_filter_ipv4() {
        let ips = [
            IpNet::from_str("1.0.1.0/24").unwrap(),
            IpNet::from_str("2001:250::/35").unwrap(),
        ];
        assert_eq!(filter_ipv4(&ips), sample_v4());
    }

    #[test]
    fn test_export_linux() {
        let (up, down) = export_linux(&sample_v4());
        let down = down.unwrap();
        assert!(up.starts_with("#!/bin/bash\n"));
        assert!(up.contains("OLDGW=$(ip route show | awk '/^default via /{print $3; exit}')"));
        assert!(up.contains("if [ -z \"$OLDGW\" ]; then"));
        assert!(up.contains("route add -net 1.0.1.0 netmask 255.255.255.0 gw $OLDGW\n"));
        assert!(up.ends_with('\n'));

        assert!(down.starts_with("#!/bin/bash\n"));
        assert!(!down.contains("OLDGW"));
        assert!(down.contains("route del -net 1.0.1.0 netmask 255.255.255.0\n"));
        assert!(down.ends_with("rm -f /tmp/vpn_oldgw\n"));
    }

    #[test]
    fn test_export_mac() {
        let (up, down) = export_mac(&sample_v4());
        let down = down.unwrap();
        assert!(up.starts_with("#!/bin/sh\n"));
        assert!(up.contains(
            r#"OLDGW=$(netstat -nr | awk '$1=="default" && $2 ~ /^[0-9]+\./ {print $2; exit}')"#
        ));
        assert!(up.contains("if [ -z \"$OLDGW\" ]; then"));
        assert!(up.contains("route add 10.0.0.0/8 \"$OLDGW\"\n"));
        assert!(up.contains("route add 1.0.1.0/24 \"${OLDGW}\"\n"));
        assert!(up.ends_with('\n'));

        assert!(down.starts_with("#!/bin/sh\n"));
        assert!(down.contains("OLDGW=$(cat /tmp/pptp_oldgw)\n"));
        assert!(down.contains("route delete 1.0.1.0/24 ${OLDGW}\n"));
        assert!(down.ends_with("rm -f /tmp/pptp_oldgw\n"));
    }

    #[test]
    fn test_export_windows() {
        let (up, down) = export_windows(&sample_v4(), DEFAULT_METRIC);
        let down = down.unwrap();
        assert!(up.starts_with("@echo off\n"));
        assert!(up.contains(
            r#"for /F "tokens=3" %%a in ('route print ^| findstr "\<0.0.0.0\>"') do if not defined gw set "gw=%%a""#
        ));
        assert!(!up.contains("%%*"));
        assert!(up.contains("if not defined gw ("));
        assert!(up.contains("exit /b 1"));
        assert!(up.contains("route add 1.0.1.0 mask 255.255.255.0 %gw% metric 1\n"));
        assert!(up.ends_with('\n'));

        assert!(down.starts_with("@echo off\n"));
        assert!(down.contains("route delete 1.0.1.0\n"));
        assert!(down.ends_with('\n'));
    }

    #[test]
    fn test_export_windows_custom_metric() {
        let (up, _) = export_windows(&sample_v4(), 7);
        assert!(up.contains("%gw% metric 7\n"));
    }

    #[test]
    fn test_export_android() {
        let (up, down) = export_android(&sample_v4());
        let down = down.unwrap();
        assert!(up.starts_with("#!/bin/sh\n"));
        assert!(!up.contains("alias"));
        assert!(up.contains(
            r"OLDGW=$(/system/xbin/busybox netstat -rn | /system/xbin/busybox awk '$1 ~ /^0\.0\.0\.0/ {print $2; exit}')"
        ));
        assert!(up.contains("if [ -z \"$OLDGW\" ]; then"));
        assert!(up.contains(
            "/system/xbin/busybox route add -net 1.0.1.0 netmask 255.255.255.0 gw $OLDGW\n"
        ));
        assert!(up.ends_with('\n'));

        assert!(!down.contains("alias"));
        assert!(
            down.contains("/system/xbin/busybox route del -net 1.0.1.0 netmask 255.255.255.0\n")
        );
        assert!(down.ends_with('\n'));
    }

    #[test]
    fn test_export_openvpn() {
        assert_eq!(
            export_openvpn(&sample_v4(), DEFAULT_METRIC),
            "route 1.0.1.0 255.255.255.0 net_gateway 1\n"
        );
        assert_eq!(
            export_openvpn(&sample_v4(), 5),
            "route 1.0.1.0 255.255.255.0 net_gateway 5\n"
        );
        assert_eq!(export_openvpn(&[], DEFAULT_METRIC), "");
    }

    #[test]
    fn test_write_scripts_windows() {
        let dir = temp_dir("write-windows");
        Target::Windows
            .write_scripts(&dir, "up-content\n", Some("down-content\n"))
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("up.bat")).unwrap(),
            "up-content\r\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("down.bat")).unwrap(),
            "down-content\r\n"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_write_scripts_shell() {
        let dir = temp_dir("write-shell");
        let (up, down) = export_linux(&sample_v4());
        let down = down.unwrap();
        Target::Linux.write_scripts(&dir, &up, Some(&down)).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("up.sh")).unwrap(), up);
        assert_eq!(std::fs::read_to_string(dir.join("down.sh")).unwrap(), down);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for name in ["up.sh", "down.sh"] {
                let mode = std::fs::metadata(dir.join(name))
                    .unwrap()
                    .permissions()
                    .mode();
                assert_eq!(mode & 0o777, 0o755, "{name} mode");
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_write_scripts_openvpn() {
        let dir = temp_dir("write-openvpn");
        Target::OpenVpn
            .write_scripts(&dir, "route 1.0.1.0 255.255.255.0 net_gateway 1\n", None)
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("openvpn_conf.txt")).unwrap(),
            "route 1.0.1.0 255.255.255.0 net_gateway 1\n"
        );
        assert!(!dir.join("up.sh").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    fn write_stub(dir: &Path, name: &str, body: &str) {
        use std::os::unix::fs::PermissionsExt;

        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    fn run_script(path: &Path) {
        let output = std::process::Command::new("sh").arg(path).output().unwrap();
        assert!(
            output.status.success(),
            "{} failed: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_generated_shell_scripts_parse() {
        let dir = temp_dir("shell-parse");
        let (linux_up, linux_down) = export_linux(&sample_v4());
        let (mac_up, mac_down) = export_mac(&sample_v4());
        let (android_up, android_down) = export_android(&sample_v4());
        let scripts = [
            ("linux_up.sh", linux_up),
            ("linux_down.sh", linux_down.unwrap()),
            ("mac_up.sh", mac_up),
            ("mac_down.sh", mac_down.unwrap()),
            ("android_up.sh", android_up),
            ("android_down.sh", android_down.unwrap()),
        ];
        for (name, content) in scripts {
            let path = dir.join(name);
            std::fs::write(&path, content).unwrap();
            for shell in ["sh", "bash"] {
                let output = std::process::Command::new(shell)
                    .arg("-n")
                    .arg(&path)
                    .output();
                match output {
                    Ok(output) => assert!(
                        output.status.success(),
                        "{name} ({shell}): {}",
                        String::from_utf8_lossy(&output.stderr)
                    ),
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {},
                    Err(err) => panic!("failed to run {shell}: {err}"),
                }
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn test_generated_shell_script_guards() {
        let dir = temp_dir("shell-runtime");
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let route_log = dir.join("route.log");
        let log_path = route_log.to_string_lossy();

        let host_path = std::env::var("PATH").unwrap_or_default();
        let with_stub_path = |script: &str| {
            let path_line = format!(
                "export PATH=\"{}:{host_path}:/bin:/usr/bin\"",
                bin.to_string_lossy()
            );
            if script.contains("export PATH=") {
                script.replace(&format!("export PATH=\"{SCRIPT_PATH}\""), &path_line)
            } else {
                script.replacen("#!/bin/sh\n", &format!("#!/bin/sh\n{path_line}\n"), 1)
            }
        };

        // Linux: skip non-via default routes, select the via gateway, and clean up on down.
        write_stub(
            &bin,
            "route",
            &format!("printf '%s\\n' \"$*\" >> '{log_path}'"),
        );
        let linux_up_path = dir.join("linux-up.sh");
        let linux_down_path = dir.join("linux-down.sh");
        let (linux_up, linux_down) = export_linux(&sample_v4());
        let linux_oldgw = dir.join("vpn_oldgw");
        std::fs::write(
            &linux_up_path,
            with_stub_path(&linux_up).replace("/tmp/vpn_oldgw", &linux_oldgw.to_string_lossy()),
        )
        .unwrap();
        std::fs::write(
            &linux_down_path,
            with_stub_path(linux_down.as_ref().unwrap())
                .replace("/tmp/vpn_oldgw", &linux_oldgw.to_string_lossy()),
        )
        .unwrap();

        write_stub(&bin, "ip", r"printf '%s\n' 'default dev ppp0 scope link'");
        let _ = std::fs::remove_file(&route_log);
        let _ = std::fs::remove_file(&linux_oldgw);
        run_script(&linux_up_path);
        assert!(!linux_oldgw.exists());
        assert_eq!(std::fs::read_to_string(&route_log).unwrap_or_default(), "");

        write_stub(
            &bin,
            "ip",
            r"printf '%s\n' 'default dev ppp0 scope link' 'default via 192.0.2.1 dev eth0'",
        );
        run_script(&linux_up_path);
        assert_eq!(
            std::fs::read_to_string(&linux_oldgw).unwrap().trim(),
            "192.0.2.1"
        );
        assert!(
            std::fs::read_to_string(&route_log)
                .unwrap()
                .contains("add -net 1.0.1.0 netmask 255.255.255.0 gw 192.0.2.1")
        );

        let _ = std::fs::remove_file(&route_log);
        run_script(&linux_down_path);
        assert!(!linux_oldgw.exists());
        assert!(
            std::fs::read_to_string(&route_log)
                .unwrap()
                .contains("del -net 1.0.1.0 netmask 255.255.255.0")
        );

        // macOS: ignore link-level defaults and keep only the first numeric gateway.
        write_stub(
            &bin,
            "netstat",
            r"printf '%s\n' 'default link#12 UCSI utun3'",
        );
        write_stub(&bin, "dscacheutil", ":");
        let mac_up_path = dir.join("mac-up.sh");
        let mac_down_path = dir.join("mac-down.sh");
        let (mac_up, mac_down) = export_mac(&sample_v4());
        let mac_oldgw = dir.join("pptp_oldgw");
        std::fs::write(
            &mac_up_path,
            with_stub_path(&mac_up).replace("/tmp/pptp_oldgw", &mac_oldgw.to_string_lossy()),
        )
        .unwrap();
        std::fs::write(
            &mac_down_path,
            with_stub_path(mac_down.as_ref().unwrap())
                .replace("/tmp/pptp_oldgw", &mac_oldgw.to_string_lossy()),
        )
        .unwrap();

        let _ = std::fs::remove_file(&route_log);
        let _ = std::fs::remove_file(&mac_oldgw);
        run_script(&mac_up_path);
        assert!(!mac_oldgw.exists());
        assert_eq!(std::fs::read_to_string(&route_log).unwrap_or_default(), "");

        write_stub(
            &bin,
            "netstat",
            r"printf '%s\n' 'default 192.168.1.1 UGScg en0' 'default 10.0.0.1 UGSc en0'",
        );
        run_script(&mac_up_path);
        assert_eq!(
            std::fs::read_to_string(&mac_oldgw).unwrap().trim(),
            "192.168.1.1"
        );
        assert!(
            std::fs::read_to_string(&route_log)
                .unwrap()
                .contains("add 1.0.1.0/24 192.168.1.1")
        );

        let _ = std::fs::remove_file(&route_log);
        run_script(&mac_down_path);
        assert!(!mac_oldgw.exists());
        assert!(
            std::fs::read_to_string(&route_log)
                .unwrap()
                .contains("delete 1.0.1.0/24 192.168.1.1")
        );

        // Android: call busybox directly and exit when no default gateway is reported.
        let busybox = bin.join("busybox");
        write_stub(
            &bin,
            "busybox",
            &format!(
                "cmd=\"$1\"\nshift\ncase \"$cmd\" in\n  netstat) printf '%s\\n' '0.0.0.0 \
                 192.0.2.1 0.0.0.0 UG 0 0 0 rmnet0' ;;\n  awk) exec awk \"$@\" ;;\n  route) \
                 printf '%s\\n' \"$*\" >> '{log_path}' ;;\nesac"
            ),
        );
        let android_up_path = dir.join("android-up.sh");
        let android_down_path = dir.join("android-down.sh");
        let (android_up, android_down) = export_android(&sample_v4());
        let replace_busybox = |script: &str| {
            with_stub_path(script).replace(ANDROID_BUSYBOX, &busybox.to_string_lossy())
        };
        std::fs::write(&android_up_path, replace_busybox(&android_up)).unwrap();
        std::fs::write(
            &android_down_path,
            replace_busybox(android_down.as_ref().unwrap()),
        )
        .unwrap();

        let _ = std::fs::remove_file(&route_log);
        run_script(&android_up_path);
        assert!(
            std::fs::read_to_string(&route_log)
                .unwrap()
                .contains("add -net 1.0.1.0 netmask 255.255.255.0 gw 192.0.2.1")
        );

        write_stub(
            &bin,
            "busybox",
            &format!(
                "cmd=\"$1\"\nshift\ncase \"$cmd\" in\n  netstat) printf '%s\\n' '127.0.0.1 \
                 127.0.0.1' ;;\n  awk) exec awk \"$@\" ;;\n  route) printf '%s\\n' \"$*\" >> \
                 '{log_path}' ;;\nesac"
            ),
        );
        let _ = std::fs::remove_file(&route_log);
        run_script(&android_up_path);
        assert_eq!(std::fs::read_to_string(&route_log).unwrap_or_default(), "");

        let _ = std::fs::remove_file(&route_log);
        run_script(&android_down_path);
        assert!(
            std::fs::read_to_string(&route_log)
                .unwrap()
                .contains("del -net 1.0.1.0 netmask 255.255.255.0")
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
