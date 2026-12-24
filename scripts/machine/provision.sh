#!/bin/sh
# Run in the machine as the user. Installs the user tools and bdm.
# bdm-machine sends this file and runs it. A second run installs only what is absent.
set -eu

# Change a version here, or give the variable to `bdm-machine new`.
RUST_VERSION="${RUST_VERSION:-1.90.0}"     # the toolchain of bdm
BD_VERSION="${BD_VERSION:-1.3.4}"          # use the bd version of the Mac
CODEX_VERSION="${CODEX_VERSION:-0.180.0}"
CLAUDE_VERSION="${CLAUDE_VERSION:-latest}" # Claude Code updates itself after the install
BDM_GIT="${BDM_GIT:-https://github.com/bbrh/beadmux}"

bin="$HOME/.local/bin"
mkdir -p "$bin"
# bd and Codex go outside the home directory. The Linux sandbox of Codex
# cannot use a program below a denied directory (beads bdd-cch, bdd-xtq).
sysbin=/usr/local/bin
arch_deb="$(dpkg --print-architecture)"   # arm64 or amd64
arch_gnu="$(uname -m)"                    # aarch64 or x86_64
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

echo "== Rust $RUST_VERSION"
if ! [ -x "$HOME/.cargo/bin/rustup" ]; then
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs -o "$tmp/rustup-init.sh"
  sh "$tmp/rustup-init.sh" -y --profile minimal --default-toolchain "$RUST_VERSION" -c clippy -c rustfmt
fi

echo "== bd $BD_VERSION"
if ! [ -x "$sysbin/bd" ]; then
  base="https://github.com/gastownhall/beads/releases/download/v$BD_VERSION"
  file="beads_${BD_VERSION}_linux_${arch_deb}.tar.gz"
  curl -fsSL -o "$tmp/$file" "$base/$file"
  curl -fsSL -o "$tmp/checksums.txt" "$base/checksums.txt"
  (cd "$tmp" && grep " $file\$" checksums.txt | sha256sum -c -)
  mkdir "$tmp/bd" && tar -xzf "$tmp/$file" -C "$tmp/bd"
  sudo install -m 755 "$(find "$tmp/bd" -type f -name bd | head -1)" "$sysbin/bd"
fi

echo "== Codex $CODEX_VERSION"
# Codex needs its helper programs next to it. Without codex-code-mode-host,
# Codex cannot run a command.
for tool in codex codex-code-mode-host codex-exec-server; do
  [ -x "$sysbin/$tool" ] && continue
  file="$tool-${arch_gnu}-unknown-linux-musl.tar.gz"
  curl -fsSL -o "$tmp/$file" "https://github.com/openai/codex/releases/download/rust-v$CODEX_VERSION/$file"
  mkdir "$tmp/$tool" && tar -xzf "$tmp/$file" -C "$tmp/$tool"
  sudo install -m 755 "$(find "$tmp/$tool" -type f | head -1)" "$sysbin/$tool"
done

echo "== Claude Code $CLAUDE_VERSION"
if ! [ -x "$bin/claude" ]; then
  curl -fsSL https://claude.ai/install.sh -o "$tmp/claude-install.sh"
  bash "$tmp/claude-install.sh" "$CLAUDE_VERSION"
fi

PATH="$bin:$HOME/.cargo/bin:$PATH"

echo "== bdm from $BDM_GIT"
if ! [ -x "$HOME/.cargo/bin/bdm" ]; then
  cargo install --git "$BDM_GIT" --locked beadmux
fi

echo "== versions"
rustc --version
bd version | head -1
codex --version
claude --version
bdm --version
tmux -V
bwrap --version
gh --version | head -1
