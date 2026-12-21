#!/bin/sh
# Package the existing Lua SDK as a standard Defold library ZIP.
set -eu

if [ "$#" -ne 1 ]; then
    printf 'Usage: sh %s /path/to/farsite-defold-VERSION.zip\n' "$0" >&2
    exit 2
fi
source_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
output_dir=$(CDPATH='' cd -- "$(dirname -- "$1")" && pwd)
output="$output_dir/$(basename -- "$1")"
if [ -e "$output" ] || [ -L "$output" ]; then
    printf 'Output already exists: %s\n' "$output" >&2
    exit 1
fi

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/farsite-defold/farsite_lua"
cp "$source_dir/game.project" "$stage/farsite-defold/"
cp "$source_dir/farsite_lua/example.script" "$source_dir/../farsite_game_sdk.lua" "$stage/farsite-defold/farsite_lua/"
(cd "$stage" && zip -qr -X "$output" farsite-defold)
