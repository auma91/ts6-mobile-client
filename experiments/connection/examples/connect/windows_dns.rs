//! One fixed Windows PowerShell helper per preview. No shell search, worker
//! thread, temporary file, command substitution or caller-supplied arguments.
use std::io::Read;
use ts6_session::transport::resolver::{Answer, Lookup, ServerAddress, MAX_ANSWERS};

fn request(lookup: &Lookup) -> Option<String> {
    let Lookup::Host(name) = lookup else {
        return None;
    };
    if !name.contains('.')
        || name.ends_with('.')
        || name.contains(':')
        || name.parse::<ServerAddress>().is_err()
        || name.parse::<std::net::IpAddr>().is_ok()
    {
        return None;
    }
    // A short write ending at a label boundary must never submit a prefix.
    Some(format!("{name}.\n"))
}

// At most 16 ASCII address lines plus a final success marker. Never accept
// a valid prefix of a truncated, oversized or otherwise malformed response.
const MAX_REPLY: usize = MAX_ANSWERS * (3 + 45 + 1) + 2;

fn decode(output: impl Read) -> Option<Answer> {
    let mut reply = String::new();
    output
        .take(MAX_REPLY as u64 + 1)
        .read_to_string(&mut reply)
        .ok()?;
    if reply.len() > MAX_REPLY {
        return None;
    }
    let mut ips = Vec::new();
    for line in reply.strip_suffix("\n.\n")?.split('\n') {
        if ips.len() == MAX_ANSWERS {
            return None;
        }
        let ip = match line.split_once(' ')? {
            ("1", ip) => std::net::IpAddr::V4(ip.parse().ok()?),
            ("28", ip) => std::net::IpAddr::V6(ip.parse().ok()?),
            _ => return None,
        };
        ips.push(ip);
    }
    Some(Answer::Addresses(ips))
}

#[cfg(windows)]
pub(super) use platform::prepare;

#[cfg(windows)]
mod platform {
    use super::{decode, request};
    use std::{
        fs,
        io::Write,
        os::windows::process::CommandExt,
        path::Path,
        process::{Child, Command, Stdio},
        task::Poll,
    };
    use ts6_session::transport::resolver::{Answer, DnsError, PlatformDns, Query};

    // Stream through the limit before emitting anything. Fail the entire set
    // on aliases, other owners, non-answer sections or non-address records.
    const SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
$PSModuleAutoLoadingPreference = 'None'
$ProgressPreference = 'SilentlyContinue'
try {
    if ($PSHOME -ne ([Environment]::SystemDirectory + '\WindowsPowerShell\v1.0')) { exit 1 }
    $module = $PSHOME + '\Modules\DnsClient\DnsClient.psd1'
    Import-Module -Name $module -ErrorAction Stop
    $line = [Console]::In.ReadToEnd()
    if (!$line.EndsWith('.' + [char]10, [StringComparison]::Ordinal)) { exit 1 }
    $fqdn = $line.Substring(0, $line.Length - 1)
    $count = 0
    $reply = ''
    DnsClient\Resolve-DnsName -Name $fqdn -Type A_AAAA -DnsOnly -NoHostsFile -QuickTimeout -ErrorAction Stop |
        ForEach-Object {
            $count++
            $owner = [string]$_.Name
            if (!$owner.EndsWith('.')) { $owner += '.' }
            $type = [int]$_.Type
            if ($count -gt 16 -or [int]$_.Section -ne 1 -or
                ![string]::Equals($owner, $fqdn, [StringComparison]::OrdinalIgnoreCase) -or
                ($type -ne 1 -and $type -ne 28)) { throw }
            $ip = [string]$_.IPAddress
            if ($ip.Length -gt 45 -or $ip -cnotmatch '^[0-9A-Fa-f:.]+$') { throw }
            $reply += [string]$type + ' ' + $ip + [char]10
        }
    if (!$count) { exit 1 }
    [Console]::Out.Write($reply + '.' + [char]10)
    exit 0
} catch { exit 1 }
"#;

