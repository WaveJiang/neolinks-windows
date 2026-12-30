use std::{env, process::Command};

fn main() {
    for file in [
        "resources.py",
        "Cargo.toml",
        "tools/batches.py",
        "assets/neolinks-icon.png",
        "assets/neolinks.ico",
        "assets/neolinks-wordmark.png",
        "THIRD_PARTY_NOTICES.txt",
    ] {
        println!("cargo:rerun-if-changed={file}");
    }
    let out = env::var("OUT_DIR").unwrap();
    assert!(Command::new("python")
        .args(["resources.py", &out])
        .status()
        .unwrap()
        .success());
    let (tool, args, object) = if env::var("CARGO_CFG_TARGET_ENV").unwrap() == "msvc" {
        ("rc", vec!["/nologo", "viewer.rc"], "viewer.res")
    } else {
        (
            "windres",
            vec!["-i", "viewer.rc", "-O", "coff", "-o", "viewer.o"],
            "viewer.o",
        )
    };
    assert!(Command::new(tool)
        .current_dir(&out)
        .args(args)
        .status()
        .unwrap()
        .success());
    println!("cargo:rustc-link-arg={out}/{object}");
}
