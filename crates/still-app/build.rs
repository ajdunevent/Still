//! Needs `glib-compile-resources` on `PATH`.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR not set by cargo"));
    let resources = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources");
    let manifest = resources.join("still.gresource.xml");
    println!("cargo:rerun-if-changed={}", resources.display());
    let status = Command::new("glib-compile-resources")
        .arg(&manifest)
        .arg(format!("--target={}", out_dir.join("still.gresource").display()))
        .arg(format!("--sourcedir={}", resources.display()))
        .status()
        .expect("failed to run glib-compile-resources");
    assert!(status.success(), "glib-compile-resources failed");
}
