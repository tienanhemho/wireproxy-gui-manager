use crate::services::state_service::{Profile, StateService};
use crate::services::wireproxy_service::TEMP_WIREPROXY_SUFFIX;
use percent_encoding::percent_decode_str;
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::time::Duration;
use url::Url;

pub const PROFILE_DIR: &str = "profiles";
pub const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "bmp", "webp", "svg"];

pub fn is_http_url(s: &str) -> bool {
    if let Ok(u) = Url::parse(s.trim()) {
        matches!(u.scheme(), "http" | "https") && u.host_str().is_some()
    } else {
        false
    }
}

pub fn is_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|ext| IMAGE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

#[derive(Clone)]
pub struct ProfileService {
    state_service: StateService,
}

impl ProfileService {
    pub fn new(state_service: StateService) -> Self {
        Self { state_service }
    }

    pub fn load_profiles_from_disk(&self) {
        let _ = fs::create_dir_all(PROFILE_DIR);

        let existing_names: HashSet<String> = self
            .state_service
            .with_state(|s| s.profiles.iter().map(|p| p.name.clone()).collect());

        let mut added = Vec::new();
        if let Ok(entries) = fs::read_dir(PROFILE_DIR) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let file_name = entry.file_name().to_string_lossy().to_string();
                if file_name.ends_with(".conf") && !file_name.ends_with(TEMP_WIREPROXY_SUFFIX) {
                    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                        if !existing_names.contains(stem) {
                            let conf_path = Path::new(PROFILE_DIR)
                                .join(&file_name)
                                .to_string_lossy()
                                .to_string();
                            added.push(Profile::new(stem.to_string(), conf_path));
                            log::info!("Discovered and added new profile from disk: {}", stem);
                        }
                    }
                }
            }
        }

        if !added.is_empty() {
            self.state_service.with_state_mut(|s| {
                s.profiles.extend(added);
            });
            self.state_service.save_state();
        }
    }

    pub fn parse_host_from_conf(conf_path: &str) -> Option<String> {
        let content = fs::read_to_string(conf_path).ok()?;
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.to_ascii_lowercase().starts_with("endpoint") {
                if let Some((_, value)) = trimmed.split_once('=') {
                    let clean = value
                        .split('#')
                        .next()
                        .unwrap_or("")
                        .split(';')
                        .next()
                        .unwrap_or("")
                        .trim();
                    if clean.is_empty() {
                        continue;
                    }
                    let host = if clean.starts_with('[') {
                        clean
                            .split(']')
                            .next()
                            .unwrap_or("")
                            .trim_start_matches('[')
                            .to_string()
                    } else if let Some((h, _port)) = clean.rsplit_once(':') {
                        h.to_string()
                    } else {
                        clean.to_string()
                    };
                    if !host.is_empty() {
                        return Some(host);
                    }
                }
            }
        }
        None
    }

    pub fn get_profile_host(&self, profile_name: &str) -> Option<String> {
        let (cached, conf_path) = self.state_service.with_state(|s| {
            s.profiles
                .iter()
                .find(|p| p.name == profile_name)
                .map(|p| (p.host_cache.clone(), p.conf_path.clone()))
                .unwrap_or((None, None))
        });

        if cached.is_some() {
            return cached;
        }

        let conf = conf_path?;
        let host = Self::parse_host_from_conf(&conf)?;
        self.state_service.with_state_mut(|s| {
            if let Some(p) = s.profiles.iter_mut().find(|p| p.name == profile_name) {
                p.host_cache = Some(host.clone());
            }
        });
        Some(host)
    }

    pub fn import_from_file(&self, file_path: &Path) -> Result<String, String> {
        let file_name = file_path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| "Invalid file path.".to_string())?;
        let name = file_path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| "Invalid file name.".to_string())?
            .to_string();

        let exists_in_state = self
            .state_service
            .with_state(|s| s.profiles.iter().any(|p| p.name == name));
        if exists_in_state {
            return Err(format!("Profile '{}' already exists.", name));
        }

        let _ = fs::create_dir_all(PROFILE_DIR);
        let dest_path = Path::new(PROFILE_DIR).join(file_name);
        if dest_path.exists() {
            return Err(format!(
                "A file named '{}' already exists in profiles/.",
                file_name
            ));
        }

        fs::copy(file_path, &dest_path).map_err(|e| format!("Failed to copy file: {}", e))?;

        self.state_service.with_state_mut(|s| {
            s.profiles.push(Profile::new(
                name.clone(),
                dest_path.to_string_lossy().to_string(),
            ));
        });
        self.state_service.save_state();
        Ok(format!("Profile '{}' imported successfully.", name))
    }

    pub fn import_from_text(&self, name_hint: &str, conf_text: &str) -> Result<String, String> {
        if !conf_text.contains("[Interface]") {
            return Err("Text does not look like a WireGuard config.".to_string());
        }

        let base: String = name_hint
            .trim()
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        let base_name = if base.is_empty() {
            "imported".to_string()
        } else {
            base
        };

        let existing: HashSet<String> = self
            .state_service
            .with_state(|s| s.profiles.iter().map(|p| p.name.clone()).collect());

        let mut safe_name = base_name.clone();
        let mut idx = 1usize;
        while existing.contains(&safe_name)
            || Path::new(PROFILE_DIR)
                .join(format!("{}.conf", safe_name))
                .exists()
        {
            safe_name = format!("{}_{}", base_name, idx);
            idx += 1;
        }

        let _ = fs::create_dir_all(PROFILE_DIR);
        let dest_path = Path::new(PROFILE_DIR).join(format!("{}.conf", safe_name));
        fs::write(&dest_path, conf_text)
            .map_err(|e| format!("Failed to create profile file: {}", e))?;

        self.state_service.with_state_mut(|s| {
            s.profiles.push(Profile::new(
                safe_name.clone(),
                dest_path.to_string_lossy().to_string(),
            ));
        });
        self.state_service.save_state();
        Ok(format!("Profile '{}' imported successfully.", safe_name))
    }

    pub fn delete_profile(&self, profile_name: &str) {
        let conf_path = self.state_service.with_state(|s| {
            s.profiles
                .iter()
                .find(|p| p.name == profile_name)
                .and_then(|p| p.conf_path.clone())
        });

        if let Some(path) = conf_path {
            if Path::new(&path).exists() {
                if let Err(e) = fs::remove_file(&path) {
                    log::error!("Failed to delete conf file {}: {}", path, e);
                }
            }
        }

        let temp_conf = Path::new(PROFILE_DIR).join(format!("{}{}", profile_name, TEMP_WIREPROXY_SUFFIX));
        if temp_conf.exists() {
            let _ = fs::remove_file(&temp_conf);
        }

        self.state_service.with_state_mut(|s| {
            s.profiles.retain(|p| p.name != profile_name);
        });
        self.state_service.save_state();
    }

    pub fn update_profile(
        &self,
        old_name: &str,
        new_name: &str,
        new_content: &str,
    ) -> Result<String, String> {
        let new_name = new_name.trim();
        if new_name.is_empty() {
            return Err("Profile name cannot be empty.".to_string());
        }

        let old_conf_path = self.state_service.with_state(|s| {
            s.profiles
                .iter()
                .find(|p| p.name == old_name)
                .and_then(|p| p.conf_path.clone())
        });
        let Some(old_path) = old_conf_path else {
            return Err("Profile not found.".to_string());
        };

        let mut target_path = old_path.clone();

        if old_name != new_name {
            let conflict = self
                .state_service
                .with_state(|s| s.profiles.iter().any(|p| p.name == new_name));
            if conflict {
                return Err("A profile with the new name already exists.".to_string());
            }

            let new_path = Path::new(PROFILE_DIR).join(format!("{}.conf", new_name));
            if new_path.exists() {
                return Err(format!("A file named '{}.conf' already exists.", new_name));
            }

            fs::rename(&old_path, &new_path)
                .map_err(|e| format!("Failed to rename file: {}", e))?;
            target_path = new_path.to_string_lossy().to_string();
        }

        fs::write(&target_path, new_content)
            .map_err(|e| format!("Failed to write to config file: {}", e))?;

        self.state_service.with_state_mut(|s| {
            if let Some(p) = s.profiles.iter_mut().find(|p| p.name == old_name) {
                p.name = new_name.to_string();
                p.conf_path = Some(target_path);
                p.host_cache = None;
            }
        });
        self.state_service.save_state();
        Ok("Profile updated successfully.".to_string())
    }

    pub fn decode_qr_from_path(&self, image_path: &Path) -> Option<String> {
        let bytes = fs::read(image_path).ok()?;
        let is_svg = image_path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("svg"))
            .unwrap_or(false);
        if is_svg {
            self.decode_qr_from_svg_bytes(&bytes)
        } else {
            self.decode_qr_from_bytes(&bytes)
        }
    }

    pub fn decode_qr_from_bytes(&self, data: &[u8]) -> Option<String> {
        let lower_preview = String::from_utf8_lossy(&data[..data.len().min(512)]).to_ascii_lowercase();
        if lower_preview.contains("<svg") {
            return self.decode_qr_from_svg_bytes(data);
        }

        let dyn_img = image::load_from_memory(data).ok()?;
        let gray = dyn_img.to_luma8();
        Self::decode_qr_from_gray(&gray)
    }

    fn decode_qr_from_svg_bytes(&self, svg_data: &[u8]) -> Option<String> {
        let opt = resvg::usvg::Options::default();
        let tree = resvg::usvg::Tree::from_data(svg_data, &opt).ok()?;
        let int_size = tree.size().to_int_size();
        let width = int_size.width().max(300);
        let height = int_size.height().max(300);

        let scale_x = width as f32 / tree.size().width().max(1.0);
        let scale_y = height as f32 / tree.size().height().max(1.0);

        let mut pixmap = resvg::tiny_skia::Pixmap::new(width, height)?;
        pixmap.fill(resvg::tiny_skia::Color::WHITE);
        let transform = resvg::tiny_skia::Transform::from_scale(scale_x, scale_y);
        resvg::render(&tree, transform, &mut pixmap.as_mut());

        let rgba = image::RgbaImage::from_raw(width, height, pixmap.take())?;
        let gray = image::DynamicImage::ImageRgba8(rgba).to_luma8();
        Self::decode_qr_from_gray(&gray)
    }

    fn decode_qr_from_gray(gray: &image::GrayImage) -> Option<String> {
        let mut prepared = rqrr::PreparedImage::prepare(gray.clone());
        let grids = prepared.detect_grids();
        for grid in grids {
            if let Ok((_meta, content)) = grid.decode() {
                let trimmed = content.trim().to_string();
                if !trimmed.is_empty() {
                    return Some(trimmed);
                }
            }
        }
        None
    }

    pub fn download_text_from_url(&self, url_str: &str) -> Option<(String, String)> {
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(15))
            .build();
        let resp = agent.get(url_str).call().ok()?;
        if let Some(ct) = resp.header("Content-Type") {
            if ct.to_ascii_lowercase().starts_with("image/") {
                log::warn!("URL pointed to an image instead of config: {}", url_str);
                return None;
            }
        }
        let body = resp.into_string().ok()?;
        let name_hint = Url::parse(url_str)
            .ok()
            .and_then(|u| {
                u.path_segments()
                    .and_then(|s| s.last())
                    .map(|seg| seg.trim_end_matches(".conf").to_string())
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "downloaded".to_string());

        Some((name_hint, body))
    }

    pub fn import_from_url(&self, url_str: &str) -> Result<String, String> {
        let (name_hint, text) = self
            .download_text_from_url(url_str)
            .ok_or_else(|| format!("Failed to download config from URL: {}", url_str))?;
        self.import_from_text(&name_hint, &text)
    }

    pub fn import_from_qr_path(&self, file_path: &Path) -> Result<String, String> {
        let qr_text = self
            .decode_qr_from_path(file_path)
            .ok_or_else(|| format!("No QR code detected in {}", file_path.display()))?;

        if is_http_url(&qr_text) {
            self.import_from_url(&qr_text)
        } else if qr_text.starts_with("wireguard://") {
            self.import_from_wireguard_url(&qr_text)
        } else {
            let hint = file_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("qr_import");
            self.import_from_text(hint, &qr_text)
        }
    }

    pub fn import_from_wireguard_url(&self, raw_url: &str) -> Result<String, String> {
        let url_str = raw_url.trim().trim_end_matches(|c| matches!(c, '.' | ',' | ';'));
        let Some(main_part) = url_str.strip_prefix("wireguard://") else {
            return Err("Not a wireguard:// URL".to_string());
        };

        let search_slice = match main_part.find('?') {
            Some(qpos) => &main_part[..qpos],
            None => main_part,
        };
        let Some(at_pos) = search_slice.rfind('@') else {
            return Err("URL format error: missing '@' separator before endpoint.".to_string());
        };

        let private_key_encoded = &main_part[..at_pos];
        let private_key = percent_decode_str(private_key_encoded)
            .decode_utf8_lossy()
            .to_string();

        let rest = &main_part[at_pos + 1..];
        let dummy = format!("http://{}", rest);
        let parsed = Url::parse(&dummy).map_err(|e| format!("Error parsing URL: {}", e))?;

        let host = parsed.host_str().unwrap_or("").to_string();
        let endpoint = match parsed.port() {
            Some(port) => format!("{}:{}", host, port),
            None => host,
        };

        let params: HashMap<String, String> = parsed
            .query_pairs()
            .map(|(k, v)| (k.to_ascii_lowercase(), v.into_owned()))
            .collect();

        let public_key = params.get("publickey").cloned().unwrap_or_default();
        let address = params.get("address").cloned().unwrap_or_default();
        let name_hint = parsed
            .fragment()
            .map(|f| percent_decode_str(f).decode_utf8_lossy().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "wg_import".to_string());

        let mut missing = Vec::new();
        if private_key.is_empty() {
            missing.push("privatekey (before @)");
        }
        if endpoint.is_empty() {
            missing.push("endpoint (after @)");
        }
        if public_key.is_empty() {
            missing.push("publickey parameter");
        }
        if address.is_empty() {
            missing.push("address parameter");
        }
        if !missing.is_empty() {
            return Err(format!("URL is missing required fields: {}", missing.join(", ")));
        }

        let mut lines = vec![
            "[Interface]".to_string(),
            format!("PrivateKey = {}", private_key),
            format!("Address = {}", address),
        ];

        if let Some(mtu) = params.get("mtu") {
            lines.push(format!("MTU = {}", mtu));
        }

        lines.push("\n[Peer]".to_string());
        lines.push(format!("PublicKey = {}", public_key));
        lines.push(format!("Endpoint = {}", endpoint));

        let allowed_ips = params
            .get("allowedips")
            .cloned()
            .unwrap_or_else(|| "0.0.0.0/0".to_string());
        lines.push(format!("AllowedIPs = {}", allowed_ips));

        if let Some(ka) = params.get("keepalive") {
            lines.push(format!("PersistentKeepalive = {}", ka));
        }

        let custom_params = [
            ("wnoise", "WNoise"),
            ("wpayloadsize", "WPayloadSize"),
            ("wquic", "WQUIC"),
            ("wnoisecount", "WNoiseCount"),
            ("wnoisedelay", "WNoiseDelay"),
        ];
        for (key, conf_key) in custom_params {
            if let Some(val) = params.get(key) {
                lines.push(format!("# {} = {}", conf_key, val));
            }
        }

        let conf_text = lines.join("\n");
        self.import_from_text(&name_hint, &conf_text)
    }

    pub fn import_from_clipboard_text(&self, text: &str) -> usize {
        let re = Regex::new(r#"wireguard://[^\s'"<]+"#).unwrap();
        let mut imported_count = 0;

        for m in re.find_iter(text) {
            let url = m.as_str();
            match self.import_from_wireguard_url(url) {
                Ok(_) => imported_count += 1,
                Err(msg) => log::warn!("Failed to import from URL '{}': {}", url, msg),
            }
        }

        if imported_count == 0 && text.contains("[Interface]") {
            if self.import_from_text("clipboard_import", text).is_ok() {
                imported_count += 1;
            }
        }

        imported_count
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;

    #[test]
    fn test_parse_host_variants() {
        let dir = env::temp_dir().join(format!("wp_host_test_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);

        let f1 = dir.join("ipv4.conf");
        fs::write(&f1, "[Peer]\nEndpoint = 1.2.3.4:51820 # comment\n").unwrap();
        assert_eq!(
            ProfileService::parse_host_from_conf(f1.to_str().unwrap()),
            Some("1.2.3.4".to_string())
        );

        let f2 = dir.join("ipv6.conf");
        fs::write(&f2, "[Peer]\nEndpoint = [2001:db8::1]:51820\n").unwrap();
        assert_eq!(
            ProfileService::parse_host_from_conf(f2.to_str().unwrap()),
            Some("2001:db8::1".to_string())
        );

        let f3 = dir.join("domain.conf");
        fs::write(&f3, "[Peer]\nEndpoint = vpn.example.com:2408 ; inline\n").unwrap();
        assert_eq!(
            ProfileService::parse_host_from_conf(f3.to_str().unwrap()),
            Some("vpn.example.com".to_string())
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_is_http_url() {
        assert!(is_http_url("https://example.com/wg.conf"));
        assert!(is_http_url("http://127.0.0.1:8080/a.conf"));
        assert!(!is_http_url("wireguard://abc@1.2.3.4:51820"));
        assert!(!is_http_url("not a url"));
    }
}
