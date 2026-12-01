// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

use std::{env, path::PathBuf};

fn main() {
    let library = pkg_config::probe_library("libevdev").expect("libevdev development files");
    let bindings = bindgen::Builder::default()
        .header_contents("wrapper.h", "#include <libevdev/libevdev.h>")
        .clang_args(
            library
                .include_paths
                .iter()
                .map(|p| format!("-I{}", p.display())),
        )
        .prepend_enum_name(false)
        .layout_tests(false)
        .generate_comments(false)
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()))
        .generate()
        .expect("generate libevdev bindings");
    bindings
        .write_to_file(PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("libevdev.rs"))
        .expect("write libevdev bindings");
}
