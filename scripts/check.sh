#!/usr/bin/env bash
# Run every check. Parts that do not depend on each other run at the same time.
#   scripts/check.sh              everything
#   scripts/check.sh rust         format, lints and tests of the Rust code
#   scripts/check.sh samples      every sample must give exactly the known findings
#   scripts/check.sh web          types, lints, unit tests and build of the page
#   scripts/check.sh browser      the page in a real browser, served by the real program
#   scripts/check.sh scripts      shell scripts (skipped without shellcheck)
#
# CRASHWALK_BROWSER=chromium uses Playwright's own Chromium in place of Google Chrome.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"
unset VIRTUAL_ENV
# shellcheck source=scripts/env.sh
source scripts/env.sh
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"

need() {
  command -v "$1" >/dev/null || { echo "$1 not found; run scripts/install-tools.sh" >&2; exit 2; }
}
packages() {
  [[ -d "$1/node_modules" ]] || npm ci --prefix "$1" --no-audit --no-fund --silent
}
build() { cargo build --locked --quiet; }

rust() {
  cargo fmt --all --check
  cargo clippy --workspace --all-targets --locked --quiet -- -D warnings
  cargo test --workspace --locked --quiet -- --test-threads 3
}
samples() { node samples/check.mjs; }
web() {
  npm run --silent --prefix web typecheck
  npm run --silent --prefix web lint
  npm run --silent --prefix web test
}
page() { npm run --silent --prefix web build; }
browser() { npm run --silent --prefix web e2e; }
scripts() {
  if command -v shellcheck >/dev/null; then
    shellcheck -x scripts/*.sh
  else
    echo "SKIPPED: shellcheck is not installed"
  fi
}

# together NAME...   run parts at the same time, print each output in one piece, fail if one fails
together() {
  local name failed=0
  # Each part gets its own process group, so that Ctrl-C can stop all of it.
  set -m
  for name in "$@"; do
    ( set -euo pipefail; "$name" ) >"$logs/$name" 2>&1 </dev/null &
    jobs[$name]=$!
  done
  set +m
  for name in "$@"; do
    if wait "${jobs[$name]}"; then
      printf '\n== %s: ok\n' "$name"
    else
      printf '\n== %s: FAILED\n' "$name"
      failed=1
    fi
    unset "jobs[$name]"
    cat "$logs/$name"
  done
  return "$failed"
}

logs="$(mktemp -d)"
declare -A jobs=()
stop() {
  local job
  for job in "${jobs[@]}"; do kill -INT -- "-$job" 2>/dev/null || true; done
  wait
  rm -rf "$logs"
}
trap stop EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
part="${1:-all}"

case "$part" in
  all | rust | samples | web | browser | scripts) ;;
  *) echo "unknown part: $part (use rust, samples, web, browser or scripts)" >&2; exit 2 ;;
esac
if [[ "$part" != scripts && "$part" != web ]]; then need cargo; fi
if [[ "$part" != scripts ]]; then
  need node
  packages samples
  packages web
fi

case "$part" in
  all)
    # The page comes first because it becomes part of the program.
    page
    build
    together scripts web rust
    together samples browser
    ;;
  rust | web | scripts) together "$part" ;;
  samples | browser)
    page
    build
    together "$part"
    ;;
esac
printf '\nAll checks passed.\n'
