#!/bin/sh
# Run unit/protocol tests scoped to crates changed since a base ref (default: HEAD).
# Falls back to full tier-2 workspace checks when shared foundation crates or Cargo config change.
set -eu

BASE_REF="${1:-HEAD}"
DRY_RUN="${FARSITE_DRY_RUN:-0}"

changed_files="$(
  {
    git diff --name-only "$BASE_REF" 2>/dev/null || true
    git ls-files --others --exclude-standard 2>/dev/null || true
  } | sort -u
)"

if [ -z "$changed_files" ]; then
  printf 'No changed files relative to %s; running farsite-testkit hygiene check.\n' "$BASE_REF"
  [ "$DRY_RUN" = "1" ] && exit 0
  CARGO_PROFILE_DEV_DEBUG=0 cargo test -p farsite-testkit
  exit 0
fi

full_fallback=0
defold=0
defold_contract=0
frameworks_e2e=0
game_isolation=0
crates=""

for file in $changed_files; do
  case "$file" in
    sdks/plugins/defold/*) defold=1; defold_contract=1 ;;
  esac
  case "$file" in
    crates/farsite-game-adapter/*|crates/farsite-game-cli/*|crates/farsite-game-daemon/*|crates/farsite-game-platform/*|crates/farsite-game-proto/*|crates/farsite-game-testkit/*)
      defold_contract=1 ;;
  esac
  case "$file" in
    crates/farsite-game-frameworks/*|crates/farsite-game-runtime/*|crates/farsite-game-bevy/*|crates/farsite-game-webengines/*|crates/farsite-game-adapter/*|crates/farsite-game-daemon/*|crates/farsite-game-cli/*)
      frameworks_e2e=1 ;;
  esac
  case "$file" in
    crates/farsite-game-*/*) game_isolation=1 ;;
  esac
  case "$file" in
    Cargo.toml|Cargo.lock|deny.toml|crates/farsite-core/*|crates/farsite-proto/*|crates/farsite-runtime/*|crates/farsite-testkit/*)
      full_fallback=1
      ;;
    crates/*/*)
      crate="$(printf '%s\n' "$file" | cut -d/ -f2)"
      case " $crates " in
        *" $crate "*) ;;
        *) crates="$crates $crate" ;;
      esac
      ;;
  esac
done

if [ "$full_fallback" -eq 1 ]; then
  defold_contract=1
  frameworks_e2e=1
  game_isolation=1
fi

run_test() {
  if [ "$DRY_RUN" = 1 ]; then
    printf 'Would run: cargo test %s\n' "$*"
  else
    CARGO_PROFILE_DEV_DEBUG=0 cargo test "$@"
  fi
}

if [ "$game_isolation" -eq 1 ]; then
  run_test --locked -p farsite-game-testkit
fi
if [ "$defold" -eq 1 ]; then
  run_test --locked --manifest-path sdks/plugins/defold/Cargo.toml
fi
if [ "$defold_contract" -eq 1 ]; then
  run_test --locked -p farsite-game-cli --test defold_contract_e2e
fi
if [ "$frameworks_e2e" -eq 1 ]; then
  run_test --locked -p farsite-game-cli --test frameworks_e2e --test frameworks_sdk_e2e --test bevy_e2e --test phaser_e2e --test webengines_e2e
fi

if [ "$full_fallback" -eq 1 ] || { [ -z "$crates" ] && [ "$defold" -eq 0 ]; }; then
  printf 'Shared foundation or workspace config changed; running full unit + hygiene suite.\n'
  [ "$DRY_RUN" = "1" ] && exit 0
  CARGO_PROFILE_DEV_DEBUG=0 cargo test -p farsite-testkit
  CARGO_PROFILE_DEV_DEBUG=0 cargo test --workspace --lib
  exit 0
fi

[ -n "$crates" ] || exit 0

pkg_args=""
for crate in $crates; do
  pkg_args="$pkg_args -p $crate"
done

printf 'Changed crates:%s\n' "$crates"
if [ "$DRY_RUN" = "1" ]; then
  printf 'Would run: cargo test -p farsite-testkit && cargo test%s --lib\n' "$pkg_args"
  exit 0
fi

CARGO_PROFILE_DEV_DEBUG=0 cargo test -p farsite-testkit
# shellcheck disable=SC2086
CARGO_PROFILE_DEV_DEBUG=0 cargo test $pkg_args --lib
