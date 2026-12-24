fn main() {
    // Reruns when the messages on the bus might have changed.
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=../still-rest/src");
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    println!("cargo:rustc-env=STILL_BUILD={}-{now:x}", std::env::var("CARGO_PKG_VERSION").unwrap_or_default());
}
