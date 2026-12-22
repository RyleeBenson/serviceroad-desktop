fn main() {
    // Three app commands come from the Wire watcher, and only they are
    // exposed to the Ops origin (see capabilities/ops-remote.json): report new
    // tickets, and report that the session ran out or came back. Each only
    // shows a notification or clears a flag. The remote page cannot reach the
    // file system, shell or notification APIs directly.
    // page_theme (also Ops origin) only switches the title bar light or dark.
    // choose_workspace is for the local loading screen's
    // first-run choice only (capabilities/local-first-run.json), and so is
    // carry_session (moves a session from the old Ops address to the new one).
    // print_page (Ops origin) only opens the print panel for the page itself.
    // computer_pick and computer_read (Ops origin, main window): the setup
    // assistant's "Set up from this computer". Pick shows the system folder
    // chooser; read hands over one file inside the folder the person picked
    // (src/computer.rs, crates/sr-agent scan).
    // update_restart (Ops origin, the update bar) only installs an update the
    // app already downloaded and checked against the update key.
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .app_manifest(tauri_build::AppManifest::new().commands(&["wire_new", "wire_signed_out", "wire_signed_in", "page_theme", "choose_workspace", "carry_session", "update_restart", "print_page", "computer_pick", "computer_read",
            // src/desk.rs. The page (ops-remote.json): link, a summary, open the app's window, read for setup what was opened.
            "desk_state", "desk_link", "desk_linked", "desk_open", "desk_scan", "desk_read", "desk_show",
            // Only the app's own two windows (computer-window.json, ask-window.json): grant, take back, allow, deny.
            "desk_view", "desk_pick", "desk_save", "desk_close", "desk_forget", "desk_unlink", "desk_question", "desk_answer",
            // src/local_tools.rs. Only the app's own Local tools window (tools-window.json). tools_open only shows that window.
            "tools_open", "tools_view", "tools_find", "tools_import", "tools_add", "tools_switch", "tools_remove", "tools_forget", "tools_close"])),
    )
    .expect("failed to run tauri-build");
}
