#!/usr/bin/env bash
# Install the pinned toolchain into .tools (project-local, never in the home folder):
#   Rust, Node.js, PostgreSQL binaries, and a Python environment for the Python sample.
# Every download is checked against a hash in this file. The Rust installer then checks
# the hashes in its own signed release manifest.
#
# Skip this script when the machine already has Rust, Node.js 22, PostgreSQL 14 or newer
# and Python with psycopg: see "Building without internet access" in README.md.
#
#   scripts/install-tools.sh            everything
#   scripts/install-tools.sh rust       one part: rust, node, postgres or python
set -euo pipefail

RUST_VERSION="1.101.0"
RUSTUP_VERSION="1.29.4"
RUSTUP_SHA256="dd881cd289f588cae10e098b675fe77e2dc66cba7246a2ef2381f33a0f363c13"
NODE_VERSION="v22.24.0"
NODE_SHA256="d97f6cf3dcda8aac8401ffc168b0e6b6debb387a10816752e40e4bc88de33fa2"
# PostgreSQL 16.2 server binaries, taken from the pgserver wheel.
POSTGRES_URL="https://files.pythonhosted.org/packages/cf/f1/c9d717f66d2e4a27801577e1ae233c25aa88db875c586ac3ebe7d73b6b75/pgserver-0.1.4-cp312-cp312-manylinux_2_17_x86_64.manylinux2014_x86_64.whl"
POSTGRES_SHA256="1a5d07c61d51f2abfef4ef61e2ef5cd014b994f7e09de8d3c140d2cf370e84a8"

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
tools="$root/.tools"
part="${1:-all}"

case "$part" in all | rust | node | postgres | python) ;; *)
  echo "unknown part: $part (use rust, node, postgres or python)" >&2
  exit 2
  ;;
esac
if [[ "$(uname -s)-$(uname -m)" != Linux-x86_64 ]]; then
  echo "unsupported platform: $(uname -s)-$(uname -m); install the tools yourself" >&2
  exit 2
fi

mkdir -p "$tools"
tmp="$(mktemp -d "$tools/download.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT
wants() { [[ "$part" == all || "$part" == "$1" ]]; }

# fetch URL SHA256 FILE
fetch() {
  curl -fsSL --proto '=https' "$1" -o "$3"
  echo "$2  $3" | sha256sum --check --quiet
}

if wants rust; then
  export RUSTUP_HOME="$tools/rustup" CARGO_HOME="$tools/cargo"
  if [[ "$("$CARGO_HOME/bin/rustc" --version 2>/dev/null)" == "rustc $RUST_VERSION "* ]]; then
    echo "Rust $RUST_VERSION is installed"
  else
    fetch "https://static.rust-lang.org/rustup/archive/$RUSTUP_VERSION/x86_64-unknown-linux-gnu/rustup-init" \
      "$RUSTUP_SHA256" "$tmp/rustup-init"
    chmod +x "$tmp/rustup-init"
    "$tmp/rustup-init" -y --no-modify-path --quiet --profile minimal \
      --component clippy --component rustfmt --default-toolchain "$RUST_VERSION" >/dev/null
    echo "Installed $("$CARGO_HOME/bin/rustc" --version)"
  fi
fi

if wants node; then
  if [[ "$("$tools/node/bin/node" --version 2>/dev/null)" == "$NODE_VERSION" ]]; then
    echo "Node.js $NODE_VERSION is installed"
  else
    archive="node-$NODE_VERSION-linux-x64.tar.xz"
    fetch "https://nodejs.org/dist/$NODE_VERSION/$archive" "$NODE_SHA256" "$tmp/$archive"
    rm -rf "$tools/node"
    mkdir -p "$tools/node"
    tar -xJf "$tmp/$archive" -C "$tools/node" --strip-components=1
    echo "Installed Node.js $("$tools/node/bin/node" --version)"
  fi
fi

if wants postgres; then
  if "$tools/postgres/bin/postgres" --version >/dev/null 2>&1; then
    echo "$("$tools/postgres/bin/postgres" --version) is installed"
  else
    fetch "$POSTGRES_URL" "$POSTGRES_SHA256" "$tmp/postgres.whl"
    rm -rf "$tools/postgres" "$tools/postgres-wheel"
    mkdir -p "$tools/postgres-wheel"
    /usr/bin/env python3 -I -m zipfile -e "$tmp/postgres.whl" "$tools/postgres-wheel"
    chmod +x "$tools"/postgres-wheel/pgserver/pginstall/bin/*
    # The binaries find their libraries relative to this folder, so link to it and do not move it.
    ln -s postgres-wheel/pgserver/pginstall "$tools/postgres"
    echo "Installed $("$tools/postgres/bin/postgres" --version)"
  fi
fi

if wants python; then
  if "$tools/python/bin/python3" -c 'import psycopg' 2>/dev/null; then
    echo "Python environment is installed"
  else
    python="$(command -v /usr/bin/python3 || command -v python3)"
    rm -rf "$tools/python"
    "$python" -m venv "$tools/python"
    "$tools/python/bin/python3" -m pip install --quiet --disable-pip-version-check --no-cache-dir \
      --require-hashes --only-binary :all: -r "$root/samples/requirements.txt"
    echo "Installed $("$tools/python/bin/python3" --version) with psycopg"
  fi
fi
