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
