#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod daemon;
mod logilinux;
mod permissions;

use commands::actions::{execute_command, execute_key_combo, execute_scroll, execute_shell_command};
use commands::devices::discover_devices;
use commands::display::{release_cached_keypad, set_key_image, set_key_images, set_screen_image};
use commands::events::{start_device_monitoring, stop_device_monitoring, stop_monitoring_sync};
use commands::file_dialog::{list_installed_applications, select_app_binary, select_python_file};
use commands::file_ops::save_config_file;
use commands::permissions::{check_permissions, request_elevation};
use commands::python_plugins::{
    get_plugin_status, run_python_plugin, scan_python_plugins, stop_python_plugin, PluginState,
};
use commands::window::get_active_window;
use daemon::{
    get_daemon_active_pages, get_daemon_status, set_daemon_enabled, start_daemon_if_enabled,
    stop_daemon, sync_daemon_state,
};

fn main() {
    if std::env::args().any(|arg| arg == "--daemon") {
        std::process::exit(daemon::run_daemon());
    }

    // Stop any running background daemon before the GUI takes ownership of the devices.
    stop_daemon();

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_shell::init())
        .manage(PluginState::default())
        .invoke_handler(tauri::generate_handler![
            discover_devices,
            check_permissions,
            request_elevation,
            start_device_monitoring,
            stop_device_monitoring,
            execute_key_combo,
            execute_command,
            execute_scroll,
            execute_shell_command,
            set_key_image,
            set_key_images,
            set_screen_image,
            get_active_window,
            save_config_file,
            scan_python_plugins,
            run_python_plugin,
            stop_python_plugin,
            get_plugin_status,
            select_python_file,
            select_app_binary,
            list_installed_applications,
            sync_daemon_state,
            get_daemon_status,
            set_daemon_enabled,
            get_daemon_active_pages,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application");

    app.run(|_app_handle, event| {
        if let tauri::RunEvent::Exit = event {
            // Release all device handles/grabs before handing off to the background daemon.
            stop_monitoring_sync();
            release_cached_keypad();
            start_daemon_if_enabled();
        }
    });
}
