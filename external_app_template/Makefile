# Builds an app for WasabiOS that is kept out of this repository.
# Put this file at the top directory of the app, next to its
# Cargo.toml, and run `make build`. The app is then built as
# target/x86_64-unknown-none/release/<the name of the app>.

TARGET=x86_64-unknown-none
# An app starts from the function named `entry`, which entry_point!
# of the noli library defines.
RUSTFLAGS=-C link-arg=--entry=entry

.PHONY : build
build :
	rustup target add $(TARGET)
	RUSTFLAGS='$(RUSTFLAGS)' cargo build --target $(TARGET) --release
