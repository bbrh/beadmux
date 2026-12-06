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

/// The IPv4 networks that the firewall closes for new connections: the
/// host, the LAN, private and special networks. Lima uses 192.168.5.0/24.
const PRIVATE_IPV4: &[&str] = &[
    "0.0.0.0/8",
    "10.0.0.0/8",
    // Carrier-grade NAT, also used by VPNs such as Tailscale.
    "100.64.0.0/10",
    "127.0.0.0/8",
    "169.254.0.0/16",
    "172.16.0.0/12",
    "192.0.0.0/24",
    "192.168.0.0/16",
    // Proxies on the host can use this range for fake DNS answers.
    "198.18.0.0/15",
    // Multicast, reserved, and the broadcast address.
    "224.0.0.0/4",
    "240.0.0.0/4",
];

/// The IPv6 networks that the firewall closes for new connections.
const PRIVATE_IPV6: &[&str] = &[
    "::ffff:0:0/96",
    // NAT64 can translate an address of these ranges to a private IPv4 address.
    "64:ff9b::/96",
    "64:ff9b:1::/48",
    "fc00::/7",
    "fe80::/10",
    "fec0::/10",
    "ff00::/8",
];

/// The sysctl file that turns IPv6 off in the VM.
const IPV6_SYSCTL_FILE: &str = "/etc/sysctl.d/60-bdm-agent.conf";

/// The start of the firewall rule for the host ports.
const HOST_PORTS_RULE: &str = "ip daddr @host tcp dport {";

/// The host ports that the firewall of a provision script of `bdm` lets
/// through: the ports of the rule `ip daddr @host tcp dport { ... } accept`.
pub fn provisioned_host_ports(script: &str) -> Vec<u16> {
    script
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix(HOST_PORTS_RULE))
        .filter_map(|rest| rest.split_once('}'))
        .flat_map(|(ports, _)| ports.split(','))
        .filter_map(|port| port.trim().parse().ok())
        .collect()
}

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
    line("# 2. The network. Root owns the settings. IPv6 is off, except on lo:");
    line("# the network of Lima has no IPv6 route, and IPv6 link-local addresses");
    line("# can reach the host. The firewall also covers IPv6.");
    line(&format!("cat > {IPV6_SYSCTL_FILE} <<'EOF'"));
    line("# IPv6 is off in the VM of the bead agents, except on lo. bdm writes it.");
    line("net.ipv6.conf.all.disable_ipv6 = 1");
    line("net.ipv6.conf.default.disable_ipv6 = 1");
    line("net.ipv6.conf.lo.disable_ipv6 = 0");
    line("EOF");
    line(&format!("chmod 644 {IPV6_SYSCTL_FILE}"));
    line(&format!("sysctl -q -p {IPV6_SYSCTL_FILE}"));
    line("");
    line("# The firewall drops each new connection to the host, the LAN and the");
    line("# other private and special networks. Exceptions: loopback, the replies");
    line("# of sshd (only root can use port 22), DHCP, IPv6 neighbor discovery, DNS");
    line("# to the DNS servers of the VM, and the allowed ports of");
    line("# host.lima.internal. Public addresses stay open.");
    line("# ipv4_list prints its IPv4 arguments, without loopback and duplicates,");
    line("# as an nft list.");
    line("ipv4_list() {");
    line("  local list=\"\" addr");
    line("  for addr in \"$@\"; do");
    line(
        "    if [[ \"$addr\" =~ ^[0-9]+(\\.[0-9]+){3}$ ]] && [[ \"$addr\" != 127.* ]] && [[ \", $list, \" != *\", $addr, \"* ]]; then",
    );
    line("      list=\"${list:+$list, }$addr\"");
    line("    fi");
    line("  done");
    line("  printf '%s' \"$list\"");
    line("}");
    line("# systemd-resolved listens on 127.0.0.53 and sends the queries to the");
    line("# servers in /run/systemd/resolve/resolv.conf.");
    line(
        "dns_servers=\"$(ipv4_list $({ cat /run/systemd/resolve/resolv.conf /etc/resolv.conf 2>/dev/null || true; } | awk '$1 == \"nameserver\" {print $2}'))\"",
    );
    line("if [ -z \"$dns_servers\" ]; then");
    line("  echo 'bdm provision: cannot find the DNS server of the VM' >&2");
    line("  exit 1");
    line("fi");
    let host_ports: Vec<String> = spec.host_ports.iter().map(u16::to_string).collect();
    if !host_ports.is_empty() {
        line(
            "host_addrs=\"$(ipv4_list $(getent ahostsv4 host.lima.internal | awk '{print $1}' || true))\"",
        );
        line("if [ -z \"$host_addrs\" ]; then");
        line("  echo 'bdm provision: cannot find the address of host.lima.internal' >&2");
        line("  exit 1");
        line("fi");
    }
    line("cat > /etc/nftables.conf <<EOF");
    line("#!/usr/sbin/nft -f");
    line("# The firewall of the bead agents. The provision script of bdm writes it.");
    line("table inet bdm_agent");
    line("delete table inet bdm_agent");
    line("table inet bdm_agent {");
    line("  set private4 {");
    line("    type ipv4_addr");
    line("    flags interval");
    line("    auto-merge");
    line(&format!("    elements = {{ {} }}", PRIVATE_IPV4.join(", ")));
    line("  }");
    line("  set private6 {");
    line("    type ipv6_addr");
    line("    flags interval");
    line("    auto-merge");
    line(&format!("    elements = {{ {} }}", PRIVATE_IPV6.join(", ")));
    line("  }");
    line("  set dns {");
    line("    type ipv4_addr");
    line("    elements = { $dns_servers }");
    line("  }");
    if !host_ports.is_empty() {
        line("  set host {");
        line("    type ipv4_addr");
        line("    elements = { $host_addrs }");
        line("  }");
    }
    line("  chain output {");
    line("    type filter hook output priority filter; policy accept;");
    line("    ct state established,related accept");
    line("    oif \"lo\" accept");
    line("    tcp sport 22 accept");
    line("    udp sport 68 udp dport 67 accept");
    line("    icmpv6 type { nd-router-solicit, nd-neighbor-solicit, nd-neighbor-advert } accept");
    line("    ip daddr @dns meta l4proto { tcp, udp } th dport 53 accept");
    if !host_ports.is_empty() {
        line(&format!(
            "    {HOST_PORTS_RULE} {} }} accept",
            host_ports.join(", ")
        ));
    }
    line("    ip daddr @private4 drop");
    line("    ip6 daddr @private6 drop");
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
    line("");
    bwrap_profile(&mut line);
    if spec.extra_provision.is_some() {
        line("");
        line("# The script of vm.provision runs next, as a separate provision script.");
    }
    out
}

