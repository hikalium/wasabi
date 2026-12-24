#!/bin/bash -e
PROJ_ROOT="$(dirname $(dirname ${BASH_SOURCE:-$0}))"
cd "${PROJ_ROOT}"

if ! [ -f ./Cargo.toml ] ; then
    echo "## ./Cargo.toml not populated yet. Skip checking."
    exit 0
fi

echo "Checking: `git show --oneline -s HEAD`"

cargo fmt --check
cargo clippy -- -D warnings -A clippy::empty-loop
# The apps and their library are out of the workspace of the OS, so
# the commands above do not see them. The library is checked both for
# WasabiOS and for this machine, where its unit tests run. The tests
# need the standard library, so build that from its source as well,
# in place of the crates that .cargo/config.toml lists for the OS.
HOST_ARGS="--target $(rustc -vV | sed -n 's/^host: //p') -Zbuild-std=std,test"
(cd noli && cargo fmt --check)
(cd noli && cargo clippy --target x86_64-unknown-none -- -D warnings)
(cd noli && cargo clippy ${HOST_ARGS} --all-targets -- -D warnings)
(cd app && cargo fmt --check)
(cd app && cargo clippy -- -D warnings)

if [ "${SKIP_TEST}" = "1" ] ; then
    echo "## SKIP_TEST env var is set to 1. Skip running tests."
    exit 0
fi

if git show --oneline -s HEAD | grep 'SKIP_TEST:' ; then
    echo "## SKIP_TEST: marker found. Skip running tests."
    exit 0
fi

# Delete mnt (especially mnt/NvVars) to avoid some stateful issues
# (e.g. boot into EFI shell instead of OS)
rm -rf mnt

cargo build
(cd noli && cargo test ${HOST_ARGS})
rm -rf mnt && cargo test
# Boot the OS itself and use it from the outside, as a person would.
(cd tools/boot_test && cargo test --quiet && cargo run --quiet)
echo "## This looks OK ;)"
