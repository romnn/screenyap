//! Links the static GStreamer on Linux, with its plugins and the codecs behind them.

fn main() -> Result<(), String> {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return Ok(());
    }
    println!("cargo::rerun-if-changed=build.rs");
    // Links again when `task build:gstreamer` has replaced the libraries.
    println!("cargo::rerun-if-changed=../../target/gstreamer/lib");
    pkg_config::Config::new()
        .statik(true)
        .probe("gstreamer-full-1.0")
        .map_err(|err| format!("run `task build:gstreamer` first: {err}"))?;
    // The plugin for NVIDIA's encoder is C++, which its pkg-config file does not say.
    println!("cargo::rustc-link-lib=stdc++");
    Ok(())
}
