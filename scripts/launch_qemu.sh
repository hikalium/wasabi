#!/bin/bash -e
PROJ_ROOT="$(dirname $(dirname ${BASH_SOURCE:-$0}))"
cd "${PROJ_ROOT}"

PATH_TO_EFI="$1"
rm -rf mnt
mkdir -p mnt/EFI/BOOT/
cp ${PATH_TO_EFI} mnt/EFI/BOOT/BOOTX64.EFI
# QEMU shows mnt/ to the OS as the EFI system partition, so the apps
# put there are files that the OS can read. Build them with the
# toolchain that app/ names, not with what cargo hands down to this
# runner.
(cd app && env -u RUSTUP_TOOLCHAIN -u CARGO cargo build --quiet --release)
find app/target/x86_64-unknown-none/release \
  -maxdepth 1 -type f -executable -exec cp {} mnt/ \;
cp default/* mnt/
# scripts/run_with_app.sh names one more app, built somewhere else.
if [ -f "${WITH_APP_BIN}" ]; then
  cp "${WITH_APP_BIN}" mnt/
fi
set +e
mkdir -p log

# Prefer the patched QEMU (with usb-ncm) bundled in the wasabi_devtools
# sibling directory if it is present; otherwise fall back to the
# qemu-system-x86_64 found on PATH.
QEMU=qemu-system-x86_64
BUNDLED_QEMU="../wasabi_devtools/qemu/bin/qemu-system-x86_64"
if [ -x "${BUNDLED_QEMU}" ]; then
  QEMU="${BUNDLED_QEMU}"
  echo "Using bundled QEMU: ${BUNDLED_QEMU}"
fi

# The network device of the OS is usb-ncm, which only the patched QEMU
# has. The QEMU that distributions package has usb-net instead, which
# the OS drives as a CDC ECM device.
USB_NIC=usb-ncm
if ! "${QEMU}" -device help 2>/dev/null | grep -q '"usb-ncm"'; then
  USB_NIC=usb-net
  echo "This QEMU has no usb-ncm; using usb-net"
fi

# Attach the simple HTTP server of tests/http_get.rs to the guest network:
# QEMU runs it for every connection to 10.0.2.100:80. It is a program for
# the host, so build it with the toolchain its own directory names, not
# the one that cargo hands down to this runner. Without it the OS still
# boots; only that test fails.
NETDEV="user,id=usbnet0,hostfwd=tcp:127.0.0.1:2323-:23"
if (cd tools/http_test_server && \
    env -u RUSTUP_TOOLCHAIN -u CARGO cargo build --quiet --release); then
  HTTP_TEST_SERVER="$(echo tools/http_test_server/target/*/release/http_test_server)"
  NETDEV="${NETDEV},guestfwd=tcp:10.0.2.100:80-cmd:${HTTP_TEST_SERVER}"
else
  echo "Could not build tools/http_test_server; starting without it"
fi

# Open the gtk window only when there is a display to show it on.
# Headless runs (CI, check.sh over ssh) get no window at all: left to
# its default, the QEMU of a Linux distribution tries gtk there and
# stops with "gtk initialization failed".
# The gtk backend is not built into the macOS (cocoa) QEMU, so macOS
# keeps the default display of QEMU.
DISPLAY_OPTS=()
if [ "$(uname)" != "Darwin" ]; then
  if [ -n "${DISPLAY}${WAYLAND_DISPLAY}" ]; then
    DISPLAY_OPTS=(-display gtk,grab-on-hover=on)
  else
    DISPLAY_OPTS=(-display none)
  fi
fi

# The -qmp line below lets the tests that use the mouse tell QEMU to
# move it (tests/common/mod.rs): QEMU listens for QMP commands on port
# 2346 of this machine, where the OS can connect through the gateway of
# its network.
"${QEMU}" \
  -m 4G \
  -bios third_party/ovmf/RELEASEX64_OVMF.fd \
  -machine q35 \
  "${DISPLAY_OPTS[@]}" \
  -drive format=raw,file=fat:rw:mnt \
  -monitor telnet:0.0.0.0:2345,server,nowait,logfile=log/qemu_monitor.txt \
  -qmp tcp:127.0.0.1:2346,server,nowait \
  -chardev stdio,id=char_com1,mux=on,logfile=log/com1.txt \
  -serial chardev:char_com1 \
  -device qemu-xhci \
  -device usb-kbd \
  -device usb-tablet \
  -netdev "${NETDEV}" \
  -device "${USB_NIC}",netdev=usbnet0 \
  -object filter-dump,id=usbnet0_dump,netdev=usbnet0,file=log/usbnet0.pcap \
  -device isa-debug-exit,iobase=0xf4,iosize=0x01
RETCODE=$?
set -e
if [ $RETCODE -eq 0 ]; then
  exit 0
elif [ $RETCODE -eq 3 ]; then
  printf "\nPASS\n"
  exit 0
else
  printf "\nFAIL: QEMU returned $RETCODE\n"
  exit 1
fi
