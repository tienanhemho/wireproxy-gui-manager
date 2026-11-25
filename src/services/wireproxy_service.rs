use crate::logging::LOG_DIR;
use crate::services::profile_service::PROFILE_DIR;
use crate::services::state_service::{Profile, StateService};
use chrono::Local;
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

pub const TEMP_WIREPROXY_SUFFIX: &str = "_wireproxy.conf";
pub const PORT_RANGE_START: u16 = 60000;
pub const PORT_RANGE_END: u16 = 65535;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(windows)]
mod win_proc {
    use std::ffi::c_void;

    type Handle = *mut c_void;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const STILL_ACTIVE: u32 = 259;

    extern "system" {
        fn OpenProcess(dwDesiredAccess: u32, bInheritHandle: i32, dwProcessId: u32) -> Handle;
        fn GetExitCodeProcess(hProcess: Handle, lpExitCode: *mut u32) -> i32;
        fn CloseHandle(hObject: Handle) -> i32;
    }

    pub fn is_alive(pid: u32) -> bool {
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return false;
            }
            let mut exit_code: u32 = 0;
            let ok = GetExitCodeProcess(handle, &mut exit_code);
            CloseHandle(handle);
            ok != 0 && exit_code == STILL_ACTIVE
        }
    }
}

#[derive(Clone)]
pub struct WireProxyService {
    state_service: StateService,
}

impl WireProxyService {
    pub fn new(state_service: StateService) -> Self {
        Self { state_service }
    }

