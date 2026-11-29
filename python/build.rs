// SPDX-License-Identifier: BSD-2-Clause

use std::{fs, path::Path};

fn main() {
    let manifest = if Path::new("pyproject.toml").is_file() {
        "pyproject.toml"
    } else {
        "../pyproject.toml"
    };
    println!("cargo:rerun-if-changed={manifest}");
    let contents = fs::read_to_string(manifest).expect("Python project manifest must be readable");
    let version = contents
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once('=')?;
            (name.trim() == "version")
                .then(|| value.trim().strip_prefix('"')?.split_once('"').map(|v| v.0))
                .flatten()
        })
        .expect("Python project manifest must contain a quoted version");
    println!("cargo:rustc-env=TESSERA_PY_VERSION={version}");
}