    // Resolve the kernel's SystemRoot link, never PATH, SystemRoot from the
    // environment, or a guessed installation drive. Require a local DOS path.
    pub(crate) fn prepare() -> Result<WindowsDns, DnsError> {
        let root = fs::canonicalize(r"\\?\GLOBALROOT\SystemRoot").map_err(|_| DnsError)?;
        let dos = root
            .to_str()
            .and_then(|s| s.strip_prefix(r"\\?\"))
            .ok_or(DnsError)?;
        if !dos.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
            || !dos[1..].eq_ignore_ascii_case(r":\Windows")
        {
            return Err(DnsError);
        }
        let relative = r"System32\WindowsPowerShell\v1.0";
        let home = Path::new(dos).join(relative);
        for file in ["powershell.exe", r"Modules\DnsClient\DnsClient.psd1"] {
            let actual = fs::canonicalize(home.join(file)).map_err(|_| DnsError)?;
            let expected = root.join(relative).join(file);
            if !actual
                .as_os_str()
                .eq_ignore_ascii_case(expected.as_os_str())
            {
                return Err(DnsError);
            }
        }
        let child = Command::new(home.join("powershell.exe"))
            .current_dir(&home)
            .env_clear()
            .env("SystemRoot", dos)
            .env("windir", dos)
            .env("PSModulePath", home.join("Modules"))
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                SCRIPT,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| DnsError)?;
        Ok(WindowsDns(Some(Helper(child))))
    }

    struct Helper(Child);

    impl Drop for Helper {
        fn drop(&mut self) {
            // try_wait reaps a finished process. All other paths, including
            // submission failure and timeout, must terminate and wait here.
            if !matches!(self.0.try_wait(), Ok(Some(_))) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
    }

    pub(crate) struct WindowsDns(Option<Helper>);

    pub(crate) struct Handle {
        helper: Helper,
        tag: Option<Query>,
    }

    impl PlatformDns for WindowsDns {
        type Handle = Handle;

        fn start(&mut self, query: &Query) -> Result<Handle, DnsError> {
            let mut helper = self.0.take().ok_or(DnsError)?;
            let line = request(&query.lookup).ok_or(DnsError)?;
            // A single bounded message fits in the fresh, empty pipe. Closing
            // it supplies EOF. No port, endpoint argument or script expansion.
            helper
                .0
                .stdin
                .take()
                .ok_or(DnsError)?
                .write_all(line.as_bytes())
                .map_err(|_| DnsError)?;
            Ok(Handle {
                helper,
                tag: Some(query.clone()),
            })
        }

        fn poll(&mut self, handle: &mut Handle) -> Poll<(Query, Answer)> {
            let Some(tag) = handle.tag.take() else {
                return Poll::Pending;
            };
            let child = &mut handle.helper.0;
            let answer = match child.try_wait() {
                Ok(None) => {
                    handle.tag = Some(tag);
                    return Poll::Pending;
                }
                // The sole writer has exited. Never read a live child's pipe.
                Ok(Some(status)) if status.success() => child.stdout.take().and_then(decode),
                _ => None,
            };
            Poll::Ready((tag, answer.unwrap_or(Answer::Failed)))
        }

        fn draw(&mut self, _: u32) -> u32 {
            // This provider cannot start SRV.
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_exact_rooted_name_goes_to_stdin() {
        assert_eq!(
            request(&Lookup::Host("Voice.example".into())).as_deref(),
            Some("Voice.example.\n")
        );
        assert!(request(&Lookup::Ts3UdpSrv("_ts3._udp.voice.example".into())).is_none());
        for name in [
            "alias",
            "voice.example.",
            "a.b:1",
            "127.1",
            "192.0.2.1",
            "a.b\n",
            "a.$b",
        ] {
            assert!(request(&Lookup::Host(name.into())).is_none());
        }
    }

    #[test]
    fn requires_a_complete_bounded_address_set() {
        let reply = "28 2001:db8::1\n1 192.0.2.2\n.\n";
        let Some(Answer::Addresses(ips)) = decode(reply.as_bytes()) else {
            panic!()
        };
        assert_eq!(ips.len(), 2);
        assert!(ips[0].is_ipv6() && ips[1].is_ipv4());
        for bad in [
            "",
            ".\n",
            "1 192.0.2.1\n",
            "1 192.0.2.1\n.\nextra",
            "1 ::1\n.\n",
            "28 192.0.2.2\n.\n",
            "5 alias.example\n.\n",
            "1 192.0.2.1\n1 bad\n.\n",
        ] {
            assert!(decode(bad.as_bytes()).is_none());
        }
        let many = "1 192.0.2.1\n".repeat(MAX_ANSWERS + 1) + ".\n";
        assert!(decode(many.as_bytes()).is_none());
        let mut long = std::io::Cursor::new([b'x'; MAX_REPLY + 12]);
        assert!(decode(&mut long).is_none());
        assert_eq!(long.position(), MAX_REPLY as u64 + 1);
    }
}
