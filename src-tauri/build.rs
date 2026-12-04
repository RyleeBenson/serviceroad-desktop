fn main() {
    // Three app commands exist, all from the Wire watcher, and only they are
    // exposed to the Ops origin (see capabilities/ops-remote.json): report new
    // tickets, and report that the session ran out or came back. Each only
    // shows a notification or clears a flag. The remote page cannot reach the
    // file system, shell or notification APIs directly.
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .app_manifest(tauri_build::AppManifest::new().commands(&["wire_new", "wire_signed_out", "wire_signed_in"])),
    )
    .expect("failed to run tauri-build");
}
