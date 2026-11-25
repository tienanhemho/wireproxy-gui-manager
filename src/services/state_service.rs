use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const STATE_FILE: &str = "state.json";
pub const STATE_VERSION: u32 = 3;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Profile {
    pub name: String,
    #[serde(default)]
    pub conf_path: Option<String>,
    #[serde(default)]
    pub proxy_port: Option<u16>,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub last_port: Option<u16>,
    #[serde(skip)]
    pub host_cache: Option<String>,
}

impl Profile {
    pub fn new(name: String, conf_path: String) -> Self {
        Self {
            name,
            conf_path: Some(conf_path),
            proxy_port: None,
            pid: None,
            running: false,
            last_port: None,
            host_cache: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppState {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub profiles: Vec<Profile>,
    #[serde(default = "default_port_limit")]
    pub port_limit: u32,
    #[serde(default)]
    pub wireproxy_path: Option<String>,
    #[serde(default = "default_proxy_type")]
    pub proxy_type: String,
    #[serde(default = "default_logging_enabled")]
    pub logging_enabled: bool,
}

fn default_version() -> u32 {
    STATE_VERSION
}
fn default_port_limit() -> u32 {
    10
}
fn default_proxy_type() -> String {
    "socks".to_string()
}
fn default_logging_enabled() -> bool {
    true
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            version: STATE_VERSION,
            profiles: Vec::new(),
            port_limit: 10,
            wireproxy_path: None,
            proxy_type: "socks".to_string(),
            logging_enabled: true,
        }
    }
}

#[derive(Clone)]
pub struct StateService {
    state_file: PathBuf,
    state: Arc<Mutex<AppState>>,
}

impl StateService {
    pub fn new(state_file: impl Into<PathBuf>) -> Self {
        let path = state_file.into();
        let loaded = Self::load_state_from_disk(&path);
        Self {
            state_file: path,
            state: Arc::new(Mutex::new(loaded)),
        }
    }

    fn load_state_from_disk(path: &Path) -> AppState {
        if !path.exists() {
            return AppState::default();
        }

        let raw = match fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) => {
                log::error!("Error reading {}: {}. Using default state.", path.display(), e);
                return AppState::default();
            }
        };

        let mut val: Value = match serde_json::from_str(&raw) {
            Ok(v) => v,
            Err(e) => {
                log::error!("Error parsing {}: {}. Using default state.", path.display(), e);
                return AppState::default();
            }
        };

        if !val.is_object() {
            log::warn!("{} is not a JSON object. Using default state.", path.display());
            return AppState::default();
        }

        let current_ver = val
            .get("version")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as u32;

        if current_ver < STATE_VERSION {
            log::info!("Detected old state.json version ({}). Migrating...", current_ver);
            val = Self::migrate_state(path, val, current_ver);
        }

        match serde_json::from_value::<AppState>(val) {
            Ok(state) => {
                log::debug!(
                    "State loaded: port_limit={}, proxy_type={}, profiles={}",
                    state.port_limit,
                    state.proxy_type,
                    state.profiles.len()
                );
                state
            }
            Err(e) => {
                log::error!("Failed to deserialize state: {}. Using default state.", e);
                AppState::default()
            }
        }
    }

    fn migrate_state(path: &Path, mut data: Value, mut current: u32) -> Value {
        if path.exists() {
            let ts = Local::now().format("%Y%m%d-%H%M%S");
            let backup_path = format!("{}.bak-{}", path.display(), ts);
            if let Err(e) = fs::copy(path, &backup_path) {
                log::error!("Failed to create state backup during migration: {}", e);
            }
        }

        if let Some(obj) = data.as_object_mut() {
            while current < STATE_VERSION {
                if current < 1 {
                    current = 1;
                    continue;
                }
                if current < 2 {
                    obj.entry("proxy_type")
                        .or_insert_with(|| Value::String("socks".to_string()));
                    current = 2;
                    continue;
                }
                if current < 3 {
                    obj.entry("logging_enabled").or_insert(Value::Bool(true));
                    current = 3;
                    continue;
                }
                break;
            }
            obj.insert("version".to_string(), Value::from(STATE_VERSION));
        }

        if let Ok(pretty) = serde_json::to_string_pretty(&data) {
            if let Err(e) = fs::write(path, pretty) {
                log::error!("Failed to save migrated state: {}", e);
            }
        }

        data
    }

    pub fn with_state<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&AppState) -> R,
    {
        let guard = self.state.lock().unwrap();
        f(&guard)
    }

    pub fn with_state_mut<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&mut AppState) -> R,
    {
        let mut guard = self.state.lock().unwrap();
        f(&mut guard)
    }

    pub fn save_state(&self) {
        let snapshot = {
            let guard = self.state.lock().unwrap();
            guard.clone()
        };
        match serde_json::to_string_pretty(&snapshot) {
            Ok(json) => {
                if let Err(e) = fs::write(&self.state_file, json) {
                    log::error!("Failed to save state: {}", e);
                }
            }
            Err(e) => log::error!("Failed to serialize state: {}", e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;

    #[test]
    fn test_migrate_v1_to_v3() {
        let dir = env::temp_dir().join(format!("wp_state_test_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let state_path = dir.join("state.json");
        fs::write(
            &state_path,
            r#"{"version": 1, "profiles": [], "port_limit": 5, "wireproxy_path": null}"#,
        )
        .unwrap();

        let svc = StateService::new(&state_path);
        svc.with_state(|s| {
            assert_eq!(s.version, STATE_VERSION);
            assert_eq!(s.port_limit, 5);
            assert_eq!(s.proxy_type, "socks");
            assert!(s.logging_enabled);
        });

        let has_backup = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with("state.json.bak-"));
        assert!(has_backup, "Migration should create a backup file");

        let _ = fs::remove_dir_all(&dir);
    }
}
