# shellcheck shell=bash
# Source this file to use the tools in .tools. Tools that are not there are taken from PATH.
#   source scripts/env.sh
_crashwalk_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
_crashwalk_tools="$_crashwalk_root/.tools"
if [ -d "$_crashwalk_tools/cargo" ]; then
  export RUSTUP_HOME="$_crashwalk_tools/rustup" CARGO_HOME="$_crashwalk_tools/cargo"
fi
for _crashwalk_dir in python node cargo; do
  if [ -d "$_crashwalk_tools/$_crashwalk_dir/bin" ]; then
    PATH="$_crashwalk_tools/$_crashwalk_dir/bin:$PATH"
  fi
done
export PATH
if [ -z "${PG_BIN:-}" ] && [ -x "$_crashwalk_tools/postgres/bin/postgres" ]; then
  export PG_BIN="$_crashwalk_tools/postgres/bin"
fi
unset _crashwalk_root _crashwalk_tools _crashwalk_dir
