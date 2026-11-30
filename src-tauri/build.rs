fn main() {
    // Only one app command exists, and only it is exposed to the Ops origin
    // (see capabilities/ops-remote.json). The remote page cannot reach the
    // file system, shell or notification APIs directly.
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .app_manifest(tauri_build::AppManifest::new().commands(&["wire_new"])),
    )
    .expect("failed to run tauri-build");
}
