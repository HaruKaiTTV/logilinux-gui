use crate::commands::actions::{run_command, run_key_combo, run_scroll};
use crate::commands::display::{release_cached_keypad, upload_screen_jpeg_bytes};
use crate::logilinux;
use base64::{engine::general_purpose, Engine as _};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::os::unix::io::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, SystemTime};

const DAEMON_SERVICE_NAME: &str = "logilinux-daemon.service";
const MAX_PAGES: u32 = 5;

static DAEMON_STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_termination_signal(_sig: libc::c_int) {
    DAEMON_STOP.store(true, Ordering::SeqCst);
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionConfig {
    pub min_volume: Option<f64>,
    pub max_volume: Option<f64>,
    pub sensitivity: Option<f64>,
    pub min_brightness: Option<f64>,
    pub max_brightness: Option<f64>,
    pub brightness_sensitivity: Option<f64>,
    pub workspace_number: Option<u32>,
    pub key_combo: Option<String>,
    pub allow_hold: Option<bool>,
    pub custom_command: Option<String>,
    pub key_combo_mode: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonAction {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub category: String,
    pub command: Option<String>,
    pub key_combo: Option<String>,
    pub config: Option<ActionConfig>,
}

pub type PageButtonMappings = HashMap<String, Option<DaemonAction>>;
pub type AppPageMappings = HashMap<String, PageButtonMappings>;
pub type DeviceAppMappings = HashMap<String, AppPageMappings>;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonState {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_all_apps")]
    pub active_app: String,
    #[serde(default = "default_dial_sensitivity")]
    pub dial_sensitivity: f64,
    #[serde(default)]
    pub active_pages: HashMap<String, u32>,
    #[serde(default)]
    pub mappings: HashMap<String, DeviceAppMappings>,
}

fn default_version() -> u32 {
    1
}

fn default_true() -> bool {
    true
}

fn default_all_apps() -> String {
    "All Apps".to_string()
}

fn default_dial_sensitivity() -> f64 {
    1.0
}

impl Default for DaemonState {
    fn default() -> Self {
        let mut active_pages = HashMap::new();
        active_pages.insert("All Apps".to_string(), 1);
        Self {
            version: 1,
            enabled: true,
            active_app: "All Apps".to_string(),
            dial_sensitivity: 1.0,
            active_pages,
            mappings: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonPageScreen {
    pub app: String,
    pub page: u32,
    pub jpeg_base64: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonStateSyncPayload {
    pub enabled: Option<bool>,
    pub active_app: String,
    pub dial_sensitivity: Option<f64>,
    pub active_pages: HashMap<String, u32>,
    pub mappings: HashMap<String, DeviceAppMappings>,
    pub page_screens: Vec<DaemonPageScreen>,
    pub blank_screen_jpeg_base64: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonStatus {
    pub enabled: bool,
    pub running: bool,
    pub pid: Option<u32>,
}

fn config_dir() -> PathBuf {
    if let Ok(sudo_user) = env::var("SUDO_USER") {
        if !sudo_user.trim().is_empty() {
            return PathBuf::from(format!("/home/{}/.config/logilinux", sudo_user));
        }
    }
    if let Ok(xdg_config) = env::var("XDG_CONFIG_HOME") {
        if !xdg_config.trim().is_empty() {
            return PathBuf::from(xdg_config).join("logilinux");
        }
    }
    if let Ok(home) = env::var("HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home).join(".config").join("logilinux");
        }
    }
    PathBuf::from("/tmp/logilinux-config")
}

fn runtime_dir() -> PathBuf {
    if let Ok(sudo_uid) = env::var("SUDO_UID") {
        if !sudo_uid.trim().is_empty() {
            let candidate = PathBuf::from(format!("/run/user/{}", sudo_uid));
            if candidate.exists() {
                return candidate;
            }
        }
    }
    if let Ok(xdg_runtime) = env::var("XDG_RUNTIME_DIR") {
        if !xdg_runtime.trim().is_empty() {
            let candidate = PathBuf::from(xdg_runtime);
            if candidate.exists() {
                return candidate;
            }
        }
    }
    PathBuf::from("/tmp")
}

fn state_file_path() -> PathBuf {
    config_dir().join("daemon-state.json")
}

fn active_pages_file_path() -> PathBuf {
    config_dir().join("daemon-active-pages.json")
}

fn pages_dir_path() -> PathBuf {
    config_dir().join("pages")
}

fn pid_file_path() -> PathBuf {
    let uid = unsafe { libc::getuid() };
    let dir = runtime_dir();
    if dir == Path::new("/tmp") {
        dir.join(format!("logilinux-daemon-{}.pid", uid))
    } else {
        dir.join("logilinux-daemon.pid")
    }
}

fn lock_file_path() -> PathBuf {
    let uid = unsafe { libc::getuid() };
    let dir = runtime_dir();
    if dir == Path::new("/tmp") {
        dir.join(format!("logilinux-daemon-{}.lock", uid))
    } else {
        dir.join("logilinux-daemon.lock")
    }
}

pub fn sanitize_app_name(app: &str) -> String {
    let sanitized: String = app
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if sanitized.is_empty() {
        "All_Apps".to_string()
    } else {
        sanitized
    }
}

fn page_jpeg_path(app: &str, page: u32) -> PathBuf {
    pages_dir_path()
        .join(sanitize_app_name(app))
        .join(format!("page-{}.jpg", clamp_page(page)))
}

fn blank_jpeg_path() -> PathBuf {
    pages_dir_path().join("blank.jpg")
}

fn clamp_page(page: u32) -> u32 {
    page.clamp(1, MAX_PAGES)
}

fn step_page(current: u32, next: bool) -> u32 {
    let current = clamp_page(current);
    if next {
        if current >= MAX_PAGES {
            1
        } else {
            current + 1
        }
    } else if current <= 1 {
        MAX_PAGES
    } else {
        current - 1
    }
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create directory {:?}: {}", parent, e))?;
    }
    let tmp_path = path.with_extension(format!("tmp.{}", std::process::id()));
    fs::write(&tmp_path, bytes)
        .map_err(|e| format!("Failed to write temp file {:?}: {}", tmp_path, e))?;
    fs::rename(&tmp_path, path)
        .map_err(|e| format!("Failed to rename temp file {:?} to {:?}: {}", tmp_path, path, e))?;
    Ok(())
}

pub fn load_daemon_state() -> DaemonState {
    let path = state_file_path();
    let mut state = match fs::read_to_string(&path) {
        Ok(content) => serde_json::from_str::<DaemonState>(&content).unwrap_or_default(),
        Err(_) => DaemonState::default(),
    };

    // If the daemon updated active pages more recently than daemon-state.json, merge them.
    let active_pages_path = active_pages_file_path();
    let state_mtime = fs::metadata(&path).and_then(|m| m.modified()).ok();
    let pages_mtime = fs::metadata(&active_pages_path).and_then(|m| m.modified()).ok();
    if pages_mtime.is_some() && (state_mtime.is_none() || pages_mtime >= state_mtime) {
        if let Ok(content) = fs::read_to_string(&active_pages_path) {
            if let Ok(pages) = serde_json::from_str::<HashMap<String, u32>>(&content) {
                for (app, page) in pages {
                    state.active_pages.insert(app, clamp_page(page));
                }
            }
        }
    }

    state
}

fn save_daemon_state(state: &DaemonState) -> Result<(), String> {
    let json = serde_json::to_vec_pretty(state)
        .map_err(|e| format!("Failed to serialize daemon state: {}", e))?;
    atomic_write(&state_file_path(), &json)
}

fn save_daemon_active_pages(active_pages: &HashMap<String, u32>) -> Result<(), String> {
    let json = serde_json::to_vec_pretty(active_pages)
        .map_err(|e| format!("Failed to serialize active pages: {}", e))?;
    atomic_write(&active_pages_file_path(), &json)
}

fn is_daemon_pid_alive(pid: u32) -> bool {
    let cmdline_path = format!("/proc/{}/cmdline", pid);
    let Ok(bytes) = fs::read(cmdline_path) else {
        return false;
    };
    let cmdline = String::from_utf8_lossy(&bytes);
    if !cmdline.contains("--daemon") || !cmdline.contains("logilinux") {
        return false;
    }
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

pub fn running_daemon_pid() -> Option<u32> {
    let content = fs::read_to_string(pid_file_path()).ok()?;
    let pid = content.trim().parse::<u32>().ok()?;
    if is_daemon_pid_alive(pid) {
        Some(pid)
    } else {
        None
    }
}

fn systemctl_user_command() -> Command {
    if let (Ok(user), Ok(uid)) = (env::var("SUDO_USER"), env::var("SUDO_UID")) {
        let runtime = format!("/run/user/{}", uid);
        let dbus = env::var("DBUS_SESSION_BUS_ADDRESS")
            .unwrap_or_else(|_| format!("unix:path={}/bus", runtime));
        let mut cmd = Command::new("sudo");
        cmd.arg("-u")
            .arg(user)
            .arg(format!("XDG_RUNTIME_DIR={}", runtime))
            .arg(format!("DBUS_SESSION_BUS_ADDRESS={}", dbus))
            .arg("systemctl")
            .arg("--user");
        cmd
    } else {
        let mut cmd = Command::new("systemctl");
        cmd.arg("--user");
        cmd
    }
}

fn find_installed_systemd_service() -> Option<PathBuf> {
    let mut candidates = vec![
        PathBuf::from("/etc/systemd/user").join(DAEMON_SERVICE_NAME),
        PathBuf::from("/usr/local/lib/systemd/user").join(DAEMON_SERVICE_NAME),
        PathBuf::from("/usr/lib/systemd/user").join(DAEMON_SERVICE_NAME),
    ];
    if let Ok(sudo_user) = env::var("SUDO_USER") {
        if !sudo_user.trim().is_empty() {
            candidates.insert(
                0,
                PathBuf::from(format!("/home/{}/.config/systemd/user", sudo_user))
                    .join(DAEMON_SERVICE_NAME),
            );
        }
    }
    if let Ok(home) = env::var("HOME") {
        if !home.trim().is_empty() {
            candidates.insert(
                0,
                PathBuf::from(home)
                    .join(".config/systemd/user")
                    .join(DAEMON_SERVICE_NAME),
            );
        }
    }
    candidates.into_iter().find(|p| p.exists())
}

fn systemd_service_installed() -> bool {
    find_installed_systemd_service().is_some()
}

fn systemd_service_exec_exists(service_path: &Path) -> bool {
    let Ok(content) = fs::read_to_string(service_path) else {
        return false;
    };
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("ExecStart=") {
            if let Some(bin) = rest.split_whitespace().next() {
                return Path::new(bin).exists();
            }
        }
    }
    false
}

fn resolve_daemon_executable() -> Option<PathBuf> {
    // Inside an AppImage, current_exe() points to a temporary FUSE mount that
    // disappears once the GUI exits; launch the AppImage file itself instead.
    if let Some(appimage) = env::var_os("APPIMAGE") {
        let path = PathBuf::from(appimage);
        if path.exists() {
            return Some(path);
        }
    }
    env::current_exe().ok()
}

pub fn stop_daemon() {
    // Stop systemd user service first if it is active so systemd won't auto-restart it.
    if systemd_service_installed() {
        let is_active = systemctl_user_command()
            .args(["is-active", "--quiet", DAEMON_SERVICE_NAME])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if is_active {
            let _ = systemctl_user_command()
                .args(["stop", DAEMON_SERVICE_NAME])
                .status();
        }
    }

    if let Some(pid) = running_daemon_pid() {
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
        for _ in 0..30 {
            if !is_daemon_pid_alive(pid) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    // Clean up stale PID file if the daemon is gone.
    if running_daemon_pid().is_none() {
        let _ = fs::remove_file(pid_file_path());
    }
}

pub fn start_daemon_if_enabled() {
    let state = load_daemon_state();
    if !state.enabled {
        return;
    }

    if running_daemon_pid().is_some() {
        return;
    }

    let running_as_appimage = env::var_os("APPIMAGE").is_some();
    if !running_as_appimage {
        if let Some(service_path) = find_installed_systemd_service() {
            if systemd_service_exec_exists(&service_path) {
                let _ = systemctl_user_command().arg("daemon-reload").status();
                let started = systemctl_user_command()
                    .args(["start", DAEMON_SERVICE_NAME])
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false);
                if started {
                    return;
                }
            }
        }
    }

    // Fall back to launching the current executable (or AppImage) directly in detached --daemon mode.
    let Some(exe) = resolve_daemon_executable() else {
        eprintln!("Failed to resolve current executable for LogiLinux daemon");
        return;
    };

    let log_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open("/tmp/logilinux-daemon.log")
        .ok();

    let mut cmd = Command::new(exe);
    cmd.arg("--daemon").stdin(Stdio::null());

    if let Some(file) = log_file {
        if let Ok(err_file) = file.try_clone() {
            cmd.stdout(Stdio::from(file)).stderr(Stdio::from(err_file));
        } else {
            cmd.stdout(Stdio::null()).stderr(Stdio::null());
        }
    } else {
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
    }

    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }

    if let Err(err) = cmd.spawn() {
        eprintln!("Failed to spawn LogiLinux daemon: {}", err);
    }
}

#[tauri::command]
pub async fn sync_daemon_state(payload: DaemonStateSyncPayload) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let existing = load_daemon_state();
        let enabled = payload.enabled.unwrap_or(existing.enabled);

        let state = DaemonState {
            version: 1,
            enabled,
            active_app: if payload.active_app.trim().is_empty() {
                "All Apps".to_string()
            } else {
                payload.active_app
            },
            dial_sensitivity: payload.dial_sensitivity.unwrap_or(existing.dial_sensitivity),
            active_pages: payload
                .active_pages
                .into_iter()
                .map(|(k, v)| (k, clamp_page(v)))
                .collect(),
            mappings: payload.mappings,
        };

        if let Some(blank_b64) = payload.blank_screen_jpeg_base64 {
            if !blank_b64.is_empty() {
                let bytes = general_purpose::STANDARD
                    .decode(&blank_b64)
                    .map_err(|e| format!("Failed to decode blank screen JPEG: {}", e))?;
                atomic_write(&blank_jpeg_path(), &bytes)?;
            }
        }

        let mut written_paths = HashSet::new();
        for screen in &payload.page_screens {
            let bytes = general_purpose::STANDARD
                .decode(&screen.jpeg_base64)
                .map_err(|e| {
                    format!(
                        "Failed to decode page {} JPEG for {}: {}",
                        screen.page, screen.app, e
                    )
                })?;
            let path = page_jpeg_path(&screen.app, screen.page);
            atomic_write(&path, &bytes)?;
            written_paths.insert(path);
        }

        // Remove stale page JPEGs for pages that were cleared in the GUI.
        let pages_root = pages_dir_path();
        if let Ok(entries) = fs::read_dir(&pages_root) {
            for entry in entries.flatten() {
                let entry_path = entry.path();
                if entry_path.is_dir() {
                    if let Ok(files) = fs::read_dir(&entry_path) {
                        for file_entry in files.flatten() {
                            let file_path = file_entry.path();
                            if file_path.extension().and_then(|s| s.to_str()) == Some("jpg")
                                && !written_paths.contains(&file_path)
                            {
                                let _ = fs::remove_file(&file_path);
                            }
                        }
                    }
                }
            }
        }

        save_daemon_state(&state)?;
        save_daemon_active_pages(&state.active_pages)?;
        Ok(())
    })
    .await
    .map_err(|e| format!("Daemon state sync task failed: {}", e))?
}

#[tauri::command]
pub async fn get_daemon_status() -> Result<DaemonStatus, String> {
    let state = load_daemon_state();
    let pid = running_daemon_pid();
    Ok(DaemonStatus {
        enabled: state.enabled,
        running: pid.is_some(),
        pid,
    })
}

#[tauri::command]
pub async fn set_daemon_enabled(enabled: bool) -> Result<DaemonStatus, String> {
    let mut state = load_daemon_state();
    state.enabled = enabled;
    save_daemon_state(&state)?;
    let pid = running_daemon_pid();
    Ok(DaemonStatus {
        enabled: state.enabled,
        running: pid.is_some(),
        pid,
    })
}

#[tauri::command]
pub async fn get_daemon_active_pages() -> Result<HashMap<String, u32>, String> {
    let state = load_daemon_state();
    Ok(state.active_pages)
}

#[derive(Debug, Clone)]
enum DaemonEvent {
    ButtonPress {
        button_code: u32,
        device_type: String,
    },
    ButtonRelease {
        button_code: u32,
        device_type: String,
    },
    Rotation {
        delta: i32,
        rotation_type: String,
        device_type: String,
    },
    SyncScreen,
    Shutdown,
}

struct DaemonCallbackContext {
    tx: mpsc::Sender<DaemonEvent>,
    device_type: String,
}

struct DaemonRuntime {
    state: DaemonState,
    state_mtime: Option<SystemTime>,
    active_app: String,
}

impl DaemonRuntime {
    fn new() -> Self {
        let state = load_daemon_state();
        let state_mtime = fs::metadata(state_file_path())
            .and_then(|m| m.modified())
            .ok();
        let active_app = if state.active_app.trim().is_empty() {
            "All Apps".to_string()
        } else {
            state.active_app.clone()
        };
        Self {
            state,
            state_mtime,
            active_app,
        }
    }

    fn reload_if_changed(&mut self) -> bool {
        let current_mtime = fs::metadata(state_file_path())
            .and_then(|m| m.modified())
            .ok();
        if current_mtime.is_some() && current_mtime != self.state_mtime {
            self.state = load_daemon_state();
            self.state_mtime = current_mtime;
            return true;
        }
        false
    }

    fn current_page(&self) -> u32 {
        self.state
            .active_pages
            .get(&self.active_app)
            .or_else(|| self.state.active_pages.get("All Apps"))
            .copied()
            .map(clamp_page)
            .unwrap_or(1)
    }

    fn set_current_page(&mut self, page: u32) -> u32 {
        let clamped = clamp_page(page);
        self.state
            .active_pages
            .insert(self.active_app.clone(), clamped);
        if self.active_app != "All Apps" {
            self.state.active_pages.insert("All Apps".to_string(), clamped);
        }
        let _ = save_daemon_active_pages(&self.state.active_pages);
        clamped
    }

    fn lookup_action(&self, device_type: &str, button_code: u32) -> Option<DaemonAction> {
        let page_key = self.current_page().to_string();
        let code_key = button_code.to_string();
        let device_maps = self.state.mappings.get(device_type)?;

        let app_candidates = if self.active_app == "All Apps" {
            vec!["All Apps"]
        } else {
            vec![self.active_app.as_str(), "All Apps"]
        };

        for app in app_candidates {
            if let Some(app_pages) = device_maps.get(app) {
                if let Some(page_map) = app_pages.get(&page_key) {
                    if let Some(Some(action)) = page_map.get(&code_key) {
                        return Some(action.clone());
                    }
                }
            }
        }
        None
    }

    fn load_current_screen_jpeg(&self) -> Option<Vec<u8>> {
        let page = self.current_page();
        let mut candidates = vec![page_jpeg_path(&self.active_app, page)];
        if self.active_app != "All Apps" {
            candidates.push(page_jpeg_path("All Apps", page));
        }
        candidates.push(blank_jpeg_path());

        for candidate in candidates {
            if let Ok(bytes) = fs::read(&candidate) {
                if !bytes.is_empty() {
                    return Some(bytes);
                }
            }
        }
        None
    }

    fn has_app_specific_profiles(&self) -> bool {
        self.state
            .mappings
            .values()
            .any(|device_maps| device_maps.keys().any(|app| app != "All Apps"))
    }
}

fn format_volume_command(action: &DaemonAction, delta: i32) -> String {
    let min_vol = action
        .config
        .as_ref()
        .and_then(|c| c.min_volume)
        .unwrap_or(0.0);
    let max_vol = action
        .config
        .as_ref()
        .and_then(|c| c.max_volume)
        .unwrap_or(100.0);
    let sensitivity = action
        .config
        .as_ref()
        .and_then(|c| c.sensitivity)
        .unwrap_or(1.0);

    let volume_change = ((max_vol - min_vol) / 360.0) * (delta as f64) * sensitivity;
    let direction = if volume_change > 0.0 { "+" } else { "-" };
    let abs_change = volume_change.abs();
    format!(
        "pactl set-sink-volume @DEFAULT_SINK@ {}{:.2}%",
        direction, abs_change
    )
}

fn format_brightness_command(action: &DaemonAction, delta: i32) -> String {
    let min_bright = action
        .config
        .as_ref()
        .and_then(|c| c.min_brightness)
        .unwrap_or(0.0);
    let max_bright = action
        .config
        .as_ref()
        .and_then(|c| c.max_brightness)
        .unwrap_or(100.0);
    let sensitivity = action
        .config
        .as_ref()
        .and_then(|c| c.brightness_sensitivity)
        .unwrap_or(1.0);

    let brightness_change = ((max_bright - min_bright) / 360.0) * (delta as f64) * sensitivity;
    let direction = if brightness_change > 0.0 { "+" } else { "-" };
    let abs_change = brightness_change.abs();
    format!("brightnessctl set {:.2}%{}", abs_change, direction)
}

fn upload_current_screen(runtime: &Arc<Mutex<DaemonRuntime>>) {
    let jpeg_opt = runtime
        .lock()
        .ok()
        .and_then(|rt| rt.load_current_screen_jpeg());
    if let Some(jpeg) = jpeg_opt {
        if let Err(err) = upload_screen_jpeg_bytes(&jpeg) {
            eprintln!("Daemon failed to upload keypad screen: {}", err);
        }
    }
}

fn switch_page_and_upload(runtime: &Arc<Mutex<DaemonRuntime>>, target: Result<u32, bool>) {
    let new_page = {
        let Ok(mut rt) = runtime.lock() else {
            return;
        };
        let next = match target {
            Ok(explicit_page) => explicit_page,
            Err(is_next) => step_page(rt.current_page(), is_next),
        };
        rt.set_current_page(next)
    };
    eprintln!("Daemon switched keypad to page {}", new_page);
    upload_current_screen(runtime);
}

fn execute_daemon_action(
    runtime: &Arc<Mutex<DaemonRuntime>>,
    action: &DaemonAction,
    is_press: bool,
) {
    let cfg = action.config.as_ref();
    let cfg_key_combo = cfg.and_then(|c| c.key_combo.as_deref());
    let has_keybind = action.key_combo.is_some()
        || action.id.starts_with("custom-keybind-")
        || cfg_key_combo.is_some();

    if has_keybind {
        if let Some(combo) = cfg_key_combo.filter(|_| {
            action.key_combo.as_deref() == Some("custom-keybind")
                || action.id.starts_with("custom-keybind-")
                || action.category == "KEYBOARD"
        }) {
            let hold = cfg.and_then(|c| c.key_combo_mode.as_deref()) == Some("hold")
                || cfg.and_then(|c| c.allow_hold).unwrap_or(false);
            if let Err(err) = run_key_combo(combo, hold, is_press) {
                eprintln!("Daemon keybind failed ({}): {}", combo, err);
            }
            return;
        } else if let Some(combo) = action.key_combo.as_deref().filter(|c| *c != "custom-keybind") {
            if is_press {
                if let Err(err) = run_key_combo(combo, false, true) {
                    eprintln!("Daemon keybind failed ({}): {}", combo, err);
                }
            }
            return;
        }
    }

    if !is_press {
        return;
    }

    let cmd = action.command.as_deref().unwrap_or("");
    if action.id == "page-next"
        || action.id == "workspace-next"
        || cmd == "macro-page-next"
        || cmd == "workspace-next"
        || cmd == "hyprctl dispatch workspace e+1"
    {
        switch_page_and_upload(runtime, Err(true));
    } else if action.id == "page-prev"
        || action.id == "workspace-prev"
        || cmd == "macro-page-prev"
        || cmd == "workspace-prev"
        || cmd == "hyprctl dispatch workspace e-1"
    {
        switch_page_and_upload(runtime, Err(false));
    } else if action.id == "workspace-goto" || cmd == "workspace-goto" || cmd == "macro-page-goto" {
        let target = cfg.and_then(|c| c.workspace_number).unwrap_or(1);
        switch_page_and_upload(runtime, Ok(target));
    } else if cmd == "media-play-pause" {
        if let Err(err) = run_key_combo("play-pause", false, true) {
            eprintln!("Daemon media play/pause failed: {}", err);
        }
    } else if cmd == "custom-command" {
        if let Some(custom_cmd) = cfg.and_then(|c| c.custom_command.as_deref()) {
            if !custom_cmd.trim().is_empty() {
                if let Err(err) = run_command(custom_cmd) {
                    eprintln!("Daemon custom command failed: {}", err);
                }
            }
        }
    } else if !cmd.is_empty() {
        if let Err(err) = run_command(cmd) {
            eprintln!("Daemon command failed ({}): {}", cmd, err);
        }
    }
}

fn execute_daemon_rotation(
    runtime: &Arc<Mutex<DaemonRuntime>>,
    action: &DaemonAction,
    delta: i32,
) {
    if delta == 0 {
        return;
    }

    match action.command.as_deref() {
        Some("volume-control") => {
            let cmd = format_volume_command(action, delta);
            let _ = run_command(&cmd);
        }
        Some("brightness-control") => {
            let cmd = format_brightness_command(action, delta);
            let _ = run_command(&cmd);
        }
        Some("scroll-control") => {
            let amount = delta.unsigned_abs();
            let direction = if delta > 0 { "up" } else { "down" };
            if run_scroll(direction, amount).is_err() {
                let fallback = if delta > 0 {
                    "xdotool click 4"
                } else {
                    "xdotool click 5"
                };
                for _ in 0..amount {
                    let _ = run_command(fallback);
                }
            }
        }
        _ => {
            for _ in 0..delta.unsigned_abs() {
                execute_daemon_action(runtime, action, true);
            }
        }
    }
}

fn ensure_ydotoold() {
    let socket = env::var("YDOTOOL_SOCKET").unwrap_or_else(|_| "/tmp/.ydotool_socket".to_string());
    if Path::new(&socket).exists() || !Path::new("/usr/bin/ydotool").exists() {
        return;
    }

    let _ = systemctl_user_command()
        .args(["start", "ydotool.service"])
        .status();

    if !Path::new(&socket).exists() && Path::new("/usr/bin/ydotoold").exists() {
        let _ = Command::new("/usr/bin/ydotoold")
            .arg(format!("--socket-path={}", socket))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

fn poll_active_window_class() -> Option<String> {
    let output = Command::new("hyprctl")
        .args(["activewindow", "-j"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    let class = parsed["class"].as_str()?.trim();
    if class.is_empty()
        || class == "unknown"
        || class.to_lowercase().contains("logilinux")
        || class.to_lowercase().contains("tauri")
    {
        return Some("All Apps".to_string());
    }
    Some(class.to_string())
}

fn acquire_daemon_lock() -> Option<File> {
    let lock_path = lock_file_path();
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(&lock_path)
        .ok()?;

    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        return None;
    }
    Some(file)
}

pub fn run_daemon() -> i32 {
    DAEMON_STOP.store(false, Ordering::SeqCst);
    unsafe {
        libc::signal(
            libc::SIGTERM,
            handle_termination_signal as *const () as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGINT,
            handle_termination_signal as *const () as libc::sighandler_t,
        );
    }

    let Some(_lock_file) = acquire_daemon_lock() else {
        eprintln!("LogiLinux daemon is already running.");
        return 0;
    };

    let pid_path = pid_file_path();
    let _ = fs::write(&pid_path, format!("{}\n", std::process::id()));

    eprintln!("LogiLinux daemon started (pid={})", std::process::id());
    ensure_ydotoold();

    let runtime = Arc::new(Mutex::new(DaemonRuntime::new()));
    let (tx, rx) = mpsc::channel::<DaemonEvent>();

    let worker_runtime = Arc::clone(&runtime);
    let worker_handle = std::thread::spawn(move || {
        while let Ok(event) = rx.recv() {
            match event {
                DaemonEvent::Shutdown => break,
                DaemonEvent::SyncScreen => {
                    upload_current_screen(&worker_runtime);
                }
                DaemonEvent::ButtonPress {
                    button_code,
                    device_type,
                } => {
                    let action = worker_runtime
                        .lock()
                        .ok()
                        .and_then(|rt| rt.lookup_action(&device_type, button_code));
                    if let Some(action) = action {
                        execute_daemon_action(&worker_runtime, &action, true);
                    } else if device_type == "CREATIVE_CONSOLE"
                        && (button_code == 0xa1 || button_code == 0xa2)
                    {
                        switch_page_and_upload(&worker_runtime, Err(button_code == 0xa2));
                    }
                }
                DaemonEvent::ButtonRelease {
                    button_code,
                    device_type,
                } => {
                    let action = worker_runtime
                        .lock()
                        .ok()
                        .and_then(|rt| rt.lookup_action(&device_type, button_code));
                    if let Some(action) = action {
                        let is_hold = action.key_combo.is_some()
                            && action.config.as_ref().map_or(false, |c| {
                                c.allow_hold.unwrap_or(false)
                                    || c.key_combo_mode.as_deref() == Some("hold")
                            });
                        if is_hold {
                            execute_daemon_action(&worker_runtime, &action, false);
                        }
                    }
                }
                DaemonEvent::Rotation {
                    delta,
                    rotation_type,
                    device_type,
                } => {
                    let code = if rotation_type == "DIAL" { 1000 } else { 1001 };
                    let action = worker_runtime
                        .lock()
                        .ok()
                        .and_then(|rt| rt.lookup_action(&device_type, code));
                    if let Some(action) = action {
                        execute_daemon_rotation(&worker_runtime, &action, delta);
                    }
                }
            }
        }
    });

    let mut monitored_devices: HashMap<String, logilinux::Device> = HashMap::new();
    let mut active_libraries: Vec<logilinux::Library> = Vec::new();
    let mut callback_contexts: Vec<*mut DaemonCallbackContext> = Vec::new();

    while !DAEMON_STOP.load(Ordering::SeqCst) {
        // Reload config if modified externally.
        let mut should_resync_screen = false;
        if let Ok(mut rt) = runtime.lock() {
            if rt.reload_if_changed() {
                should_resync_screen = true;
            }
            if rt.has_app_specific_profiles() {
                if let Some(app_name) = poll_active_window_class() {
                    if app_name != rt.active_app {
                        rt.active_app = app_name;
                        should_resync_screen = true;
                    }
                }
            }
        }
        if should_resync_screen {
            let _ = tx.send(DaemonEvent::SyncScreen);
        }

        if let Ok(lib) = logilinux::Library::new() {
            if let Ok(all_devices) = lib.discover_devices() {
                let mut device_types_to_monitor = HashSet::new();
                let mut currently_connected_keys = HashSet::new();

                for dev in &all_devices {
                    let device_key = format!(
                        "{}:{}:{}",
                        dev.vendor_id, dev.product_id, dev.device_path
                    );
                    device_types_to_monitor.insert((device_key.clone(), dev.device_type));
                    currently_connected_keys.insert(device_key);
                }

                let disconnected: Vec<String> = monitored_devices
                    .keys()
                    .filter(|key| !currently_connected_keys.contains(*key))
                    .cloned()
                    .collect();

                for key in disconnected {
                    if let Some(device) = monitored_devices.remove(&key) {
                        device.grab_exclusive(false);
                        device.stop_monitoring();
                    }
                    release_cached_keypad();
                }

                let mut added_any = false;
                for (device_key, device_type) in device_types_to_monitor {
                    if monitored_devices.contains_key(&device_key) {
                        continue;
                    }

                    let Some(device) = lib.find_device(device_type) else {
                        continue;
                    };

                    let Ok(info) = device.get_info() else {
                        continue;
                    };

                    let device_type_name = match info.device_type {
                        logilinux::ffi::DeviceType_DEVICE_TYPE_DIALPAD => "DIALPAD",
                        logilinux::ffi::DeviceType_DEVICE_TYPE_CREATIVE_CONSOLE => {
                            "CREATIVE_CONSOLE"
                        }
                        _ => "UNKNOWN",
                    };

                    if info.device_type == logilinux::ffi::DeviceType_DEVICE_TYPE_CREATIVE_CONSOLE
                        && !info.device_path.contains("/dev/hidraw")
                    {
                        continue;
                    }

                    if !device.initialize() {
                        continue;
                    }

                    let context = Box::new(DaemonCallbackContext {
                        tx: tx.clone(),
                        device_type: device_type_name.to_string(),
                    });
                    let context_ptr = Box::into_raw(context);
                    callback_contexts.push(context_ptr);

                    extern "C" fn daemon_event_callback(
                        user_data: *mut std::ffi::c_void,
                        event_type: logilinux::EventType,
                        event_data: *const std::ffi::c_void,
                    ) {
                        if user_data.is_null() || event_data.is_null() {
                            return;
                        }
                        let ctx = unsafe { &*(user_data as *const DaemonCallbackContext) };
                        let event = match event_type {
                            logilinux::ffi::EventType_EVENT_TYPE_BUTTON_PRESS => {
                                let btn =
                                    unsafe { &*(event_data as *const logilinux::ffi::ButtonEvent) };
                                DaemonEvent::ButtonPress {
                                    button_code: btn.button_code,
                                    device_type: ctx.device_type.clone(),
                                }
                            }
                            logilinux::ffi::EventType_EVENT_TYPE_BUTTON_RELEASE => {
                                let btn =
                                    unsafe { &*(event_data as *const logilinux::ffi::ButtonEvent) };
                                DaemonEvent::ButtonRelease {
                                    button_code: btn.button_code,
                                    device_type: ctx.device_type.clone(),
                                }
                            }
                            logilinux::ffi::EventType_EVENT_TYPE_ROTATION => {
                                let rot = unsafe {
                                    &*(event_data as *const logilinux::ffi::RotationEvent)
                                };
                                let rotation_type = if rot.rotation_type
                                    == logilinux::ffi::RotationType_ROTATION_TYPE_DIAL
                                {
                                    "DIAL"
                                } else {
                                    "WHEEL"
                                };
                                DaemonEvent::Rotation {
                                    delta: rot.delta,
                                    rotation_type: rotation_type.to_string(),
                                    device_type: ctx.device_type.clone(),
                                }
                            }
                            _ => return,
                        };
                        let _ = ctx.tx.send(event);
                    }

                    unsafe {
                        logilinux::ffi::logilinux_device_set_callback(
                            device.handle,
                            Some(daemon_event_callback),
                            context_ptr as *mut std::ffi::c_void,
                        );
                    }

                    device.start_monitoring();
                    if !device.is_monitoring() {
                        continue;
                    }
                    device.grab_exclusive(true);

                    let is_keypad =
                        info.device_type == logilinux::ffi::DeviceType_DEVICE_TYPE_CREATIVE_CONSOLE;
                    monitored_devices.insert(device_key, device);
                    added_any = true;

                    if is_keypad {
                        release_cached_keypad();
                        let _ = tx.send(DaemonEvent::SyncScreen);
                    }
                }

                if added_any {
                    active_libraries.push(lib);
                }
            }
        }

        for _ in 0..20 {
            if DAEMON_STOP.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    eprintln!("LogiLinux daemon shutting down cleanly...");
    for (_, device) in monitored_devices.drain() {
        device.grab_exclusive(false);
        device.stop_monitoring();
    }
    release_cached_keypad();
    drop(active_libraries);
    for ptr in callback_contexts {
        unsafe {
            drop(Box::from_raw(ptr));
        }
    }
    let _ = tx.send(DaemonEvent::Shutdown);
    drop(tx);
    let _ = worker_handle.join();
    let _ = fs::remove_file(&pid_path);
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_app_names_safely() {
        assert_eq!(sanitize_app_name("All Apps"), "All_Apps");
        assert_eq!(sanitize_app_name("../weird/app"), "___weird_app");
        assert_eq!(sanitize_app_name(""), "All_Apps");
    }

    #[test]
    fn wraps_keypad_pages_between_one_and_five() {
        assert_eq!(step_page(1, true), 2);
        assert_eq!(step_page(5, true), 1);
        assert_eq!(step_page(1, false), 5);
        assert_eq!(step_page(3, false), 2);
        assert_eq!(clamp_page(0), 1);
        assert_eq!(clamp_page(99), 5);
    }

    #[test]
    fn looks_up_app_mapping_with_all_apps_fallback() {
        let mut state = DaemonState::default();
        state.active_pages.insert("All Apps".to_string(), 2);

        let mut page2 = PageButtonMappings::new();
        page2.insert(
            "0".to_string(),
            Some(DaemonAction {
                id: "mute".to_string(),
                name: "Toggle Mute".to_string(),
                category: "MEDIA & VOLUME".to_string(),
                command: Some("pactl set-sink-mute @DEFAULT_SINK@ toggle".to_string()),
                key_combo: None,
                config: None,
            }),
        );

        let mut app_pages = AppPageMappings::new();
        app_pages.insert("2".to_string(), page2);

        let mut device_maps = DeviceAppMappings::new();
        device_maps.insert("All Apps".to_string(), app_pages);

        state
            .mappings
            .insert("CREATIVE_CONSOLE".to_string(), device_maps);

        let runtime = DaemonRuntime {
            state,
            state_mtime: None,
            active_app: "firefox".to_string(),
        };

        let found = runtime.lookup_action("CREATIVE_CONSOLE", 0);
        assert_eq!(found.map(|a| a.id), Some("mute".to_string()));
    }

    #[test]
    fn formats_volume_and_brightness_rotation_commands() {
        let vol_action = DaemonAction {
            id: "volume-control".to_string(),
            name: "Volume".to_string(),
            category: "MEDIA & VOLUME".to_string(),
            command: Some("volume-control".to_string()),
            key_combo: None,
            config: Some(ActionConfig {
                min_volume: Some(0.0),
                max_volume: Some(100.0),
                sensitivity: Some(1.8),
                ..Default::default()
            }),
        };
        assert_eq!(
            format_volume_command(&vol_action, 10),
            "pactl set-sink-volume @DEFAULT_SINK@ +5.00%"
        );
        assert_eq!(
            format_volume_command(&vol_action, -10),
            "pactl set-sink-volume @DEFAULT_SINK@ -5.00%"
        );

        let bright_action = DaemonAction {
            id: "brightness-control".to_string(),
            name: "Brightness".to_string(),
            category: "MEDIA & VOLUME".to_string(),
            command: Some("brightness-control".to_string()),
            key_combo: None,
            config: Some(ActionConfig {
                min_brightness: Some(0.0),
                max_brightness: Some(100.0),
                brightness_sensitivity: Some(3.6),
                ..Default::default()
            }),
        };
        assert_eq!(
            format_brightness_command(&bright_action, 5),
            "brightnessctl set 5.00%+"
        );
    }
}
