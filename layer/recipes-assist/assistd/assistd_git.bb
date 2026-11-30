SUMMARY = "Home Assistant Assist daemon for AsteroidOS"
HOMEPAGE = "https://github.com/NoszonyLab/asteroid-assist"
LICENSE = "GPL-3.0-or-later"
LIC_FILES_CHKSUM = "file://COPYING;md5=1ebbd3e34237af26da5dc08a4e440464"

SRC_URI = "${ASSIST_SRC_URI} \
           file://assistd.service \
           file://org.asteroidos.Assist.service \
           file://70-assist.conf \
"
SRCREV = "${AUTOREV}"
PV = "0.1.0+git"
require assistd-crates.inc

inherit cargo pkgconfig

DEPENDS += "pulseaudio"

RDEPENDS:${PN} += "ca-certificates"

CARGO_SRC_DIR = "daemon"

do_install:append() {
    install -Dm 0644 ${UNPACKDIR}/assistd.service ${D}${systemd_user_unitdir}/assistd.service
    install -d ${D}${systemd_user_unitdir}/default.target.wants
    ln -s ../assistd.service ${D}${systemd_user_unitdir}/default.target.wants/assistd.service
    install -Dm 0644 ${UNPACKDIR}/org.asteroidos.Assist.service \
        ${D}${datadir}/dbus-1/services/org.asteroidos.Assist.service
    install -Dm 0644 ${UNPACKDIR}/70-assist.conf ${D}${sysconfdir}/mce/70-assist.conf
}

FILES:${PN} += "${systemd_user_unitdir} ${datadir}/dbus-1"
CONFFILES:${PN} = "${sysconfdir}/mce/70-assist.conf"