    pub fn is_process_running(&self, pid: Option<u32>) -> bool {
        let Some(pid) = pid else {
            return false;
        };
        if pid == 0 {
            return false;
        }
        #[cfg(windows)]
        {
            win_proc::is_alive(pid)
        }
        #[cfg(not(windows))]
        {
            Command::new("kill")
                .args(["-0", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        }
    }

    pub fn terminate_process(&self, pid: u32) {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let res = Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .creation_flags(CREATE_NO_WINDOW)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            match res {
                Ok(status) if status.success() => {
                    log::info!("Successfully terminated process tree for pid={} with taskkill.", pid);
                }
                Ok(status) => {
                    log::warn!("taskkill exited with {} for pid={}", status, pid);
                }
                Err(e) => {
                    log::warn!("taskkill failed for pid={}: {}", pid, e);
                }
            }
        }
        #[cfg(not(windows))]
        {
            let _ = Command::new("kill")
                .args(["-9", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }

    pub fn get_wireproxy_log_path(&self, profile_name: &str) -> PathBuf {
        let safe_name: String = profile_name
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        Path::new(LOG_DIR).join(format!("wireproxy_{}.log", safe_name))
    }

    pub fn rotate_profile_log(&self, log_path: &Path, max_bytes: u64, backups: usize) {
        if let Ok(meta) = fs::metadata(log_path) {
            if meta.len() <= max_bytes {
                return;
            }
        } else {
            return;
        }

        for i in (1..backups).rev() {
            let src = format!("{}.{}", log_path.display(), i);
            let dst = format!("{}.{}", log_path.display(), i + 1);
            if Path::new(&src).exists() {
                let _ = fs::rename(&src, &dst);
            }
        }
        let first = format!("{}.1", log_path.display());
        let _ = fs::rename(log_path, &first);
    }

    pub fn generate_wireproxy_conf(
        &self,
        wg_conf: &str,
        port: u16,
        output_conf: &Path,
        proxy_type: &str,
    ) -> std::io::Result<()> {
        let section = if proxy_type.eq_ignore_ascii_case("http") {
            "http"
        } else {
            "Socks5"
        };
        let content = format!(
            "WGConfig = \"{}\"\n\n[{}]\nBindAddress = 127.0.0.1:{}\n",
            wg_conf, section, port
        );
        fs::write(output_conf, content)?;
        log::debug!("Generated wireproxy conf for port={}, type={}", port, proxy_type);
        Ok(())
    }

    pub fn find_wireproxy_path(&self) -> Option<String> {
        let existing = self.state_service.with_state(|s| s.wireproxy_path.clone());
        if let Some(ref p) = existing {
            if Path::new(p).exists() {
                return Some(p.clone());
            }
        }

        let guessed = which::which("wireproxy")
            .or_else(|_| which::which("wireproxy.exe"))
            .ok()
            .map(|p| p.to_string_lossy().to_string());

        if let Some(ref found) = guessed {
            self.state_service.with_state_mut(|s| {
                s.wireproxy_path = Some(found.clone());
            });
            self.state_service.save_state();
            log::info!("Found wireproxy in PATH: {}", found);
        }

        guessed
    }

    pub fn set_wireproxy_path(&self, path: String) {
        self.state_service.with_state_mut(|s| {
            s.wireproxy_path = Some(path.clone());
        });
        self.state_service.save_state();
        log::info!("User selected wireproxy: {}", path);
    }

    pub fn is_port_free_os(port: u16) -> bool {
        TcpListener::bind(("127.0.0.1", port)).is_ok()
    }

    pub fn get_used_ports(&self) -> HashSet<u16> {
        let profiles: Vec<Profile> = self.state_service.with_state(|s| s.profiles.clone());
        let mut used = HashSet::new();
        for p in profiles {
            if let Some(port) = p.proxy_port {
                if self.is_process_running(p.pid) {
                    used.insert(port);
                }
            }
        }
        used
    }

    pub fn find_free_port(&self, last_port: Option<u16>) -> Option<u16> {
        let used_ports = self.get_used_ports();
        let limit = self.state_service.with_state(|s| s.port_limit);

        if limit > 0 && used_ports.len() >= limit as usize {
            return None;
        }

        if let Some(lp) = last_port {
            if !used_ports.contains(&lp) && Self::is_port_free_os(lp) {
                return Some(lp);
            }
        }

        for port in PORT_RANGE_START..=PORT_RANGE_END {
            if !used_ports.contains(&port) && Self::is_port_free_os(port) {
                return Some(port);
            }
        }

        None
    }

    pub fn start_process(&self, profile: &Profile, port: u16) -> Result<u32, String> {
        let wireproxy_path = self
            .find_wireproxy_path()
            .ok_or_else(|| "WireProxy path is not configured. Right-click empty area -> Configure WireProxy Path...".to_string())?;

        let conf_path = profile
            .conf_path
            .as_deref()
            .ok_or_else(|| format!("Profile '{}' has no conf_path.", profile.name))?;

        let _ = fs::create_dir_all(PROFILE_DIR);
        let temp_conf = Path::new(PROFILE_DIR).join(format!("{}{}", profile.name, TEMP_WIREPROXY_SUFFIX));

        let (proxy_type, logging_enabled) = self
            .state_service
            .with_state(|s| (s.proxy_type.clone(), s.logging_enabled));

        self.generate_wireproxy_conf(conf_path, port, &temp_conf, &proxy_type)
            .map_err(|e| format!("Failed to generate wireproxy config: {}", e))?;

        let mut cmd = Command::new(&wireproxy_path);
        cmd.arg("-c").arg(&temp_conf);

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let log_path = self.get_wireproxy_log_path(&profile.name);
        if logging_enabled {
            let _ = fs::create_dir_all(LOG_DIR);
            self.rotate_profile_log(&log_path, 2_000_000, 2);
            let mut log_file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log_path)
                .map_err(|e| format!("Failed to open profile log file: {}", e))?;

            let _ = writeln!(
                log_file,
                "\n=== Launching WireProxy at {} ===",
                Local::now().format("%Y-%m-%d %H:%M:%S")
            );
            let _ = writeln!(log_file, "Cmd: {} -c {}", wireproxy_path, temp_conf.display());

            let stderr_file = log_file
                .try_clone()
                .map_err(|e| format!("Failed to clone log file handle: {}", e))?;
            cmd.stdout(Stdio::from(log_file))
                .stderr(Stdio::from(stderr_file));
        } else {
            cmd.stdout(Stdio::null()).stderr(Stdio::null());
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to start WireProxy: {}", e))?;

        let pid = child.id();
        thread::sleep(Duration::from_millis(250));

        match child.try_wait() {
            Ok(Some(status)) => {
                log::error!(
                    "WireProxy exited immediately for '{}' with {}. See log: {}",
                    profile.name,
                    status,
                    log_path.display()
                );
                Err(format!(
                    "WireProxy exited immediately ({}). Check logs: {}",
                    status,
                    log_path.display()
                ))
            }
            Ok(None) => {
                log::info!(
                    "WireProxy started: pid={}, profile='{}', port={}",
                    pid,
                    profile.name,
                    port
                );
                Ok(pid)
            }
            Err(e) => {
                log::error!("Failed to check WireProxy status: {}", e);
                Err(format!("Failed to check WireProxy status: {}", e))
            }
        }
    }

    pub fn stop_profile(&self, profile_name: &str) {
        let pid_opt = self.state_service.with_state(|s| {
            s.profiles
                .iter()
                .find(|p| p.name == profile_name)
                .and_then(|p| p.pid)
        });

        if let Some(pid) = pid_opt {
            if self.is_process_running(Some(pid)) {
                log::info!("Stopping wireproxy pid={} for profile='{}'", pid, profile_name);
                self.terminate_process(pid);
            }
        }

        self.state_service.with_state_mut(|s| {
            if let Some(p) = s.profiles.iter_mut().find(|p| p.name == profile_name) {
                if let Some(port) = p.proxy_port {
                    p.last_port = Some(port);
                }
                p.pid = None;
                p.proxy_port = None;
                p.running = false;
            }
        });
        self.state_service.save_state();
    }

    pub fn stop_all_running(&self) {
        let running_names: Vec<String> = self.state_service.with_state(|s| {
            s.profiles
                .iter()
                .filter(|p| p.running || p.pid.is_some())
                .map(|p| p.name.clone())
                .collect()
        });
        for name in running_names {
            self.stop_profile(&name);
        }
    }

    pub fn cleanup_temp_files(&self) {
        if let Ok(entries) = fs::read_dir(PROFILE_DIR) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.ends_with(TEMP_WIREPROXY_SUFFIX) {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;

    #[test]
    fn test_generate_wireproxy_conf() {
        let dir = env::temp_dir().join(format!("wp_conf_test_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let state_svc = StateService::new(dir.join("state.json"));
        let wp_svc = WireProxyService::new(state_svc);

        let out_socks = dir.join("socks.conf");
        wp_svc
            .generate_wireproxy_conf("profiles/test.conf", 60000, &out_socks, "socks")
            .unwrap();
        let socks_txt = fs::read_to_string(&out_socks).unwrap();
        assert!(socks_txt.contains("WGConfig = \"profiles/test.conf\""));
        assert!(socks_txt.contains("[Socks5]"));
        assert!(socks_txt.contains("BindAddress = 127.0.0.1:60000"));

        let out_http = dir.join("http.conf");
        wp_svc
            .generate_wireproxy_conf("profiles/test.conf", 60001, &out_http, "http")
            .unwrap();
        let http_txt = fs::read_to_string(&out_http).unwrap();
        assert!(http_txt.contains("[http]"));
        assert!(http_txt.contains("BindAddress = 127.0.0.1:60001"));

        let _ = fs::remove_dir_all(&dir);
    }
}
