#!/bin/bash
# package.sh <output directory>: the packages, built with the SDK
set -euo pipefail
cd "$(dirname "$0")/.."
# shellcheck source=/dev/null
. "$ASTEROID_SDK_ENV"

# From the environment above.
: "${sdk_work:?}" "${sdk_host_path:?}" "${SDKTARGETSYSROOT:?}"
out=$1
files=layer/recipes-assist/assistd/files
version=$(sdk_version layer/recipes-assist/assistd/assistd_git.bb)

sdk_cmake app "$sdk_work/app" "$sdk_work/root-app"
sdk_ipk .github/packages/asteroid-assist "$sdk_work/root-app" "$version" "$out"

root=$sdk_work/root-daemon
# sdk_cargo takes away those without the name of the target; libpulse is in the SDK.
export PKG_CONFIG_SYSROOT_DIR_armv7_unknown_linux_gnueabihf=$SDKTARGETSYSROOT
export PKG_CONFIG_LIBDIR_armv7_unknown_linux_gnueabihf=$SDKTARGETSYSROOT/usr/lib/pkgconfig
sdk_cargo --manifest-path daemon/Cargo.toml --target-dir "$sdk_work/cargo"
install -Dm 755 -t "$root/usr/bin" "$sdk_work/cargo/armv7-unknown-linux-gnueabihf/release/assistd"
install -Dm 644 -t "$root/usr/lib/systemd/user" $files/assistd.service
install -d "$root/usr/lib/systemd/user/default.target.wants"
ln -s ../assistd.service "$root/usr/lib/systemd/user/default.target.wants/assistd.service"
install -Dm 644 -t "$root/usr/share/dbus-1/services" $files/org.asteroidos.Assist.service
install -Dm 644 -t "$root/etc/mce" $files/70-assist.conf

# The licenses of what is linked into the daemon
licenses=$root/usr/share/licenses/assistd
about=cargo-about-0.9.3-x86_64-unknown-linux-musl
sdk_fetch 3ad1e94ea1e63d69d1961f4fb15ccbbe9575d906111f96d2cb4dce6df48f71b4 \
    "https://github.com/EmbarkStudios/cargo-about/releases/download/0.9.3/$about.tar.gz" "$sdk_work/about.tar.gz"
tar -C "$sdk_work" -xf "$sdk_work/about.tar.gz"
install -d "$licenses"
(
    # The toolchain of sdk_cargo
    export PATH=$sdk_host_path RUSTUP_TOOLCHAIN=1.94.1
    unset LD_LIBRARY_PATH
    "$sdk_work/$about/cargo-about" generate --locked -c .github/about.toml --manifest-path daemon/Cargo.toml \
        -o "$sdk_work/crates.txt" .github/about.hbs
    # A template instead of the text of the crate
    if grep -n '<copyright holders>' "$sdk_work/crates.txt"; then exit 1; fi
    gzip -nc "$sdk_work/crates.txt" > "$licenses/crates.txt.gz"
    gzip -nc "$(rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html" > "$licenses/rust-std.html.gz"
)
sdk_ipk .github/packages/assistd "$root" "$version" "$out"