/// The AppArmor profile file of `bwrap` in the VM.
const BWRAP_PROFILE_FILE: &str = "/etc/apparmor.d/bwrap";

/// The AppArmor profile of `/usr/bin/bwrap`, from the Claude Code docs
/// (<https://code.claude.com/docs/en/sandboxing>). Ubuntu 24.04 lets only
/// programs with the `userns` right make user namespaces
/// (`kernel.apparmor_restrict_unprivileged_userns = 1`). This profile gives
/// the right only to `bwrap`. The profile is `unconfined`, so AppArmor does
/// not confine the programs that `bwrap` starts.
const BWRAP_PROFILE: &[&str] = &[
    "abi <abi/4.0>,",
    "include <tunables/global>",
    "",
    "profile bwrap /usr/bin/bwrap flags=(unconfined) {",
    "  userns,",
    "  include if exists <local/bwrap>",
    "}",
];

/// The command that the user `agent` runs at the end of the provision. It
/// fails when `bwrap` cannot make a user namespace.
const BWRAP_CHECK: &str = "runuser -u agent -- bwrap --ro-bind / / --dev /dev --proc /proc true";

/// Step 7 of the provision script: the AppArmor profile of `bwrap` and a
/// check of `bwrap` as the user `agent`.
fn bwrap_profile(line: &mut impl FnMut(&str)) {
    line("# 7. The sandbox of Claude Code (bubblewrap). Ubuntu lets only programs");
    line("# with the AppArmor right userns make user namespaces. This profile gives");
    line("# the right only to /usr/bin/bwrap. The sysctl stays on for the other");
    line("# programs.");
    line("if [ \"$(command -v bwrap)\" != /usr/bin/bwrap ]; then");
    line("  echo 'bdm provision: bwrap is not /usr/bin/bwrap' >&2");
    line("  exit 1");
    line("fi");
    line(&format!("cat > {BWRAP_PROFILE_FILE} <<'EOF'"));
    for text in BWRAP_PROFILE {
        line(text);
    }
    line("EOF");
    line(&format!("chmod 644 {BWRAP_PROFILE_FILE}"));
    line(&format!(
        "if ! apparmor_parser -r {BWRAP_PROFILE_FILE}; then"
    ));
    line(&format!(
        "  echo 'bdm provision: cannot load the AppArmor profile {BWRAP_PROFILE_FILE}' >&2"
    ));
    line("  exit 1");
    line("fi");
    line(&format!("if ! {BWRAP_CHECK}; then"));
    line(&format!(
        "  echo 'bdm provision: bwrap cannot make a user namespace as the user {AGENT_USER}' >&2"
    ));
    line("  exit 1");
    line("fi");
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
    fn the_provision_script_with_a_dolt_port_matches_the_snapshot() {
        let bd = release();
        let script = provision_script(&spec(&bd, &[3307]));
        assert_eq!(provisioned_host_ports(&script), [3307]);
        insta::assert_snapshot!("provision_script_with_a_dolt_port", script);
    }

    /// The index of the first line of `script` that is `rule` after the
    /// spaces at the start.
    fn rule_index(script: &str, rule: &str) -> usize {
        script
            .lines()
            .position(|line| line.trim_start() == rule)
            .unwrap_or_else(|| panic!("no rule {rule}\n{script}"))
    }

    #[test]
    fn the_firewall_lets_the_host_ports_through() {
        let bd = release();
        let script = provision_script(&spec(&bd, &[3307, 3308]));
        let rule = "ip daddr @host tcp dport { 3307, 3308 } accept";
        assert_eq!(lines_with(&script, rule), 1);
        assert!(rule_index(&script, rule) < rule_index(&script, "ip daddr @private4 drop"));
        assert_eq!(lines_with(&script, "getent ahostsv4 host.lima.internal"), 1);
        assert_eq!(lines_with(&script, "elements = { $host_addrs }"), 1);
        assert_eq!(provisioned_host_ports(&script), [3307, 3308]);
        let without = provision_script(&spec(&bd, &[]));
        assert_eq!(provisioned_host_ports(&without), Vec::<u16>::new());
        assert_eq!(lines_with(&without, "tcp dport"), 0);
        assert_eq!(lines_with(&without, "@host"), 0);
        assert_eq!(lines_with(&without, "getent"), 0);
    }

    #[test]
    fn the_firewall_closes_private_networks_and_lets_dns_through() {
        let bd = release();
        let script = provision_script(&spec(&bd, &[]));
        let elements = |set: &str| {
            let start = script
                .find(&format!("  set {set} {{\n"))
                .unwrap_or_else(|| panic!("no set {set}\n{script}"));
            let line = script[start..]
                .lines()
                .find(|line| line.trim_start().starts_with("elements = {"))
                .unwrap_or_else(|| panic!("no elements in {set}"));
            line.to_owned()
        };
        let private4 = elements("private4");
        for range in [
            "10.0.0.0/8",
            "172.16.0.0/12",
            "192.168.0.0/16",
            "169.254.0.0/16",
            "100.64.0.0/10",
            "0.0.0.0/8",
            "224.0.0.0/4",
            "240.0.0.0/4",
        ] {
            assert!(
                private4.contains(&format!(" {range},"))
                    || private4.contains(&format!(" {range} }}")),
                "{range}: {private4}"
            );
        }
        let private6 = elements("private6");
        for range in ["fc00::/7", "fe80::/10", "ff00::/8", "::ffff:0:0/96"] {
            assert!(
                private6.contains(&format!(" {range},"))
                    || private6.contains(&format!(" {range} }}")),
                "{range}: {private6}"
            );
        }
        assert_eq!(elements("dns").trim(), "elements = { $dns_servers }");
        assert_eq!(
            lines_with(&script, "/run/systemd/resolve/resolv.conf /etc/resolv.conf"),
            1
        );

        let dns = "ip daddr @dns meta l4proto { tcp, udp } th dport 53 accept";
        assert_eq!(lines_with(&script, "dport 53"), 1);
        let order = [
            "type filter hook output priority filter; policy accept;",
            "ct state established,related accept",
            "oif \"lo\" accept",
            "tcp sport 22 accept",
            "udp sport 68 udp dport 67 accept",
            "icmpv6 type { nd-router-solicit, nd-neighbor-solicit, nd-neighbor-advert } accept",
            dns,
            "ip daddr @private4 drop",
            "ip6 daddr @private6 drop",
        ];
        let first = rule_index(&script, order[0]);
        for (offset, rule) in order.iter().enumerate() {
            assert_eq!(
                rule_index(&script, rule),
                first + offset,
                "{rule}\n{script}"
            );
        }

        for setting in [
            "net.ipv6.conf.all.disable_ipv6 = 1",
            "net.ipv6.conf.default.disable_ipv6 = 1",
            "net.ipv6.conf.lo.disable_ipv6 = 0",
        ] {
            assert_eq!(lines_with(&script, setting), 1, "{setting}");
        }
        assert_eq!(
            lines_with(&script, "sysctl -q -p /etc/sysctl.d/60-bdm-agent.conf"),
            1
        );
        assert_eq!(lines_with(&script, "systemctl enable nftables.service"), 1);
    }

    /// The first and the last address of `range`, a network with a prefix
    /// length and no host bits.
    fn network(range: &str) -> (std::net::IpAddr, u128, u128) {
        let (addr, prefix) = range.split_once('/').unwrap();
        let addr: std::net::IpAddr = addr.parse().unwrap();
        let prefix: u32 = prefix.parse().unwrap();
        let (bits, width) = match addr {
            std::net::IpAddr::V4(v4) => (u128::from(u32::from(v4)), 32),
            std::net::IpAddr::V6(v6) => (u128::from(v6), 128),
        };
        assert!(prefix >= 1 && prefix <= width, "{range}");
        let host = if prefix == 128 {
            0
        } else {
            (1u128 << (width - prefix)) - 1
        };
        assert_eq!(bits & host, 0, "{range} has host bits");
        (addr, bits, bits | host)
    }

    #[test]
    fn the_private_networks_are_valid_and_do_not_overlap() {
        for (ranges, v4) in [(PRIVATE_IPV4, true), (PRIVATE_IPV6, false)] {
            let mut networks: Vec<(u128, u128)> = ranges
                .iter()
                .map(|range| {
                    let (addr, first, last) = network(range);
                    assert_eq!(addr.is_ipv4(), v4, "{range}");
                    (first, last)
                })
                .collect();
            networks.sort_unstable();
            for pair in networks.windows(2) {
                assert!(pair[0].1 < pair[1].0, "{ranges:?}");
            }
        }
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

    #[test]
    fn the_provision_script_gives_userns_only_to_bwrap_and_checks_it() {
        let bd = release();
        let script = provision_script(&spec(&bd, &[]));
        let profile = BWRAP_PROFILE.join("\n");
        assert!(
            script.contains(&format!(
                "cat > /etc/apparmor.d/bwrap <<'EOF'\n{profile}\nEOF\n"
            )),
            "{script}"
        );
        assert_eq!(
            lines_with(&script, "profile bwrap /usr/bin/bwrap flags=(unconfined) {"),
            1
        );
        assert_eq!(lines_with(&script, "  userns,"), 1);
        assert_eq!(
            lines_with(
                &script,
                "if ! apparmor_parser -r /etc/apparmor.d/bwrap; then"
            ),
            1
        );
        let check =
            "if ! runuser -u agent -- bwrap --ro-bind / / --dev /dev --proc /proc true; then";
        assert_eq!(lines_with(&script, check), 1);
        assert!(
            rule_index(
                &script,
                "if ! apparmor_parser -r /etc/apparmor.d/bwrap; then"
            ) < rule_index(&script, check)
        );
        assert!(
            rule_index(
                &script,
                "useradd --create-home --shell /bin/bash --user-group agent"
            ) < rule_index(&script, check)
        );
        assert_eq!(
            lines_with(&script, "apparmor_restrict_unprivileged_userns"),
            0
        );
    }
}
