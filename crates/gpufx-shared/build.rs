//! Copies std-<hash>.dll from the toolchain next to the executables: this dylib, and so every
//! executable that uses it, links std dynamically.

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_WINDOWS").is_err() {
        return;
    }
    let rustc = env::var_os("RUSTC").expect("RUSTC");
    let output = Command::new(rustc).args(["--print", "target-libdir"]).output().expect("run rustc --print target-libdir");
    assert!(output.status.success(), "rustc --print target-libdir failed");
    let lib_dir = PathBuf::from(String::from_utf8(output.stdout).expect("UTF-8 path").trim());
    // The DLL sits in <sysroot>/bin on Windows; target-libdir has the import library only.
    let bin_dir = lib_dir.ancestors().nth(4).expect("target-libdir is <sysroot>/lib/rustlib/<target>/lib").join("bin");

    // OUT_DIR is target/<profile>/build/<crate>-<hash>/out; executables are in target/<profile>.
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let profile_dir = out_dir.ancestors().nth(3).expect("OUT_DIR is nested under target/<profile>");
    let mut copied = false;
    for dir in [&bin_dir, &lib_dir] {
        let Ok(entries) = fs::read_dir(dir) else { continue };
        for entry in entries {
            let path = entry.expect("directory entry").path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_owned();
            if name.starts_with("std-") && name.ends_with(".dll") {
                // Build scripts running at the same time may have the copy there loaded; it is the same file.
                let target = profile_dir.join(&name);
                let same = fs::metadata(&target).ok().zip(fs::metadata(&path).ok()).is_some_and(|(a, b)| a.len() == b.len());
                if !same {
                    fs::copy(&path, &target).expect("copy std DLL");
                }
                copied = true;
            }
        }
        if copied {
            return;
        }
    }
    panic!("no std-*.dll in {} or {}", bin_dir.display(), lib_dir.display());
}
