#!/usr/bin/env sh
# Offline integration tests: only whitelisted utilities and fixture commands can
# appear on the installer's PATH. No network, real uv/pairmux, or user HOME.
set -eu

repo_dir=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
shell=$(command -v sh)
test_dir=$(mktemp -d)
trap 'rm -rf "$test_dir"' EXIT HUP INT TERM
tr -d '\r' < "$repo_dir/install.sh" > "$test_dir/install.sh"
# More than a shell input buffer: a dependency command reading script stdin
# would eat either these comments or the final sentinel.
awk 'BEGIN { for (i = 0; i < 2000; i++) print "# piped installer stdin must not be consumed" }' >> "$test_dir/install.sh"
printf '\nprintf "script completed\\n"\n' >> "$test_dir/install.sh"

mkdir -p "$test_dir/utilities" "$test_dir/archive"
for utility in awk cat chmod cp grep gzip install mkdir mktemp rm tar; do
  utility_path=$(command -v "$utility")
  printf '#!%s\nexec "%s" "$@"\n' "$shell" "$utility_path" > "$test_dir/utilities/$utility"
  chmod +x "$test_dir/utilities/$utility"
done
if command -v sha256sum >/dev/null 2>&1; then
  hash_command=sha256sum
else
  hash_command=shasum
fi
hash_path=$(command -v "$hash_command")
printf '#!%s\nexec "%s" "$@"\n' "$shell" "$hash_path" > "$test_dir/utilities/$hash_command"
chmod +x "$test_dir/utilities/$hash_command"
printf '#!%s\n' "$shell" > "$test_dir/archive/alc"
cat >> "$test_dir/archive/alc" <<'STUB'
case "$1" in
  --version) printf 'alc 2.0.1\n' ;;
  __install)
    [ "$2" = '--install-to' ] && [ "$4" = '--version' ] && [ "$5" = '2.0.1' ] || exit 90
    if IFS= read -r line; then printf 'payload consumed installer stdin\n' >&2; exit 91; fi
    printf '%s\n' "$*" > "$TEST_FIXTURE/publication"
    [ "${TEST_INSTALL_EXIT:-0}" = 0 ] || exit "$TEST_INSTALL_EXIT"
    cp "$0" "$3"
    chmod 0755 "$3"
    ;;
  *) exit 90 ;;
esac
STUB
chmod +x "$test_dir/archive/alc"
tar -czf "$test_dir/release.tar.gz" -C "$test_dir/archive" alc
if [ "$hash_command" = sha256sum ]; then
  digest=$(sha256sum "$test_dir/release.tar.gz" | awk '{print $1}')
else
  digest=$(shasum -a 256 "$test_dir/release.tar.gz" | awk '{print $1}')
fi

passed=0
fail() { printf 'FAIL: %s: %s\n' "$name" "$*" >&2; cat "$fixture/output" >&2; exit 1; }
assert_output() { grep -E "$1" "$fixture/output" >/dev/null || fail "missing output: $1"; }
assert_no_output() { if grep -E "$1" "$fixture/output" >/dev/null; then fail "unexpected output: $1"; fi; }
assert_calls() {
  actual=$(cat "$fixture/calls")
  [ "$actual" = "$1" ] || fail "expected calls [$1], got [$actual]"
}
pass() { passed=$((passed + 1)); printf 'PASS: %s\n' "$name"; }

new_case() {
  name=$1
  fixture="$test_dir/$name"
  mkdir -p "$fixture/bin" "$fixture/home" "$fixture/tmp"
  cp "$test_dir/utilities/"* "$fixture/bin/"
  : > "$fixture/calls"
  os=Linux uv_exit=0 after_version='1.10.0'
  no_pairmux=0 no_tmux=0 no_path=1 bad_checksum=0
  install_exit=0
  printf '#!%s\n' "$shell" > "$fixture/bin/uname"
  cat >> "$fixture/bin/uname" <<'STUB'
case "$1" in -s) printf '%s\n' "$TEST_OS" ;; -m) printf 'x86_64\n' ;; *) exit 90 ;; esac
STUB
  printf '#!%s\n' "$shell" > "$fixture/bin/curl"
  cat >> "$fixture/bin/curl" <<'STUB'
[ "$1 $2 $3" = '-fsSL --retry 3' ] && [ "$5" = '-o' ] || exit 90
case "$4" in
  */alc-*.tar.gz) cp "$TEST_ARCHIVE" "$6" ;;
  */checksums.txt)
    if [ "$TEST_BAD_CHECKSUM" = 1 ]; then digest=bad; else digest=$TEST_DIGEST; fi
    printf '%s  alc-%s-x86_64.tar.gz\n' "$digest" "$(printf '%s' "$TEST_OS" | awk '{print tolower($0)}')" > "$6"
    ;;
  *) exit 90 ;;
