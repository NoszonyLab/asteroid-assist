#!/usr/bin/env python3
"""Writes the crates of daemon/Cargo.lock into the recipe of assistd."""

import pathlib
import tomllib

root = pathlib.Path(__file__).resolve().parent.parent
lock = tomllib.loads((root / "daemon/Cargo.lock").read_text())
crates = [package for package in lock["package"] if "source" in package]
lines = ["# Generated from daemon/Cargo.lock", "", 'SRC_URI += " \\']
lines += [f"    crate://crates.io/{crate['name']}/{crate['version']} \\" for crate in crates]
lines += ['"', ""]
lines += [
    f'SRC_URI[{crate["name"]}-{crate["version"]}.sha256sum] = "{crate["checksum"]}"' for crate in crates
]
(root / "layer/recipes-assist/assistd/assistd-crates.inc").write_text("\n".join(lines) + "\n")
