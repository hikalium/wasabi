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

# The apps are in a workspace of their own, and the library that they
# use is in neither workspace, so the commands above do not reach
# them. Check the library for the target that the apps are built for.
if [ -f ./app/Cargo.toml ] ; then
    (cd app && cargo fmt --check && cargo clippy -- -D warnings)
fi
if [ -f ./noli/Cargo.toml ] ; then
    (cd noli && cargo fmt --check &&
        cargo clippy --target x86_64-unknown-none -- -D warnings)
fi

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
rm -rf mnt && cargo test
echo "## This looks OK ;)"
