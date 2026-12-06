//! The provision script of the VM. Lima runs it as root at each start of
//! the VM, so each step can run again without a change.

use super::quote::sh_quote;
use super::{AGENT_USER, VmError, VmSpec};

/// The release page of `bd`. `{v}` is the version without the `v`.
const BD_RELEASE_BASE: &str = "https://github.com/gastownhall/beads/releases/download/v{v}";

/// The `bd` release for Linux on arm64 of one version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BdRelease {
    /// The version, `<major>.<minor>.<patch>`.
    pub version: String,
    /// The archive name, for example `beads_1.3.4_linux_arm64.tar.gz`.
    pub archive: String,
    /// The URL of the archive.
    pub url: String,
    /// The URL of `checksums.txt` of the release.
    pub checksums_url: String,
}

impl BdRelease {
    /// The release of the version of `bd version --json` on the host. The
    /// release uses only the major, minor and patch numbers, so a
    /// pre-release suffix such as `-rc1` goes away, and only digits and
    /// dots go into the URL and the script.
    pub fn linux_arm64(host_version: &str) -> Result<Self, VmError> {
        let version = semver(host_version)
            .map(|(major, minor, patch)| format!("{major}.{minor}.{patch}"))
            .ok_or_else(|| VmError::BdVersion(host_version.to_owned()))?;
        let base = BD_RELEASE_BASE.replace("{v}", &version);
        let archive = format!("beads_{version}_linux_arm64.tar.gz");
        Ok(Self {
            url: format!("{base}/{archive}"),
            checksums_url: format!("{base}/checksums.txt"),
            archive,
            version,
        })
    }
}

/// `1.3.4`, `v1.3.4` and `1.3.4-rc1` give `(1, 3, 4)`. A version needs three
/// numbers.
fn semver(version: &str) -> Option<(u32, u32, u32)> {
    let core = version.trim().trim_start_matches('v');
    let core = core.split(['-', '+']).next()?;
    let mut parts = core.split('.').map(str::parse::<u32>);
    let major = parts.next()?.ok()?;
    let minor = parts.next()?.ok()?;
    let patch = parts.next()?.ok()?;
    parts.next().is_none().then_some((major, minor, patch))
}

/// The Ubuntu packages of the VM. `bubblewrap` and `socat` are the sandbox
/// programs of Claude Code on Linux. `build-essential` has the linker of
/// Rust.
const PACKAGES: &[&str] = &[
    "git",
    "curl",
    "ca-certificates",
    "bubblewrap",
    "socat",
    "nftables",
    "build-essential",
];

