// Builds the Apple on-device helper (apple/typist-helper.swift) into binaries/ before tauri-build checks
// the externalBin list, so it ships inside the app and is signed with it.
use std::path::Path;
use std::process::Command;

/// *out* was built from *src* and *src* hasn't changed since: skip swiftc. A stub written after a
/// failed swiftc is never fresh, so the next build tries swiftc again.
fn fresh(out: &Path, src: &str) -> bool {
    let modified = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let mut head = [0u8; 2];
    let stub = std::fs::File::open(out).and_then(|mut f| std::io::Read::read_exact(&mut f, &mut head)).map(|_| &head == b"#!").unwrap_or(true);
    !stub && matches!((modified(out), modified(Path::new(src))), (Some(o), Some(s)) if o > s)
}

fn stub(out: &Path, body: &str) {
    std::fs::write(out, format!("#!/bin/sh\necho '{body}'\n")).expect("stub helper");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(out, std::fs::Permissions::from_mode(0o755)).expect("stub mode");
    }
}

fn main() {
    println!("cargo:rerun-if-changed=apple/typist-helper.swift");
    let target = std::env::var("TARGET").unwrap_or_default();
    std::fs::create_dir_all("binaries").expect("binaries dir");
    let out = Path::new("binaries").join(format!("typist-helper-{target}"));
    let unavailable = r#"{"available": false, "reason": "unavailable"}"#;
    if target.contains("apple-darwin") {
        let built = fresh(&out, "apple/typist-helper.swift")
            || Command::new("/usr/bin/xcrun").args(["swiftc", "-O", "-o"]).arg(&out).arg("apple/typist-helper.swift").status().map(|s| s.success()).unwrap_or(false);
        if !built {
            // No Swift 6 SDK on this build host: a helper that reports itself unavailable, so the
            // app still bundles and Settings says why.
            stub(&out, unavailable);
            println!("cargo:warning=typist-helper.swift did not build; the app ships a stub that reports Apple's model unavailable");
        }
    } else if !out.exists() {
        // Off macOS tauri-build still requires the externalBin; written once so its mtime stays put.
        stub(&out, unavailable);
    }
    tauri_build::build()
}
