use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let resources_dir = manifest_dir.join("src/resources");
    let ui_out_dir = out_dir.join("ui");

    fs::create_dir_all(&ui_out_dir).expect("failed to create ui output directory");

    let blp_files = [
        "window.blp",
        "sidebar.blp",
        "empty_state.blp",
        "preferences.blp",
        "import_options.blp",
        "shortcuts-dialog.blp",
    ];
    for blp in blp_files {
        let input = resources_dir.join(blp);
        let output = ui_out_dir.join(blp.replace(".blp", ".ui"));
        println!("cargo:rerun-if-changed={}", input.display());

        let status = Command::new("blueprint-compiler")
            .args([
                "compile",
                "--output",
                output.to_str().unwrap(),
                input.to_str().unwrap(),
            ])
            .status()
            .expect("failed to run blueprint-compiler (ensure .venv/bin is on PATH)");
        assert!(status.success(), "blueprint-compiler failed on {blp}");
    }

    let css_in = resources_dir.join("style.css");
    let css_out = out_dir.join("style.css");
    println!("cargo:rerun-if-changed={}", css_in.display());
    fs::copy(&css_in, &css_out).expect("failed to copy style.css to OUT_DIR");

    let icon_out_dir = out_dir.join("icons/scalable/actions");
    fs::create_dir_all(&icon_out_dir).expect("failed to create icon output directory");
    let funnel_in = resources_dir.join("icons/funnel-symbolic.svg");
    let funnel_out = icon_out_dir.join("funnel-symbolic.svg");
    println!("cargo:rerun-if-changed={}", funnel_in.display());
    fs::copy(&funnel_in, &funnel_out).expect("failed to copy funnel-symbolic.svg to OUT_DIR");

    let app_icon_128_dir = out_dir.join("icons/128x128/apps");
    let app_icon_512_dir = out_dir.join("icons/512x512/apps");
    fs::create_dir_all(&app_icon_128_dir).expect("failed to create 128px app icon dir");
    fs::create_dir_all(&app_icon_512_dir).expect("failed to create 512px app icon dir");

    let logo_128_in = resources_dir.join("icons/offload-logo.png");
    let logo_512_in = resources_dir.join("icons/io.github.ranjandas.Offload.png");
    println!("cargo:rerun-if-changed={}", logo_128_in.display());
    println!("cargo:rerun-if-changed={}", logo_512_in.display());
    fs::copy(
        &logo_128_in,
        app_icon_128_dir.join("io.github.ranjandas.Offload.png"),
    )
    .expect("failed to copy 128px app icon");
    fs::copy(
        &logo_512_in,
        app_icon_512_dir.join("io.github.ranjandas.Offload.png"),
    )
    .expect("failed to copy 512px app icon");

    let gresource_xml = resources_dir.join("offload.gresource.xml");
    let gresource_out = out_dir.join("offload.gresource");
    println!("cargo:rerun-if-changed={}", gresource_xml.display());

    let status = Command::new("glib-compile-resources")
        .arg("--sourcedir")
        .arg(&out_dir)
        .arg("--target")
        .arg(&gresource_out)
        .arg(&gresource_xml)
        .status()
        .expect("failed to run glib-compile-resources");
    assert!(status.success(), "glib-compile-resources failed");
}
