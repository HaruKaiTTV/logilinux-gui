use crate::logilinux;
use base64::{engine::general_purpose, Engine as _};
use serde::Deserialize;
use std::sync::{Mutex, OnceLock};

struct DisplayState {
    library: Option<logilinux::Library>,
    keypad: Option<logilinux::Device>,
}

impl DisplayState {
    fn new() -> Self {
        Self {
            library: None,
            keypad: None,
        }
    }

    fn ensure_keypad(&mut self) -> Result<&logilinux::Device, String> {
        if self.keypad.is_none() {
            if self.library.is_none() {
                let lib = logilinux::Library::new()
                    .map_err(|e| format!("Failed to initialize logilinux: {}", e))?;
                self.library = Some(lib);
            }

            let lib = self.library.as_ref().unwrap();
            let device = lib
                .find_device(logilinux::ffi::DeviceType_DEVICE_TYPE_CREATIVE_CONSOLE)
                .ok_or_else(|| "No MX Keypad device found".to_string())?;

            if !device.has_capability(logilinux::ffi::DeviceCapability_CAPABILITY_LCD_DISPLAY) {
                return Err("Device does not have LCD display capability".to_string());
            }

            if !device.initialize() {
                return Err("Failed to initialize device LCD".to_string());
            }

            self.keypad = Some(device);
        }

        Ok(self.keypad.as_ref().unwrap())
    }

    fn invalidate_keypad(&mut self) {
        self.keypad = None;
    }
}

fn display_state() -> &'static Mutex<DisplayState> {
    static STATE: OnceLock<Mutex<DisplayState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(DisplayState::new()))
}

pub fn release_cached_keypad() {
    if let Ok(mut state) = display_state().lock() {
        state.invalidate_keypad();
    }
}

pub fn upload_screen_jpeg_bytes(jpeg_data: &[u8]) -> Result<bool, String> {
    with_cached_keypad(|device| device.set_screen_image(jpeg_data))
}

fn with_cached_keypad<F>(mut op: F) -> Result<bool, String>
where
    F: FnMut(&logilinux::Device) -> Result<bool, String>,
{
    let mut state = display_state()
        .lock()
        .map_err(|e| format!("Failed to lock display state: {}", e))?;

    let first_attempt = match state.ensure_keypad() {
        Ok(device) => op(device),
        Err(err) => Err(err),
    };

    match first_attempt {
        Ok(true) => Ok(true),
        _ => {
            // Re-discover once in case the USB keypad reconnected on a new hidraw path.
            state.invalidate_keypad();
            let device = state.ensure_keypad()?;
            op(device)
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyImageUpdate {
    pub key_index: i32,
    pub jpeg_base64: String,
}

#[tauri::command]
pub async fn set_key_image(key_index: i32, jpeg_base64: String) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let jpeg_data = general_purpose::STANDARD
            .decode(&jpeg_base64)
            .map_err(|e| format!("Failed to decode base64: {}", e))?;

        with_cached_keypad(|device| device.set_key_image(key_index, &jpeg_data))
    })
    .await
    .map_err(|e| format!("Display upload task failed: {}", e))?
}

#[tauri::command]
pub async fn set_key_images(updates: Vec<KeyImageUpdate>) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut decoded = Vec::with_capacity(updates.len());
        for update in updates {
            let jpeg_data = general_purpose::STANDARD
                .decode(&update.jpeg_base64)
                .map_err(|e| format!("Failed to decode base64 for key {}: {}", update.key_index, e))?;
            decoded.push((update.key_index, jpeg_data));
        }

        with_cached_keypad(|device| {
            for (key_index, jpeg_data) in &decoded {
                if !device.set_key_image(*key_index, jpeg_data)? {
                    return Ok(false);
                }
            }
            Ok(true)
        })
    })
    .await
    .map_err(|e| format!("Batch display upload task failed: {}", e))?
}

#[tauri::command]
pub async fn set_screen_image(jpeg_base64: String) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let jpeg_data = general_purpose::STANDARD
            .decode(&jpeg_base64)
            .map_err(|e| format!("Failed to decode base64: {}", e))?;

        with_cached_keypad(|device| device.set_screen_image(&jpeg_data))
    })
    .await
    .map_err(|e| format!("Full-screen display upload task failed: {}", e))?
}