esac
STUB
  printf '#!%s\n' "$shell" > "$fixture/pairmux-stub"
  cat >> "$fixture/pairmux-stub" <<'STUB'
[ "$*" = 'version' ] || exit 90
if IFS= read -r line; then printf 'pairmux consumed stdin\n' >&2; exit 91; fi
cat "$TEST_FIXTURE/version"
exit "$(cat "$TEST_FIXTURE/pairmux-exit")"
STUB
  printf '0\n' > "$fixture/pairmux-exit"
  chmod +x "$fixture/bin/"* "$fixture/pairmux-stub"
}

with_pairmux() {
  printf '%s\n' "$1" > "$fixture/version"
  cp "$fixture/pairmux-stub" "$fixture/bin/pairmux"
}

# A fake uv: records its argv and, unless told to fail, puts a pairmux that
# reports $after_version on PATH (as uv tool install does via its bin dir).
with_uv() {
  printf '#!%s\n' "$shell" > "$fixture/bin/uv"
  cat >> "$fixture/bin/uv" <<'STUB'
printf 'uv %s\n' "$*" >> "$TEST_FIXTURE/calls"
[ -f "$ALC_INSTALL_DIR/alc" ] || { printf 'uv before alc install\n' >&2; exit 92; }
if IFS= read -r line; then printf 'uv consumed stdin\n' >&2; exit 91; fi
[ "$TEST_UV_EXIT" = 0 ] || exit "$TEST_UV_EXIT"
cp "$TEST_FIXTURE/pairmux-stub" "$TEST_FIXTURE/bin/pairmux"
printf '%s\n' "$TEST_AFTER_VERSION" > "$TEST_FIXTURE/version"
printf '0\n' > "$TEST_FIXTURE/pairmux-exit"
STUB
  chmod +x "$fixture/bin/uv"
}

run_installer() {
  result=0
  env -i PATH="$fixture/bin" HOME="$fixture/home" TMPDIR="$fixture/tmp" SHELL="$shell" \
    ALC_INSTALL_DIR="$fixture/home/bin" ALC_NO_PATH_UPDATE="$no_path" \
    ALC_NO_PAIRMUX_INSTALL="$no_pairmux" ALC_NO_TMUX_INSTALL="$no_tmux" \
    TEST_FIXTURE="$fixture" TEST_OS="$os" TEST_AFTER_VERSION="$after_version" \
    TEST_UV_EXIT="$uv_exit" TEST_INSTALL_EXIT="$install_exit" TEST_BAD_CHECKSUM="$bad_checksum" \
    TEST_ARCHIVE="$test_dir/release.tar.gz" TEST_DIGEST="$digest" \
    "$shell" < "$test_dir/install.sh" > "$fixture/output" 2>&1 || result=$?
  [ "$result" = 0 ] || fail "installer exited $result"
  [ -x "$fixture/home/bin/alc" ] || fail 'alc was not installed'
  [ -f "$fixture/publication" ] || fail 'installer did not invoke the hidden Rust publication command'
  canonical_bin=$(CDPATH= cd -- "$fixture/home/bin" && pwd -P)
  [ "$(cat "$fixture/publication")" = "__install --install-to $canonical_bin/alc --version 2.0.1" ] || fail 'installer sent incorrect publication arguments'
  [ ! -f "$fixture/home/.profile" ] || fail 'opted-out PATH changed'
  assert_output '^script completed$'
  assert_no_output 'consumed stdin'
  assert_no_output 'sudo'
}

ready='pairmux.*ready.*--mux'
uv_install='uv tool install --upgrade pairmux'

# Missing the dependency phase, or choosing the wrong uv arguments, fails
# these full-installer tests; fixture success alone cannot satisfy them.
new_case missing-with-uv
with_uv
run_installer
assert_calls "$uv_install"
assert_output "$ready"
pass

for version in '1.10.0' '1.10.1' '1.11.0' '2.0.0' '10.0.0' 'pairmux 1.10.0' 'v1.10.2' '1.10.0+build.5' '1.10.1-rc.1'; do
  new_case "compatible-$(printf '%s' "$version" | tr ' +' '--')"
  with_pairmux "$version"
  with_uv
  run_installer
  assert_calls ''
  assert_output "$ready"
  pass
done

