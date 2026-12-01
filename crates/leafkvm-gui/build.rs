// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

fn main() {
    let library = pkg_config::probe_library("libsystemd").expect("libsystemd development files");
    let bindings = bindgen::Builder::default()
        .header_contents("wrapper.h", "#include <systemd/sd-bus.h>")
        .clang_args(
            library
                .include_paths
                .iter()
                .map(|p| format!("-I{}", p.display())),
        )
        .allowlist_function("sd_bus_.*")
        .layout_tests(false)
        .generate_comments(false)
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()))
        .generate()
        .expect("generate sd-bus bindings");
    bindings
        .write_to_file(
            std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("systemd.rs"),
        )
        .expect("write sd-bus bindings");

    let translation_dir = concat!(env!("CARGO_MANIFEST_DIR"), "/lang/");
    println!("cargo:rerun-if-changed={}", translation_dir);
    // The MCP server's element introspection (ids, source locations)
    // needs the compiler to embed debug info into the generated UI code.
    let mcp = std::env::var_os("CARGO_FEATURE_MCP").is_some();
    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent-dark".into())
        .with_bundled_translations(translation_dir)
        .with_debug_info(mcp);
    slint_build::compile_with_config("ui/app-window.slint", config).expect("Slint build failed");
}
