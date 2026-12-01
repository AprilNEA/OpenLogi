#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"

# Prints each argument that dpkg does not report as installed.
missing_packages() {
  local package
  for package in "$@"; do
    if ! dpkg-query -W -f='${db:Status-Status}' "$package" 2>/dev/null | grep -Fqx installed; then
      printf '%s\n' "$package"
    fi
  done
}

# Sets `sudo` to the command prefix for root-only steps, or exits when none works.
require_root() {
  if ((EUID == 0)); then
    sudo=()
  elif command -v sudo >/dev/null 2>&1 && sudo -n true; then
    sudo=(sudo -n)
  else
    echo "Passwordless sudo is required to install: $*" >&2
    exit 1
  fi
}

apt_updated=0
apt_install() {
  require_root "$@"
  if ((! apt_updated)); then
    "${sudo[@]}" apt-get update
    apt_updated=1
  fi
  "${sudo[@]}" env DEBIAN_FRONTEND=noninteractive apt-get install -y "$@"
}

persist_bashrc_line() {
  local line="$1"
  touch "$HOME/.bashrc"
  sed -i '/case \$- in/,/esac/d' "$HOME/.bashrc" 2>/dev/null || true
  grep -qxF "$line" "$HOME/.bashrc" || printf '%s\n' "$line" >>"$HOME/.bashrc"
}

echo "==> Checking Linux build dependencies"
if [[ "$(uname -s)" == Linux ]] && command -v apt-get >/dev/null 2>&1; then
  packages=(
    libudev-dev
    gcc
    g++
    clang
    libfontconfig-dev
    libwayland-dev
    libxkbcommon-x11-dev
    libx11-xcb-dev
    libssl-dev
    libzstd-dev
    pkg-config
    shellcheck
  )
  mapfile -t missing < <(missing_packages "${packages[@]}")
  if ((${#missing[@]})); then
    apt_install "${missing[@]}"
  else
    echo "    Linux build dependencies are already installed"
  fi
else
  echo "    skipped: apt-get on Linux not detected"
fi

echo "==> Configuring local bin PATH"
mkdir -p "$HOME/.local/bin"
# shellcheck disable=SC2016
path_export='export PATH="$HOME/.local/bin:$PATH"'
persist_bashrc_line "$path_export"
export PATH="$HOME/.local/bin:$PATH"

echo "==> Checking Rust toolchain and targets"
if [[ -f "$HOME/.cargo/env" ]]; then
  # shellcheck disable=SC1091
  source "$HOME/.cargo/env"
fi
if ! command -v rustup >/dev/null 2>&1; then
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs |
    sh -s -- -y --profile minimal --default-toolchain none --no-modify-path
  # shellcheck disable=SC1091
  source "$HOME/.cargo/env"
  # shellcheck disable=SC2016
  persist_bashrc_line 'export PATH="$HOME/.cargo/bin:$PATH"'
fi

if ! rustup component list --installed 2>/dev/null | grep -Fq 'clippy' ||
  ! rustup component list --installed 2>/dev/null | grep -Fq 'rustfmt'; then
  rustup toolchain install stable --profile minimal --component rustfmt --component clippy
fi

installed_targets="$(rustup target list --installed)"
missing_targets=()
for target in wasm32-unknown-unknown x86_64-pc-windows-gnu; do
  if ! grep -Fqx "$target" <<<"$installed_targets"; then
    missing_targets+=("$target")
  fi
done
if ((${#missing_targets[@]})); then
  rustup target add "${missing_targets[@]}"
else
  echo "    Rust targets are already installed"
fi

echo "==> Checking prebuilt CI tools"
if [[ "$(uname -s)" == Linux && "$(uname -m)" == x86_64 ]]; then
  tmp_dir="$(mktemp -d)"
  trap 'rm -rf "$tmp_dir"' EXIT

  ast_grep_ver="0.45.1"
  if [[ ! -x "$HOME/.local/bin/ast-grep" ]] ||
    ! "$HOME/.local/bin/ast-grep" --version 2>/dev/null | grep -Fq "$ast_grep_ver"; then
    curl -fsSL "https://github.com/ast-grep/ast-grep/releases/download/${ast_grep_ver}/app-x86_64-unknown-linux-gnu.zip" \
      -o "$tmp_dir/ast-grep.zip"
    python3 -m zipfile -e "$tmp_dir/ast-grep.zip" "$tmp_dir/ast-grep"
    install -m 0755 "$tmp_dir/ast-grep/ast-grep" "$HOME/.local/bin/ast-grep"
    install -m 0755 "$tmp_dir/ast-grep/sg" "$HOME/.local/bin/sg"
    echo "    installed ast-grep $ast_grep_ver"
  fi

  typos_ver="1.49.0"
  if [[ ! -x "$HOME/.local/bin/typos" ]] ||
    ! "$HOME/.local/bin/typos" --version 2>/dev/null | grep -Fq "$typos_ver"; then
    curl -fsSL "https://github.com/crate-ci/typos/releases/download/v${typos_ver}/typos-v${typos_ver}-x86_64-unknown-linux-musl.tar.gz" |
      tar -xz -C "$tmp_dir" ./typos
    install -m 0755 "$tmp_dir/typos" "$HOME/.local/bin/typos"
    echo "    installed typos $typos_ver"
  fi

  cargo_deny_ver="0.22.2"
  if [[ ! -x "$HOME/.local/bin/cargo-deny" ]] ||
    ! "$HOME/.local/bin/cargo-deny" --version 2>/dev/null | grep -Fq "$cargo_deny_ver"; then
    curl -fsSL "https://github.com/EmbarkStudios/cargo-deny/releases/download/${cargo_deny_ver}/cargo-deny-${cargo_deny_ver}-x86_64-unknown-linux-musl.tar.gz" |
      tar -xz -C "$tmp_dir" --strip-components=1 "cargo-deny-${cargo_deny_ver}-x86_64-unknown-linux-musl/cargo-deny"
    install -m 0755 "$tmp_dir/cargo-deny" "$HOME/.local/bin/cargo-deny"
    echo "    installed cargo-deny $cargo_deny_ver"
  fi

  prek_ver="0.5.12"
  if [[ ! -x "$HOME/.local/bin/prek" ]] ||
    ! "$HOME/.local/bin/prek" --version 2>/dev/null | grep -Fq "$prek_ver"; then
    mkdir -p "$tmp_dir/prek"
    curl -fsSL "https://github.com/j178/prek/releases/download/v${prek_ver}/prek-x86_64-unknown-linux-gnu.tar.gz" |
      tar -xz -C "$tmp_dir/prek" --strip-components=1
    install -m 0755 "$tmp_dir/prek/prek" "$HOME/.local/bin/prek"
    echo "    installed prek $prek_ver"
  fi

  shfmt_ver="v3.14.1"
  if [[ ! -x "$HOME/.local/bin/shfmt" ]] ||
    ! "$HOME/.local/bin/shfmt" --version 2>/dev/null | grep -Fq "$shfmt_ver"; then
    curl -fsSL "https://github.com/mvdan/sh/releases/download/${shfmt_ver}/shfmt_${shfmt_ver}_linux_amd64" \
      -o "$HOME/.local/bin/shfmt"
    chmod 0755 "$HOME/.local/bin/shfmt"
    echo "    installed shfmt $shfmt_ver"
  fi
else
  echo "    skipped: prebuilt CI tools step targets Linux x86_64"
fi

echo "==> Fetching locked Cargo dependencies for this host"
host_target="$(rustc -vV | sed -n 's/^host: //p')"
cargo fetch --locked --target "$host_target"

echo "==> Cloud environment setup complete"