for version in '1.9.0' '1.9.9' '1.8.9' '1.10.0-rc.1' '1.10.0-alpha' '0.99.99' '1.10' 'pairmux unknown' '' '1.10.0.1' '1.10.0rc1' '4294967296.0.0'; do
  new_case "upgrade-$(printf '%s' "$version" | tr ' ' '-')"
  with_pairmux "$version"
  with_uv
  run_installer
  assert_calls "$uv_install"
  assert_output "$ready"
  pass
done

new_case failed-version-command
with_pairmux '1.10.0'
printf '1\n' > "$fixture/pairmux-exit"
with_uv
run_installer
assert_calls "$uv_install"
assert_output "$ready"
pass

new_case opt-out
no_pairmux=1
with_uv
run_installer
assert_calls ''
assert_output 'ALC_NO_PAIRMUX_INSTALL=1'
assert_no_output "$ready"
pass

new_case opt-out-tmux-alias
no_tmux=1
with_uv
run_installer
assert_calls ''
assert_output 'ALC_NO_TMUX_INSTALL=1'
assert_no_output "$ready"
pass

new_case no-uv
run_installer
assert_calls ''
assert_output '[Ww]arning.*uv is not installed'
assert_output 'only alc --share --mux needs pairmux'
assert_output 'sharing works without it'
assert_output '^  uv tool install pairmux'
assert_output 'https://docs\.astral\.sh/uv/'
assert_output 'https://pairmux\.treeleaves30760\.com'
assert_no_output 'brew'
assert_no_output "$ready"
pass

new_case no-uv-old-pairmux
with_pairmux '1.9.0'
run_installer
assert_calls ''
assert_output '[Ww]arning.*older than 1\.10\.0'
assert_output '^  uv tool install pairmux'
assert_no_output "$ready"
pass

new_case mac-no-uv
os=Darwin
run_installer
assert_calls ''
assert_output '[Ww]arning.*uv is not installed'
assert_output '^  brew install --cask treeleaves30760/pairmux/pairmux$'
assert_output '^  uv tool install pairmux'
assert_no_output "$ready"
pass

new_case mac-uv-install
os=Darwin
with_uv
run_installer
assert_calls "$uv_install"
assert_output "$ready"
pass

new_case failed-uv
with_uv
uv_exit=42
run_installer
assert_calls "$uv_install"
assert_output '[Ww]arning.*pairmux installation with uv failed'
assert_output '^  uv tool install pairmux'
assert_no_output "$ready"
pass

new_case failed-uv-but-usable-after-reprobe
with_uv
# uv can finish installing the tool before a later step fails.
printf '\nexit 42\n' >> "$fixture/bin/uv"
run_installer
assert_calls "$uv_install"
assert_output '[Ww]arning.*pairmux'
assert_output "$ready"
pass

new_case still-missing-after-install
with_uv
# Simulate a successful uv that leaves pairmux off this PATH.
printf '\nrm -f "$TEST_FIXTURE/bin/pairmux"\n' >> "$fixture/bin/uv"
run_installer
assert_calls "$uv_install"
assert_output '[Ww]arning.*pairmux'
assert_output 'PATH'
assert_no_output "$ready"
pass

new_case still-old-after-install
with_pairmux '1.8.0'
with_uv
after_version='1.8.0'
run_installer
assert_calls "$uv_install"
assert_output '[Ww]arning.*pairmux'
assert_output 'PATH'
assert_no_output "$ready"
pass

new_case still-prerelease-after-install
with_uv
after_version='1.10.0-rc.2'
run_installer
assert_calls "$uv_install"
assert_output '[Ww]arning.*pairmux'
assert_no_output "$ready"
pass

new_case checksum-before-dependencies
with_uv
bad_checksum=1
if (run_installer) > "$fixture/failure" 2>&1; then
  fail 'corrupted archive was accepted'
fi
[ ! -e "$fixture/home/bin/alc" ] || fail 'alc was installed despite checksum mismatch'
assert_calls ''
assert_output 'checksum mismatch'
pass

new_case failed-publication-before-dependencies
with_uv
install_exit=42
if (run_installer) > "$fixture/failure" 2>&1; then
  fail 'failed hidden install transaction was reported as successful'
fi
[ -f "$fixture/publication" ] || fail 'publication command was not invoked'
[ ! -e "$fixture/home/bin/alc" ] || fail 'installer copied alc despite publication failure'
assert_calls ''
assert_output 'immutable installation did not complete'
assert_no_output 'Installed alc'
pass

printf 'Unix installer offline tests passed: %s\n' "$passed"
