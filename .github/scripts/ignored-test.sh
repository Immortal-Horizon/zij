#!/bin/sh
set -eu
package=$1
shift
case "$1" in
    --lib) name=$2; set -- --lib ;;
    --test) name=$3; set -- --test "$2" ;;
    *) exit 2 ;;
esac
run() {
    cargo test --locked --color never -p "$package" "$@"
}
list=$(run "$@" -- --ignored --exact "$name" --list)
printf '%s\n' "$list"
if [ "$(printf '%s\n' "$list" | grep -Fxc "$name: test")" != 1 ]; then
    echo "Missing or ambiguous ignored test: $package $name" >&2
    exit 1
fi
log=$(mktemp)
trap 'rm -f "$log"' EXIT
if ! run "$@" -- --ignored --exact "$name" --test-threads=1 >"$log"; then
    tail -n +1 "$log"
    exit 1
fi
tail -n +1 "$log"
grep -q '^test result: ok\. 1 passed; 0 failed; 0 ignored;' "$log"
