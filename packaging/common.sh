# Sourced by the scripts next to it: the names from app.env, the version and
# repository from Cargo.toml, and where things go.
# shellcheck shell=bash disable=SC2034

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
set -a
# shellcheck source=app.env
source "$ROOT/packaging/app.env"
set +a

cargo_field() {
  sed -n "/^\[workspace\.package\]/,/^\[/s/^$1 = \"\(.*\)\"/\1/p" "$ROOT/Cargo.toml"
}
VERSION=$(cargo_field version)
REPOSITORY=$(cargo_field repository)
LICENSE=$(cargo_field license)
# Windows and macOS only take numbers: 1.2.3-rc.1 is 1.2.3 there.
NUMERIC_VERSION=${VERSION%%-*}
export VERSION REPOSITORY LICENSE NUMERIC_VERSION

# The installers end up here.
DIST=$ROOT/target/dist
mkdir -p "$DIST"

# Replaces @NAME@ in a template with the variable of that name.
fill_in() {
  local text name value
  text=$(<"$1")
  for name in $(grep -o '@[A-Z_]*@' "$1" | tr -d @ | sort -u); do
    value=${!name:?}
    text=${text//@$name@/$value}
  done
  printf '%s\n' "$text"
}