/// The provision script of `bdm`. It runs as root. The values of `spec`
/// are in single quotes, and the host ports are numbers.
pub fn provision_script(spec: &VmSpec<'_>) -> String {
    let user = AGENT_USER;
    let bd = spec.bd;
    let mut out = String::new();
    let mut line = |text: &str| {
        out.push_str(text);
        out.push('\n');
    };
    line("#!/bin/bash");
    line("# The provision script of the Lima VM of the bead agents. bdm vm init");
    line("# wrote it. Lima runs it as root at each start of the VM.");
    line("set -euo pipefail");
    line("export DEBIAN_FRONTEND=noninteractive");
    line("");
    line(&format!("agent_key={}", sh_quote(spec.public_key)));
    line(&format!("bd_version={}", sh_quote(&bd.version)));
    line(&format!("bd_archive={}", sh_quote(&bd.archive)));
    line(&format!("bd_url={}", sh_quote(&bd.url)));
    line(&format!("bd_checksums_url={}", sh_quote(&bd.checksums_url)));
    line("");
    line("# 1. The packages.");
    line(&format!("packages=({})", PACKAGES.join(" ")));
    line("missing=()");
    line("for package in \"${packages[@]}\"; do");
    line("  status=\"$(dpkg-query -W -f='${Status}' \"$package\" 2>/dev/null || true)\"");
    line("  if [ \"$status\" != \"install ok installed\" ]; then missing+=(\"$package\"); fi");
    line("done");
    line("if [ \"${#missing[@]}\" -gt 0 ]; then");
    line("  apt-get update");
    line("  apt-get install -y --no-install-recommends \"${missing[@]}\"");
    line("fi");
    line("");
    line("# 2. The firewall. Root owns it. It drops each new connection to the");
    line("# host (host.lima.internal) and to the gateway, except DNS and the");
    line("# allowed host ports. The DNS server of Lima can be at the gateway.");
    line("host_addrs=\"$(getent ahostsv4 host.lima.internal | awk '{print $1}' || true)\"");
    line("gateway=\"$(ip -4 route show default | awk 'NR == 1 {print $3}' || true)\"");
    line("addrs=\"\"");
    line("for addr in $host_addrs $gateway; do");
    line(
        "  if [[ \"$addr\" =~ ^[0-9]+(\\.[0-9]+){3}$ ]] && [[ \", $addrs, \" != *\", $addr, \"* ]]; then",
    );
    line("    addrs=\"${addrs:+$addrs, }$addr\"");
    line("  fi");
    line("done");
    line("if [ -z \"$addrs\" ]; then");
    line("  echo 'bdm provision: cannot find the address of the host and of the gateway' >&2");
    line("  exit 1");
    line("fi");
    line("cat > /etc/nftables.conf <<EOF");
    line("#!/usr/sbin/nft -f");
    line("# The firewall of the bead agents. The provision script of bdm writes it.");
    line("table inet bdm_agent");
    line("delete table inet bdm_agent");
    line("table inet bdm_agent {");
    line("  set host {");
    line("    type ipv4_addr");
    line("    elements = { $addrs }");
    line("  }");
    line("  chain output {");
    line("    type filter hook output priority filter; policy accept;");
    line("    ct state established,related accept");
    line("    ip daddr @host meta l4proto { tcp, udp } th dport 53 accept");
    if !spec.host_ports.is_empty() {
        let ports: Vec<String> = spec.host_ports.iter().map(u16::to_string).collect();
        line(&format!(
            "    ip daddr @host tcp dport {{ {} }} accept",
            ports.join(", ")
        ));
    }
    line("    ip daddr @host drop");
    line("  }");
    line("}");
    line("EOF");
    line("chmod 644 /etc/nftables.conf");
    line("nft -f /etc/nftables.conf");
    line("systemctl enable nftables.service");
    line("");
    line(&format!(
        "# 3. The user {user}: no password, no sudo, a private home directory."
    ));
    line(&format!("if ! id -u {user} >/dev/null 2>&1; then"));
    line(&format!(
        "  useradd --create-home --shell /bin/bash --user-group {user}"
    ));
    line("fi");
    line(&format!("usermod --lock {user}"));
    line("for group in sudo admin wheel; do");
    line(&format!(
        "  if [[ \" $(id -nG {user}) \" == *\" $group \"* ]]; then gpasswd --delete {user} \"$group\"; fi"
    ));
    line("done");
    line(&format!("chmod 700 /home/{user}"));
    line("");
    line(&format!(
        "# 4. The ssh login of {user}. Root owns the key file, so {user} cannot add keys."
    ));
    line("install -d -m 755 -o root -g root /etc/bdm");
    line(&format!(
        "printf '%s\\n' \"$agent_key\" > /etc/bdm/{user}_authorized_keys"
    ));
    line(&format!("chmod 644 /etc/bdm/{user}_authorized_keys"));
    line("# A Match block ends only at the end of the file, so it goes last.");
    line(&format!(
        "sed -i '/^# BEGIN bdm {user}$/,/^# END bdm {user}$/d' /etc/ssh/sshd_config"
    ));
    line("cat >> /etc/ssh/sshd_config <<'EOF'");
    line(&format!("# BEGIN bdm {user}"));
    line(&format!("Match User {user}"));
    line(&format!(
        "    AuthorizedKeysFile /etc/bdm/{user}_authorized_keys"
    ));
    line("    AllowAgentForwarding no");
    line("    AllowTcpForwarding no");
    line("    AllowStreamLocalForwarding no");
    line("    X11Forwarding no");
    line("    PermitTunnel no");
    line(&format!("# END bdm {user}"));
    line("EOF");
    line("sshd -t");
    line("systemctl try-reload-or-restart ssh.service");
    line("");
    line("# 5. bd, the same version as on the host, after a check of its checksum.");
    line("bd_marker=/usr/local/share/bdm/bd-version");
    line("if [ \"$(cat \"$bd_marker\" 2>/dev/null || true)\" != \"$bd_version\" ]; then");
    line("  tmp=\"$(mktemp -d)\"");
    line("  curl -fsSL --proto '=https' -o \"$tmp/$bd_archive\" \"$bd_url\"");
    line("  curl -fsSL --proto '=https' -o \"$tmp/checksums.txt\" \"$bd_checksums_url\"");
    line("  awk -v f=\"$bd_archive\" '$2 == f' \"$tmp/checksums.txt\" > \"$tmp/sum.txt\"");
    line("  test -s \"$tmp/sum.txt\"");
    line("  (cd \"$tmp\" && sha256sum --check --strict sum.txt)");
    line("  tar -xzf \"$tmp/$bd_archive\" -C \"$tmp\" bd");
    line("  install -m 755 -o root -g root \"$tmp/bd\" /usr/local/bin/bd");
    line("  install -d -m 755 /usr/local/share/bdm");
    line("  printf '%s\\n' \"$bd_version\" > \"$bd_marker\"");
    line("  rm -rf \"$tmp\"");
    line("fi");
    line("");
    line(&format!(
        "# 6. Claude Code (the native build) and rustup for {user}."
    ));
    line(&format!("if [ ! -x /home/{user}/.local/bin/claude ]; then"));
    line(&format!(
        "  runuser -l {user} -c 'set -o pipefail; curl -fsSL https://claude.ai/install.sh | bash'"
    ));
    line(&format!("  test -x /home/{user}/.local/bin/claude"));
    line("fi");
    line(&format!("if [ ! -x /home/{user}/.cargo/bin/rustup ]; then"));
    line(&format!(
        "  runuser -l {user} -c \"set -o pipefail; curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y\""
    ));
    line(&format!("  test -x /home/{user}/.cargo/bin/rustup"));
    line("fi");
    if spec.extra_provision.is_some() {
        line("");
        line("# The script of vm.provision runs next, as a separate provision script.");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm::tests::{release, spec};

    /// The number of lines of `script` that contain `text`.
    fn lines_with(script: &str, text: &str) -> usize {
        script.lines().filter(|line| line.contains(text)).count()
    }

    #[test]
    fn the_bd_release_comes_from_the_host_version() {
        let release = release();
        assert_eq!(release.version, "1.3.4");
        assert_eq!(release.archive, "beads_1.3.4_linux_arm64.tar.gz");
        assert_eq!(
            release.url,
            "https://github.com/gastownhall/beads/releases/download/v1.3.4/beads_1.3.4_linux_arm64.tar.gz"
        );
        assert_eq!(
            release.checksums_url,
            "https://github.com/gastownhall/beads/releases/download/v1.3.4/checksums.txt"
        );
        for (host, version) in [
            ("v1.3.4", "1.3.4"),
            ("2.0.1-rc1", "2.0.1"),
            ("1.0.5+abc", "1.0.5"),
        ] {
            assert_eq!(BdRelease::linux_arm64(host).unwrap().version, version);
        }
        for bad in ["", "1.3", "1.3.4.5", "1.3.x", "1.3.4'; rm -rf /", "a.b.c"] {
            assert!(
                matches!(BdRelease::linux_arm64(bad), Err(VmError::BdVersion(_))),
                "{bad}"
            );
        }
    }

    #[test]
    fn the_provision_script_matches_the_snapshot() {
        let bd = release();
        insta::assert_snapshot!("provision_script", provision_script(&spec(&bd, &[])));
    }

    #[test]
    fn the_firewall_lets_the_host_ports_through() {
        let bd = release();
        let script = provision_script(&spec(&bd, &[3307, 3308]));
        assert_eq!(
            lines_with(&script, "ip daddr @host tcp dport { 3307, 3308 } accept"),
            1
        );
        let without = provision_script(&spec(&bd, &[]));
        assert_eq!(lines_with(&without, "tcp dport"), 0);
        assert_eq!(lines_with(&without, "ip daddr @host drop"), 1);
    }

    #[test]
    fn a_public_key_with_quotes_stays_one_shell_word() {
        let bd = release();
        let mut spec = spec(&bd, &[]);
        spec.public_key = "ssh-ed25519 AAAA it's \"a\" $(key)";
        let script = provision_script(&spec);
        assert_eq!(
            lines_with(
                &script,
                "agent_key='ssh-ed25519 AAAA it'\\''s \"a\" $(key)'"
            ),
            1,
            "{script}"
        );
    }
}
