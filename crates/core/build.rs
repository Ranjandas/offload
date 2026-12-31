use std::env;
use std::path::PathBuf;
use std::process::Command;

fn pkg_config(args: &[&str]) -> Vec<String> {
    let output = Command::new("pkg-config")
        .args(args)
        .output()
        .expect("pkg-config must be installed to build offload-core with libgphoto2");
    assert!(
        output.status.success(),
        "pkg-config {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("pkg-config output must be UTF-8")
        .split_whitespace()
        .map(str::to_string)
        .collect()
}

fn main() {
    println!("cargo:rerun-if-changed=src/gphoto2_shim.c");
    println!("cargo:rerun-if-changed=build.rs");

    let cflags = pkg_config(&["--cflags", "libgphoto2"]);
    let libs = pkg_config(&["--libs", "libgphoto2"]);

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    let obj_path = out_dir.join("gphoto2_shim.o");
    let lib_path = out_dir.join("liboffload_gphoto2_shim.a");

    let compiler = env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let status = Command::new(&compiler)
        .arg("-O2")
        .arg("-Wall")
        .arg("-Wextra")
        .arg("-fPIC")
        .args(&cflags)
        .arg("-c")
        .arg("src/gphoto2_shim.c")
        .arg("-o")
        .arg(&obj_path)
        .status()
        .expect("failed to execute C compiler for gphoto2_shim.c");
    assert!(status.success(), "failed to compile src/gphoto2_shim.c");

    let archiver = env::var("AR").unwrap_or_else(|_| "ar".to_string());
    let status = Command::new(&archiver)
        .args(["rcs"])
        .arg(&lib_path)
        .arg(&obj_path)
        .status()
        .expect("failed to execute archiver for liboffload_gphoto2_shim.a");
    assert!(
        status.success(),
        "failed to create liboffload_gphoto2_shim.a"
    );

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=offload_gphoto2_shim");

    for flag in libs {
        if let Some(path) = flag.strip_prefix("-L") {
            println!("cargo:rustc-link-search=native={path}");
        } else if let Some(name) = flag.strip_prefix("-l") {
            println!("cargo:rustc-link-lib={name}");
        }
    }
}
