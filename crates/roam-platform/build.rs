//! Builds the notifier app's executable (notifier/main.swift) when the
//! target is macOS, so the roam binary can carry it (see src/notifier.rs).
//!
//! Without `swiftc` the build goes on and roam falls back to `osascript`
//! notifications, unless `ROAM_REQUIRE_NOTIFIER=1` (the release builds) makes
//! that an error.

use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo::rustc-check-cfg=cfg(roam_notifier)");
    println!("cargo::rerun-if-changed=notifier/main.swift");
    println!("cargo::rerun-if-changed=notifier/roam.icns");
    println!("cargo::rerun-if-env-changed=ROAM_REQUIRE_NOTIFIER");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let required = env::var("ROAM_REQUIRE_NOTIFIER").as_deref() == Ok("1");
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        Ok("x86_64") => "x86_64",
        other => {
            let message = format!("no notifier for target arch {other:?}");
            if required {
                panic!("{message}");
            }
            println!("cargo::warning={message}; notifications use osascript");
            return;
        }
    };
    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("roam-notify");
    let built = Command::new("swiftc")
        .args(["-O", "-target", &format!("{arch}-apple-macos13.0"), "-o"])
        .arg(&out)
        .arg("notifier/main.swift")
        .status();
    match built {
        Ok(status) if status.success() => println!("cargo::rustc-cfg=roam_notifier"),
        result => {
            let message = format!("could not build the notifier with swiftc: {result:?}");
            if required {
                panic!("{message}");
            }
            println!("cargo::warning={message}; notifications use osascript");
        }
    }
}
