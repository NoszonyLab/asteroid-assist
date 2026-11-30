#!/bin/bash
# package.sh <output directory>: the packages, built with the SDK
set -euo pipefail
cd "$(dirname "$0")/.."
# shellcheck source=/dev/null
. "$ASTEROID_SDK_ENV"

# From the environment above.
: "${sdk_work:?}" "${SDKTARGETSYSROOT:?}"
out=$1
files=layer/recipes-assist/assistd/files
version=$(sdk_version layer/recipes-assist/assistd/assistd_git.bb)

sdk_cmake app "$sdk_work/app" "$sdk_work/root-app"
sdk_text "$sdk_work/root-app" asteroid-assist COPYING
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

sdk_licenses "$root" assistd daemon/Cargo.toml
sdk_text "$root" assistd COPYING
sdk_ipk .github/packages/assistd "$root" "$version" "$out"
