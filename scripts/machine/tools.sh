#!/bin/sh
# Run in the machine as the user. Installs the packages of the user, sets the
# login shell and prepares zsh. bdm-machine sends this file and runs it.
# A second run changes only what is absent.
set -eu

PACKAGES="${PACKAGES:-}"          # Debian package names with spaces between them
LOGIN_SHELL="${LOGIN_SHELL:-bash}" # zsh or bash

missing=""
for p in $PACKAGES; do
  if ! dpkg-query -W -f='${Status}' "$p" 2>/dev/null | grep -q "install ok installed"; then
    missing="$missing $p"
  fi
done
if [ -n "$missing" ]; then
  echo "== packages:$missing"
  sudo apt-get update -qq
  # shellcheck disable=SC2086
  sudo env DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends $missing
fi

user="$(id -un)"
shell_path="$(command -v "$LOGIN_SHELL" || true)"
if [ -z "$shell_path" ]; then
  echo "WARN  $LOGIN_SHELL is not installed. The login shell does not change."
elif [ "$(basename "$(getent passwd "$user" | cut -d: -f7)")" != "$LOGIN_SHELL" ]; then
  if grep -qx "$shell_path" /etc/shells; then
    sudo chsh -s "$shell_path" "$user"
    echo "ok    login shell $shell_path (for each new login)"
  else
    echo "WARN  $shell_path is not in /etc/shells. The login shell does not change."
  fi
fi

if command -v zsh >/dev/null; then
  # bash gets these directories from ~/.profile. zsh does not read that file.
  if ! grep -qF "# bdm-machine: PATH" "$HOME/.zshenv" 2>/dev/null; then
    cat >> "$HOME/.zshenv" <<'EOF'
# bdm-machine: PATH
typeset -U path
path=("$HOME/.local/bin" "$HOME/.cargo/bin" $path)
EOF
    echo "ok    the PATH for zsh in ~/.zshenv"
  fi
  # Without ~/.zshrc, zsh starts with a dialog.
  if ! [ -e "$HOME/.zshrc" ]; then
    cat > "$HOME/.zshrc" <<'EOF'
# Made by bdm-machine. Change this file as necessary: bdm-machine does not
# write it again.
HISTFILE=~/.zsh_history
HISTSIZE=10000
SAVEHIST=10000
setopt share_history hist_ignore_dups
bindkey -e
autoload -Uz compinit && compinit
PROMPT='%F{cyan}%m%f:%~ %# '
if (( $+commands[nvim] )); then export EDITOR=nvim; fi
if (( $+commands[zoxide] )); then eval "$(zoxide init zsh)"; fi
if (( $+commands[fzf] )); then source <(fzf --zsh); fi
# Debian gives these two programs other names.
if (( $+commands[fdfind] )); then alias fd=fdfind; fi
if (( $+commands[batcat] )); then alias bat=batcat; fi
EOF
    echo "ok    a first ~/.zshrc"
  fi
fi
